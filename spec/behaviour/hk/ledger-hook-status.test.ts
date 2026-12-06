// HK ledger gaps (NOM-226): status-hook, codex-notify and notify-repair behaviour the TypeScript unit
// tests pinned and no behaviour case asserted yet. Each case cites the checklist row it extends.
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { rmSync } from "node:fs";
import { expectJson, type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const A = "aaaaaaaa-1111-4222-8333-444444444444";
const sha12 = (s: string) => createHash("sha256").update(s, "utf8").digest("hex").slice(0, 12);

const hook = (session_id: string, hook_event_name: string, extra: Record<string, unknown> = {}) =>
  ({ session_id, hook_event_name, cwd: "/tmp/p", transcript_path: "", ...extra });
const record = (sb: Sandbox, id = "s1") => sb.file(`sessions/${id}.json`).json();
async function lastBlob(sb: Sandbox) {
  return sb.phone.open(sb.relay.events().at(-1).blob);
}

/** A Codex rollout whose last turn is a final <proposed_plan>, with or without the trailing task_complete. */
function planRollout(sb: Sandbox, id: string, plan: string, completed: boolean): string {
  return sb.codexRollout(id, [
    { timestamp: "2026-07-07T16:14:10.165Z", type: "session_meta", payload: { id, cwd: "/tmp/p" } },
    { type: "event_msg", payload: { type: "user_message", message: "Plan it" } },
    { type: "event_msg", payload: { type: "task_started" } },
    { type: "response_item", payload: { type: "message", role: "assistant", phase: "final_answer", content: [{ type: "output_text", text: `<proposed_plan>\n${plan}\n</proposed_plan>` }] } },
    ...(completed ? [{ type: "event_msg", payload: { type: "task_complete" } }] : []),
  ]);
}
const LONG_PLAN = `# Plan\n\n${"x".repeat(5000)}`;

// HK-99 (postFullText) — the plan upload a Plan-picker Stop starts.
spec("BS-HK-72", "a plan upload seals exactly {sessionId, what, content, complete}; a failed upload is one soft attempt; a suspended 403 marks free mode", opts, async (sb) => {
  const stop = async (id: string) => {
    sb.record(id, { agent: "codex" });
    return sb.run("codex-status", { stdin: { ...hook(id, "Stop"), turn_id: "t1", transcript_path: planRollout(sb, id, LONG_PLAN, true) } });
  };

  await stop("c1");
  const [full] = sb.relay.find("POST /v1/cc/full");
  expectJson(full!.json, { v: 2, sessionId: "c1", what: "plan", blob: expect.any(String) });
  expect(full!.headers["x-cc-approvals"]).toBeUndefined();
  expectJson(await sb.phone.open(full!.json.blob), { sessionId: "c1", what: "plan", content: LONG_PLAN, complete: true });

  // 500 and a reset connection: exactly one attempt each, the event still lands, the hook stays silent.
  for (const [id, reply] of [["c2", { status: 500, json: { error: "down" } }], ["c3", { drop: true }]] as const) {
    sb.relay.on("POST /v1/cc/full", reply);
    const r = await stop(id);
    expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
    expect(sb.relay.find("POST /v1/cc/full").filter((q) => q.json.sessionId === id)).toHaveLength(1);
    expect(sb.relay.events().filter((e) => e.sessionId === id).map((e) => e.attentionKind)).toEqual(["userInput"]);
  }
  expect(sb.file("free-mode").exists).toBe(false);

  // The upload's answer goes through the tier rule (late, so the event's own 2xx cannot clear it after).
  sb.relay.on("POST /v1/cc/full", { status: 403, json: { error: "entitlement suspended" }, delayMs: 500 });
  await stop("c4");
  expect(Number(sb.file("free-mode").text)).toBeGreaterThan(0);
});

// HK-99 — the permission-detail upload, whose callback traces every outcome.
spec("BS-HK-73", "a permission-detail upload answered 500 or reset is traced (status 500 / 0), never retried, and the card still goes out", async (sb) => {
  sb.relay.holds = false;
  const command = `echo ${"x".repeat(4995)}`;
  const replies = [{ status: 500, json: { error: "down" } }, { drop: true }];
  for (const [i, reply] of replies.entries()) {
    const id = `s${i}`;
    sb.record(id, { ts: Date.now() - 10 * 60_000 });
    sb.relay.on("POST /v1/cc/full", reply);
    const r = await sb.run("cc-permission", {
      stdin: { session_id: id, hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command }, permission_mode: "default", transcript_path: sb.path("~/t.jsonl") },
      env: { NOMO_HOLD_POLL_MS: "100" },
    });
    expect([r.exitCode, r.stdout]).toEqual([0, ""]);
    expect(sb.relay.find("POST /v1/cc/full").filter((q) => q.json.sessionId === id)).toHaveLength(1);
    expect(sb.relay.find("POST /v1/cc/decision").filter((q) => q.json.sessionId === id)).toHaveLength(1);
  }
  const traced = sb.trace("full-text", "permission-trace.log");
  expect(traced.map((t) => [t.what, t.status])).toEqual([["permission-detail", 500], ["permission-detail", 0]]);
});

