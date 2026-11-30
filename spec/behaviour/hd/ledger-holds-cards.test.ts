// HD (ledger fill): what rides with the card — the unabridged tee with no record, a failing full-text
// upload, a Write's on-disk read, and a big Edit's truncated diff with its sealed pull. Written against
// the TypeScript engine for the Rust port to inherit.
import { expect } from "bun:test";
import { mkdirSync, symlinkSync } from "node:fs";
import { spec, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
const decisionPostsFor = (sb: Sandbox, sid: string) => sb.relay.find("POST /v1/cc/decision").filter((p) => p.json?.sessionId === sid);
/** The worker answers every ask hold:false (the fresh-session re-ask too). */
const declineAll = (sb: Sandbox) => sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "no-activity" } });

async function quiet(sb: Sandbox, stdin: unknown, entry = "cc-permission") {
  const r = await sb.run(entry, { stdin, env: FAST });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  return r;
}

spec("BS-HD-90", "with no session record the unabridged tee writes nothing: no sessions/<sid>.json appears", { entries: ["cc-permission"] }, async (sb) => {
  declineAll(sb);
  const command = "y".repeat(20_000);
  await quiet(sb, bashInput(sb, { tool_input: { command } }));

  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  expect((await sb.phone.open(post.blob)).permissionDetailOmitted).toBeGreaterThan(0); // the detail was cut
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  expect(sb.ls("sessions").filter((n) => n.startsWith("s1."))).toEqual([]);
});

spec("BS-HD-91", "a full-text upload that 500s or loses its connection is tried once and breaks neither the card POST, its re-ask, nor the record tee", { entries: ["cc-permission"] }, async (sb) => {
  declineAll(sb);
  const command = `${"x".repeat(20_000)}END`;
  for (const [sid, reply] of [["s500", { status: 500, json: { error: "boom" } }], ["sdrop", { drop: true }]] as const) {
    sb.relay.on("POST /v1/cc/full", reply);
    sb.record(sid, { ts: Date.now() }); // young: the hold:false is re-asked
    await quiet(sb, bashInput(sb, { session_id: sid, tool_input: { command } }));

    expect({ sid, uploads: sb.relay.find("POST /v1/cc/full").filter((f) => f.json?.sessionId === sid).length }).toEqual({ sid, uploads: 1 });
    expect({ sid, posts: decisionPostsFor(sb, sid).length }).toEqual({ sid, posts: 2 });
    expect(sb.file(`sessions/${sid}.json`).json().permissionDetailFull).toBe(command);
  }
});

spec("BS-HD-92", "a Write through a symlink diffs the target; past 2 MiB, with a NUL, or with invalid UTF-8 there is no diff and the detail is the plain path", { entries: ["cc-permission"] }, async (sb) => {
  sb.relay.holds = false;
  sb.record("s1", { ts: Date.now() - 10 * 60_000 });
  const work = sb.path("~/work");
  mkdirSync(work, { recursive: true });
  const card = async (file_path: string, content: string) => {
    await quiet(sb, bashInput(sb, { tool_name: "Write", tool_input: { file_path, content } }));
    return sb.phone.open(sb.relay.find("POST /v1/cc/decision").at(-1)!.json.blob);
  };

  sb.write(`${work}/real.ts`, "a\nb\n");
  symlinkSync(`${work}/real.ts`, `${work}/link.ts`);
  const linked = await card(`${work}/link.ts`, "a\nc\n");
  expect(linked.diffSummary).toEqual({ files: 1, added: 1, removed: 1 });
  expect(linked.diff.files[0]).toMatchObject({ path: `${work}/link.ts`, kind: "modified", added: 1, removed: 1 });

  const unreadable: [string, string | Uint8Array][] = [
    ["big.txt", "x\n".repeat((2 << 20) / 2 + 1)],                            // 2 MiB + 2 bytes
    ["a.png", new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x00, 0x0a])],         // a NUL byte
    ["l.txt", new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a])],               // "café" in Latin-1
  ];
  for (const [name, content] of unreadable) {
    const fp = sb.write(`${work}/${name}`, content);
    const blob = await card(fp, "one\ntwo\n");
    expect({ name, diffSummary: blob.diffSummary, diff: blob.diff, detail: blob.permissionDetail }).toEqual({ name, diffSummary: undefined, diff: undefined, detail: fp });
  }
});

