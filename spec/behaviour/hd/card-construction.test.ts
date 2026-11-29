// HD: card construction — the sealed decisionPending card and its plain fallback, as the worker receives
// them in POST /v1/cc/decision. Every case lets the worker decline (hold:false on an established session),
// so one hook run is exactly one POST to read.
import { expect } from "bun:test";
import { mkdirSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});

/** An established session (so the worker's hold:false ends the hook after one POST). */
function established(sb: Sandbox, id = "s1", fields: Record<string, unknown> = {}): void {
  sb.relay.holds = false;
  sb.record(id, { ts: Date.now() - 10 * 60_000, ...fields });
}

/** A Codex turn whose rollout names a person as reviewer, so codex-permission holds. */
function codexTurn(sb: Sandbox, id = "c1"): Record<string, unknown> {
  const transcript_path = sb.codexRollout(id, [
    { type: "session_meta", payload: { id } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } },
  ]);
  return { session_id: id, turn_id: "t1", transcript_path };
}

/** Run one hook and open the card it POSTed. */
async function card(sb: Sandbox, stdin: unknown, entry = "cc-permission") {
  const r = await sb.run(entry, { stdin, env: { NOMO_HOLD_POLL_MS: "100" } });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  const post = sb.relay.find("POST /v1/cc/decision").at(-1)!;
  return { post, blob: await sb.phone.open(post.json.blob), fallback: await sb.phone.open(post.json.fallbackBlob) };
}

const PERMISSION_KEYS = ["permissionSummary", "permissionRequestId", "permissionToolName", "permissionDetail", "permissionDetailOmitted", "permissionQuestions", "diffSummary", "diff", "permissionGrant"];

spec("BS-HD-15", "the decision POST: frozen headers, envelope order, card tail and plain fallback", async (sb) => {
  established(sb);
  const t0 = Date.now();
  const { post, blob, fallback } = await card(sb, bashInput(sb));

  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
  expect(post.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": PLUGIN_VERSION,
  });
  expect(post.headers["x-cc-approvals"]).toBeUndefined();
  expectJson(post.json, {
    v: 2, sessionId: "s1", requestId: expect.stringMatching(/^[0-9a-f-]{36}$/), op: "update", prio: 1,
    ts: expect.any(Number), blob: expect.any(String), fallbackBlob: expect.any(String),
  });

  // The card is the fallback frame with `status` overridden IN PLACE, then the permission tail appended.
  const keys = Object.keys(blob);
  expect(keys.slice(0, -5)).toEqual(Object.keys(fallback));
  expect(keys.slice(-5)).toEqual(["permissionSummary", "permissionRequestId", "permissionToolName", "permissionDetail", "permissionGrant"]);
  expect(keys.indexOf("status")).toBe(Object.keys(fallback).indexOf("status"));
  expect(blob).toMatchObject({
    status: "decisionPending", machine: "Test Mac", permissionSummary: "rm -rf build", permissionRequestId: post.json.requestId,
    permissionToolName: "Bash", permissionDetail: "rm -rf build", permissionGrant: "tool:Bash",
  });
  expect(fallback.status).toBe("needsAttention");
  for (const k of PERMISSION_KEYS) expect(fallback).not.toHaveProperty(k);
  expect(blob.at).toBeGreaterThanOrEqual(Math.floor(t0 / 1000));
  expect(blob.at).toBeLessThanOrEqual(Math.floor(post.json.ts / 1000));
  expect(fallback.at).toBe(blob.at);
});

spec("BS-HD-40", "a cut detail is teed whole onto the session record before the card goes out", async (sb) => {
  established(sb);
  const command = `echo ${"x".repeat(4995)}`;
  let atPost: Record<string, unknown> | undefined;
  sb.relay.on("POST /v1/cc/decision", () => { atPost = sb.file("sessions/s1.json").json(); return undefined; });

  await card(sb, bashInput(sb, { tool_input: { command } }));
  expect(atPost?.permissionDetailFull).toBe(command);
  expect(sb.file("sessions/s1.json").json().permissionDetailFull).toBe(command);

  // A prompt that rides whole drops the copy an earlier prompt left behind.
  await card(sb, bashInput(sb, { tool_input: { command: "ls" } }));
  expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("permissionDetailFull");
});