// HK-52 — the Plan-picker probe is Stop-only.
spec("BS-HK-74", "a Codex Interrupt finishes the row at once even on a rollout the Stop probe would call pending or incomplete", opts, async (sb) => {
  for (const [id, completed] of [["c1", true], ["c2", false]] as const) {
    sb.record(id, { agent: "codex", turnId: "t1" });
    await sb.run("codex-status", { stdin: { ...hook(id, "Interrupt"), turn_id: "t1", transcript_path: planRollout(sb, id, "Ship it.", completed) } });
    const env = sb.relay.events().at(-1);
    expect(env).toMatchObject({ sessionId: id, op: "done", prio: 0 });
    expect(env).not.toHaveProperty("attentionKind");
    expect((await sb.phone.open(env.blob)).status).toBe("done");
    const rec = record(sb, id);
    expect(rec).toMatchObject({ op: "done", lastEvent: "done", sentDone: true });
    expect(rec).not.toHaveProperty("planPickerVerificationPending");
    expect(rec).not.toHaveProperty("pendingPlanPicker");
  }
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]);
});

// HK-23 — a retired-owner marker counts as no record, so the creation guards still run.
spec("BS-HK-75", "a retired-owner marker never lets a rollout-proven codex exec one-shot through: suppressed, marker untouched, nothing posted", opts, async (sb) => {
  const marker = sb.write("sessions/c1.json", { pid: sb.livePid(), machine: "Test Mac", label: "p", ts: Date.now() - 3_600_000, agent: "codex", retiredAt: Date.now() - 5000 });
  const before = sb.file(marker).text;
  const transcript_path = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1", source: "exec", originator: "codex_exec", thread_source: "user" } },
    { type: "event_msg", payload: { type: "user_message", message: "Review this tree" } },
  ]);
  await sb.run("codex-status", { stdin: { ...hook("c1", "UserPromptSubmit"), turn_id: "t1", prompt: "Review this tree", transcript_path } });

  expect(sb.file(marker).text).toBe(before);
  expect(sb.relay.requests).toEqual([]);
  expect(sb.trace("suppress").map((t) => [t.sessionId, t.guard])).toEqual([["c1", "codex-headless-exec"]]);
});

// HK-38 — compact SessionStart keeps whatever the record says.
spec("BS-HK-76", "a compact SessionStart keeps a still-unprompted record's awaitingPrompt, and a first-seen compact never sets it", opts, async (sb) => {
  sb.record("s1", { lastEvent: "sessionStart", op: "start", awaitingPrompt: true });
  await sb.run("cc-status", { stdin: hook("s1", "SessionStart", { source: "compact" }) });
  expect(record(sb, "s1").awaitingPrompt).toBe(true);

  await sb.run("cc-status", { stdin: hook("s2", "SessionStart", { source: "compact" }) });
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["s1", "s2"]);
  expect(record(sb, "s2")).not.toHaveProperty("awaitingPrompt");
});

// HK-29 — the fork/replay alias never marks the predecessor, even one that had finished.
spec("BS-HK-77", "a daemon fork/replay SessionStart rewrites a DONE predecessor's row without awaitingPrompt", opts, async (sb) => {
  const ts = Date.now() - 60_000;
  sb.record(A, { pid: sb.livePid(), transcript: `/x/${A}.jsonl`, lastEvent: "done", op: "done", sentDone: true, ts });
  await sb.run("cc-status", {
    stdin: hook("B", "SessionStart", { source: "resume" }),
    parentArgv: `claude --fork-session --resume /x/${A}.jsonl --reply-on-resume`,
  });

  expect(sb.file("sessions/B.json").exists).toBe(false);
  const rec = record(sb, A);
  expect(rec.ts).toBeGreaterThan(ts); // the alias really rewrote the row…
  expect(rec).not.toHaveProperty("awaitingPrompt"); // …without marking it
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual([A]);
});