spec("BS-HD-93", "a big Edit's card carries diff.truncated and permissionDetailOmitted, and its whole V4A detail is parked sealed (every + line), never in plaintext", { entries: ["cc-permission"] }, async (sb) => {
  const marker = "SUNFLOWER-7f3a9c";
  sb.relay.holds = false;
  sb.record("s1", { ts: Date.now() - 10 * 60_000 });
  const old_string = Array.from({ length: 300 }, (_, i) => `const a${i} = ${i};`).join("\n");
  const new_string = Array.from({ length: 300 }, (_, i) => `const a${i} = ${i * 2}; // ${i === 299 ? marker : ""}`).join("\n");
  await quiet(sb, bashInput(sb, { tool_name: "Edit", tool_input: { file_path: sb.path("~/proj/a.ts"), old_string, new_string } }));

  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  const blob = await sb.phone.open(post.blob);
  expect(blob.diff.truncated).toBe(true);
  expect(blob.permissionDetailOmitted).toBeGreaterThan(0);
  const [full, ...more] = sb.relay.find("POST /v1/cc/full");
  expect(more).toEqual([]);
  expect(full!.json).toMatchObject({ sessionId: "s1", what: "permission-detail" });
  const sealed = await sb.phone.open(full!.json.blob);
  expect(sealed).toMatchObject({ sessionId: "s1", what: "permission-detail", requestId: post.requestId, complete: true });
  expect(sealed.content).toContain(`+const a299 = 598; // ${marker}`);
  expect(sealed.content.split("\n").filter((l: string) => l.startsWith("+"))).toHaveLength(300);
  for (const r of sb.relay.requests) expect([r.path, JSON.stringify(r.headers), r.text].join("\n")).not.toContain(marker);
});

/** `count` questions x 4 options, every string past its cap (CC's own worst case, scaled). */
const fatQuestions = (count: number) => Array.from({ length: count }, (_, i) => ({
  question: `${i}${"Q".repeat(400)}`, header: "Header12chr", multiSelect: true,
  options: Array.from({ length: 4 }, (_, j) => ({ label: `${j}${"L".repeat(200)}`, description: "d".repeat(300) })),
}));

spec("BS-HD-99", "questions too fat for the frame: the hold still posts its card with permissionQuestions omitted (never partial); one notch smaller rides with bare labels", { entries: ["cc-permission"] }, async (sb) => {
  sb.relay.holds = false;
  for (const [sid, count] of [["s4", 4], ["s3", 3]] as const) {
    sb.record(sid, { label: "api-status", title: "y".repeat(120), ts: Date.now() - 10 * 60_000 });
    await quiet(sb, bashInput(sb, { session_id: sid, tool_name: "AskUserQuestion", tool_input: { questions: fatQuestions(count) } }));
    const posts = decisionPostsFor(sb, sid);
    expect({ sid, posts: posts.length }).toEqual({ sid, posts: 1 });
    expect(posts[0]!.json.blob.length).toBeLessThanOrEqual(3072);
    const blob = await sb.phone.open(posts[0]!.json.blob);
    expect({ sid, tool: blob.permissionToolName, cut: blob.permissionQuestionsTruncated }).toEqual({ sid, tool: "AskUserQuestion", cut: true });
    if (count === 4) {
      expect("permissionQuestions" in blob).toBe(false);
    } else {
      expect(blob.permissionQuestions).toHaveLength(3);
      expect(blob.permissionQuestions.every((q: Record<string, unknown>) => !("d" in q))).toBe(true);
    }
  }
});

spec("BS-HD-102", "a question set past the 262 144-character plaintext cap parks nothing and tees nothing: no POST /v1/cc/full, no permissionQuestionsFull on the record", { entries: ["cc-permission"] }, async (sb) => {
  sb.relay.holds = false;
  const ask = (sid: string, questions: unknown[]) => bashInput(sb, { session_id: sid, tool_name: "AskUserQuestion", tool_input: { questions } });
  const fullFor = (sid: string) => sb.relay.find("POST /v1/cc/full").filter((f) => f.json?.sessionId === sid);

  // Bracket: a cut set under the cap is parked AND teed, so the absence below is the cap, not a dead path.
  sb.record("s-cut", { ts: Date.now() - 10 * 60_000 });
  await quiet(sb, ask("s-cut", [{ question: "Q".repeat(400), header: "Pick", options: [{ label: "A" }, { label: "B" }] }]));
  expect(fullFor("s-cut")).toHaveLength(1);
  expect(typeof sb.file("sessions/s-cut.json").json().permissionQuestionsFull).toBe("string");

  sb.record("s-huge", { ts: Date.now() - 10 * 60_000 });
  await quiet(sb, ask("s-huge", [{ question: "Pick", header: "Pick", options: [{ label: "A", description: "d".repeat(262_144) }, { label: "B" }] }]));
  const post = decisionPostsFor(sb, "s-huge")[0]!.json;
  expect((await sb.phone.open(post.blob)).permissionQuestionsTruncated).toBe(true);
  expect(fullFor("s-huge")).toEqual([]);
  const record = sb.file("sessions/s-huge.json").json();
  expect("permissionQuestionsFull" in record).toBe(false);
  expect("permissionFullRequestId" in record).toBe(false);
});