spec("BS-HD-41", "a cut detail is uploaded sealed to /v1/cc/full, started before the card POST", async (sb) => {
  established(sb);
  const command = `echo ${"x".repeat(4995)}`;
  // The card's answer waits for the upload: it only comes if the upload was started before the card POST
  // finished (arrival order between the two connections is not the engine's to promise).
  let uploadedWhileCardOpen = false;
  sb.relay.on("POST /v1/cc/decision", async () => {
    await sb.relay.waitFor("POST /v1/cc/full", { timeoutMs: 5000 }).then(() => { uploadedWhileCardOpen = true; }, () => {});
    return undefined;
  });
  const { post } = await card(sb, bashInput(sb, { tool_input: { command } }));

  const [full] = sb.relay.find("POST /v1/cc/full");
  expect(uploadedWhileCardOpen).toBe(true);
  expectJson(full!.json, { v: 2, sessionId: "s1", what: "permission-detail", blob: expect.any(String) });
  expectJson(await sb.phone.open(full!.json.blob), {
    sessionId: "s1", what: "permission-detail", requestId: post.json.requestId, content: command, complete: true,
  });

  await card(sb, bashInput(sb, { tool_input: { command: "ls" } }));
  expect(sb.relay.find("POST /v1/cc/full")).toHaveLength(1);
});

spec("BS-HD-42", "the card always fits the worker's cap; what was cut is counted, and a command outranks its description", async (sb) => {
  // [what, stdin, the raw detail the card starts from]
  const command = "c".repeat(30_000);
  const plan = `# Plan\n${"p".repeat(9_000)}`;
  const rows: [string, unknown, string][] = [
    ["30 KB command with a long description", bashInput(sb, { tool_input: { command, description: "d".repeat(2_000) } }), command],
    ["9 KB plan", bashInput(sb, { tool_name: "ExitPlanMode", tool_input: { plan }, permission_mode: "plan" }), plan],
  ];
  established(sb);
  for (const [what, stdin, raw] of rows) {
    const { post, blob } = await card(sb, stdin);
    expect({ what, blobChars: post.json.blob.length <= 3008 }).toEqual({ what, blobChars: true });
    const kept = Array.from(blob.permissionDetail as string);
    expect(kept.at(-1)).toBe("…");
    expect(raw.startsWith(kept.slice(0, -1).join(""))).toBe(true);
    expect(blob.permissionDetailOmitted).toBe(Array.from(raw).length - (kept.length - 1));
    expect(Object.keys(blob).indexOf("permissionDetailOmitted")).toBe(Object.keys(blob).indexOf("permissionDetail") + 1);
  }

  // A frame so full (a long session title) that an 80-character, escape-heavy description summary leaves
  // no room for even "…" of the command: the summary gives way to the bare tool name and the command rides.
  sb.record("s1", { ts: Date.now() - 10 * 60_000, title: "y".repeat(1_650) });
  const { post, blob } = await card(sb, bashInput(sb, { tool_input: { command: "rm -rf build", description: "\u0001".repeat(2_000) } }));
  expect(post.json.blob.length).toBeLessThanOrEqual(3008);
  expect(blob.permissionSummary).toBe("Bash");
  expect(blob.permissionDetail).toBe("rm -rf build");
});