// HK-37 — no source field fails toward a fresh anchor.
spec("BS-HK-78", "a SessionStart with no source stamps a fresh turnStartedAt over a stale cached one", opts, async (sb) => {
  sb.record("s1", { turnStartedAt: 1_700_000_000 });
  const t0 = Math.floor(Date.now() / 1000);
  await sb.run("cc-status", { stdin: hook("s1", "SessionStart") });

  const stamped = (await lastBlob(sb)).turnStartedAt;
  expect(stamped).toBeGreaterThanOrEqual(t0);
  expect(stamped).toBeLessThanOrEqual(Math.floor(Date.now() / 1000));
  expect(record(sb).turnStartedAt).toBe(stamped);
});

// HK-35 — the cached title is a fallback, not a pin.
spec("BS-HK-79", "a freshly resolved ai-title replaces a different cached title in the record and the blob", opts, async (sb) => {
  sb.record("s1", { title: "Old topic" });
  const transcript_path = sb.claudeTranscript([{ type: "ai-title", aiTitle: "Fresh topic" }]);
  await sb.run("cc-status", { stdin: hook("s1", "PreToolUse", { tool_name: "Edit", transcript_path }) });

  expect((await lastBlob(sb)).title).toBe("Fresh topic");
  expect(record(sb).title).toBe("Fresh topic");
});

// ── codex-notify ────────────────────────────────────────────────────────────────────────────────
const now0 = { env: { NOMO_NOTIFY_DEFER_MS: "0" } };
const payload = (thread: string, extra: Record<string, unknown> = {}) => JSON.stringify({
  type: "agent-turn-complete", "thread-id": thread, "turn-id": "u1", cwd: "/tmp/p", "input-messages": ["Fix the bug"], ...extra,
});
const notify = (sb: Sandbox, arg: string) => sb.run("codex-notify", { args: [arg] });

// HK-146 — the done-delivery marker does not weaken the sentDone guard.
spec("BS-HK-80", "a record with sentDone AND donePending is left byte-identical by notify", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  sb.record("t1", { agent: "codex", turnId: "u1", label: "SENTINEL", lastEvent: "done", op: "done", sentDone: true, donePending: true, blob: "PRESEEDED" });
  const before = sb.file("sessions/t1.json").text;
  const r = await notify(sb, payload("t1"));

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.file("sessions/t1.json").text).toBe(before);
  expect(sb.relay.requests).toEqual([]);
});

// HK-148 — a long picker plan: fitted on the wire, whole on the record.
spec("BS-HK-81", "notify on a pending picker with a 5000-char plan fits the blob's plan to 1800 chars with the marker and keeps the whole plan as planFull", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  sb.record("p1", { agent: "codex", turnId: "u1", transcript: planRollout(sb, "p1", LONG_PLAN, true) });
  await notify(sb, payload("p1"));

  const env = sb.relay.events().at(-1);
  expect(env).toMatchObject({ sessionId: "p1", op: "update", prio: 1, attentionKind: "userInput" });
  const plan = (await sb.phone.open(env.blob)).plan as string;
  expect(plan.endsWith("\n…")).toBe(true);
  expect(Array.from(plan).length).toBe(1800);
  expect(LONG_PLAN.startsWith(plan.slice(0, -2))).toBe(true);
  expect(record(sb, "p1")).toMatchObject({ op: "update", prio: 1, pendingPlanPicker: true, planFull: LONG_PLAN });
});