spec("BS-HD-43", "edits carry a diff summary and preview after the detail; a FIFO is never read", async (sb) => {
  established(sb);
  established(sb, "c1");
  const work = sb.path("~/work");
  mkdirSync(work, { recursive: true });

  // Claude Edit: one changed line with its context.
  const edit = await card(sb, bashInput(sb, { tool_name: "Edit", tool_input: { file_path: `${work}/a.txt`, old_string: "one\ntwo\nthree", new_string: "one\nTWO\nthree" } }));
  expectJson(edit.blob.diffSummary, { files: 1, added: 1, removed: 1 });
  expectJson(edit.blob.diff, { files: [{
    path: `${work}/a.txt`, kind: "modified", added: 1, removed: 1,
    hunks: [{ lines: [{ t: "ctx", s: "one" }, { t: "del", s: "two" }, { t: "add", s: "TWO" }, { t: "ctx", s: "three" }] }],
  }] });
  expect(edit.blob.permissionDetail).toBe(`*** Update File: ${work}/a.txt\n@@\n one\n-two\n+TWO\n three`);
  const keys = Object.keys(edit.blob);
  expect(keys.slice(keys.indexOf("permissionDetail"))).toEqual(["permissionDetail", "diffSummary", "diff", "permissionGrant"]);

  // Claude Write over an existing file: the old content is read from disk, so it is a modification.
  sb.write(`${work}/b.txt`, "alpha\nbeta\n");
  const write = await card(sb, bashInput(sb, { tool_name: "Write", tool_input: { file_path: `${work}/b.txt`, content: "alpha\ngamma\n" } }));
  expect(write.blob.diffSummary).toEqual({ files: 1, added: 1, removed: 1 });
  expect(write.blob.diff.files[0]).toMatchObject({ path: `${work}/b.txt`, kind: "modified" });

  // A Write aimed at a FIFO: never opened for reading (it would block forever), so no diff at all.
  spawnSync("/usr/bin/mkfifo", [`${work}/pipe`]);
  const fifo = await card(sb, bashInput(sb, { tool_name: "Write", tool_input: { file_path: `${work}/pipe`, content: "x\n" } }));
  expect(fifo.blob).not.toHaveProperty("diffSummary");
  expect(fifo.blob).not.toHaveProperty("diff");
  expect(sb.runs.at(-1)!.timedOut).toBe(false);

  // Codex apply_patch (the 0.167 capture's patch): its V4A text is parsed, and the patch is the detail.
  const patch = "*** Begin Patch\n*** Update File: notes.txt\n@@\n-world\n+there\n*** Add File: todo.txt\n+buy milk\n*** End Patch";
  const codex = await card(sb, { ...bashInput(sb), ...codexTurn(sb), model: "gpt-5.6-luna", tool_name: "apply_patch", tool_input: { command: patch } }, "codex-permission");
  expectJson(codex.blob.diffSummary, { files: 2, added: 2, removed: 1 });
  expect(codex.blob.diff.files.map((f: any) => [f.path, f.kind])).toEqual([["notes.txt", "modified"], ["todo.txt", "added"]]);
  expect(codex.blob.permissionDetail).toBe(patch);
  expect(Object.keys(codex.blob).slice(-3)).toEqual(["permissionDetail", "diffSummary", "diff"]);
});

spec("BS-HD-44", "permissionGrant says what Always-allow grants, for Claude only and never on a question", async (sb) => {
  established(sb);
  established(sb, "c1");
  const bunTest = { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "bun test:*" }], behavior: "allow", destination: "localSettings" };
  const denied = { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "rm:*" }], behavior: "deny", destination: "localSettings" };

  expect((await card(sb, bashInput(sb, { permission_suggestions: [bunTest] }))).blob.permissionGrant).toBe("cmd:bun test");
  const filtered = (await card(sb, bashInput(sb, { permission_suggestions: [denied] }))).blob;
  expect(filtered.permissionGrant).toBe("");
  expect(Object.keys(filtered).at(-1)).toBe("permissionGrant");

  expect((await card(sb, { ...bashInput(sb, { permission_suggestions: [bunTest] }), ...codexTurn(sb) }, "codex-permission")).blob).not.toHaveProperty("permissionGrant");
  const question = { questions: [{ question: "Which?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }] };
  expect((await card(sb, bashInput(sb, { tool_name: "AskUserQuestion", tool_input: question }))).blob).not.toHaveProperty("permissionGrant");
});