// HK-149 — notify's folder identity: the record's pin wins, a first write pins from the payload cwd.
spec("BS-HK-82", "notify keeps a pinned label/folderKey/cwd/gitDir, pins from the payload cwd when new, seals folderKey and branch but never the cwd, and falls back to \"session\"", { ...now0, entries: ["codex-notify"] }, async (sb) => {
  const repo = (name: string, head: string) => { const dir = sb.path(`~/${name}`); sb.write(`${dir}/.git/HEAD`, `ref: refs/heads/${head}\n`); return dir; };
  const pinned = repo("pinned", "feat/hybrid-lan");
  const wandered = repo("wandered", "main");
  const pin = { label: "pinned-project", folderKey: sha12(pinned), cwd: pinned, gitDir: `${pinned}/.git` };

  // A prior hook pinned the row; the shell has since moved.
  sb.record("t1", { agent: "codex", turnId: "u1", ...pin });
  await notify(sb, payload("t1", { cwd: wandered }));
  expect(record(sb, "t1")).toMatchObject({ op: "done", ...pin });
  const pinnedBlob = await lastBlob(sb);
  expect(pinnedBlob).toMatchObject({ label: "pinned-project", folderKey: sha12(pinned), branch: "feat/hybrid-lan" });
  expect(JSON.stringify(pinnedBlob)).not.toContain(pinned);

  // No prior record: pinned from the event cwd.
  const fresh = repo("fresh", "dev");
  await notify(sb, payload("t2", { cwd: fresh }));
  expect(record(sb, "t2")).toMatchObject({ label: "fresh", folderKey: sha12(fresh), cwd: fresh, gitDir: `${fresh}/.git` });
  const freshBlob = await lastBlob(sb);
  expect(freshBlob).toMatchObject({ label: "fresh", folderKey: sha12(fresh), branch: "dev" });
  expect(JSON.stringify(freshBlob)).not.toContain(fresh);

  // No usable cwd.
  await notify(sb, JSON.stringify({ type: "agent-turn-complete", "thread-id": "t3", "turn-id": "u1", "input-messages": ["x"] }));
  const bare = record(sb, "t3");
  expect(bare.label).toBe("session");
  for (const k of ["folderKey", "cwd", "gitDir"]) expect(bare).not.toHaveProperty(k);
  const bareBlob = await lastBlob(sb);
  expect(bareBlob.label).toBe("session");
  for (const k of ["folderKey", "branch"]) expect(bareBlob).not.toHaveProperty(k);
});

// ── notify self-repair ──────────────────────────────────────────────────────────────────────────
// HK-143 — the shapes BS-HK-11 does not reach.
spec("BS-HK-83", "notify repair hoists nomo out of a host's --previous-notify, backs up only once, refuses foreign or unparseable values, and is a no-op without a notify or a config", { paired: false }, async (sb) => {
  const config = `${sb.codexHome}/config.toml`;
  const bak = `${config}.bak-nomo`;
  const toml = (notify: string | null) => `# Codex config\nmodel = "gpt-5"\n${notify === null ? "" : `${notify}\n`}\n[tui]\nnotifications = true\n`;
  const line = (arr: string[]) => `notify = ${JSON.stringify(arr)}`;
  const program = `${sb.home}/.config/cc-status/hook-shim.sh`;
  const HOST = "/Applications/Host.app/Contents/MacOS/HostClient";
  const CHAIN = "/old/plugin/1.7.7/scripts/notify-chain.sh";
  const MJS = "/old/plugin/1.7.7/dist/codex-notify.mjs";
  let n = 0;
  const sessionStart = (env?: Record<string, string>) =>
    sb.run("codex-status", { stdin: hook(`c${++n}`, "SessionStart", { source: "startup" }), ...(env ? { env } : {}) });

  // A host made itself the outer program and re-embedded the legacy nomo chain as a JSON string.
  const embedded = toml(line([HOST, "turn-ended", "--previous-notify", JSON.stringify([CHAIN, MJS, "--", HOST, "turn-ended"])]));
  sb.write(config, embedded);
  await sessionStart();
  expect(sb.file(config).text).toBe(toml(line([program, "codex-notify", "--", HOST, "turn-ended"])));
  expect(sb.file(bak).text).toBe(embedded);

  // A later repair (HOME moved) rewrites again but never overwrites the first backup.
  const moved = sb.path("~/moved");
  await sessionStart({ HOME: moved });
  expect(sb.file(config).text).toBe(toml(line([`${moved}/.config/cc-status/hook-shim.sh`, "codex-notify", "--", HOST, "turn-ended"])));
  expect(sb.file(bak).text).toBe(embedded);

  // Refused, file untouched: a hook-shim.sh nomo did not author, and a notify the parser cannot read.
  for (const body of [toml(line(["/opt/some-tool/hook-shim.sh", "--flag"])), `notify = [\n  "${CHAIN}",\n  "${MJS}",\n]\n`]) {
    sb.write(config, body);
    await sessionStart();
    expect(sb.file(config).text).toBe(body);
  }

  // No notify key, then no config.toml at all: nothing written, nothing created.
  const plain = toml(null);
  sb.write(config, plain);
  await sessionStart();
  expect(sb.file(config).text).toBe(plain);
  expect(sb.file(bak).text).toBe(embedded);
  rmSync(config);
  rmSync(bak);
  await sessionStart();
  expect(sb.ls(sb.codexHome)).toEqual([]);
});
