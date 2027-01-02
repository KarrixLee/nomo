// AG: OpenCode frame send pipeline (src/opencode/plugin.ts `send`, `ocExtraFields`) — the built plugin driven
// by opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), busy(sessionID)];
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });
const blobsOf = (sb: Sandbox, sid: string): Promise<Record<string, any>[]> => Promise.all(sb.relay.events().filter((e) => e.sessionId === sid).map(async (e) => ({ op: e.op, prio: e.prio, ...(e.blob ? await sb.phone.open(e.blob) : {}) })));

spec("BS-AG-294", "a todo list renders as a markdown plan, is parked whole on the record, and uploads in full only when cut", async (sb) => {
  const S = "ses_294";
  const long = "😀".repeat(300); // 300 code points, 600 UTF-16 units
  const todos = [
    { content: "a", status: "completed" }, { content: "b", status: "in_progress" },
    { content: "c", status: "cancelled" }, { content: "d", status: "pending" }, { content: long, status: "pending" },
  ];
  const go = join(sb.root, "tmp", "go");
  const run = sb.opencode({ mode: "v1", steps: [...opened(S), ev("todo.updated", { sessionID: S, todos }), ev("todo.updated", { sessionID: S, todos }), { waitFile: go }] });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 2 });
  await Bun.sleep(200);
  const rec = sb.file(`sessions/${S}.json`).json();
  sb.write(go, "");
  await run;

  const plan = `- [x] a\n- [ ] **b**\n- [ ] ~~c~~\n- [ ] d\n- [ ] ${"😀".repeat(120)}`;
  const frames = await blobsOf(sb, S);
  expect(frames.map((f) => f.op)).toEqual(["start", "update", "end"]); // the same list again sent nothing
  expect(frames[1]!.plan).toBe(plan);
  expect(rec.planFull).toBe(plan);
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]); // it fit the blob

  const T = "ses_294b";
  const big = Array.from({ length: 60 }, (_, i) => ({ content: `step ${i} ${"x".repeat(110)}`, status: "pending" }));
  await sb.opencode({ mode: "v1", steps: [...opened(T), ev("todo.updated", { sessionID: T, todos: big }), { sleep: 200 }] });
  const full = sb.relay.find("POST /v1/cc/full");
  expect(full.length).toBeGreaterThan(0); // the cut update (and the end frame at dispose, which carries the plan too)
  for (const q of full) expect([q.json.sessionId, q.json.what]).toEqual([T, "plan"]);
  const whole = await sb.phone.openText(full[0]!.json.blob);
  expect(whole).toContain("step 59");
});

// The reducer decides a frame when its event ARRIVES; whether the relay took the frame before it is known
// only when that POST returns. So "the next event after the relay answered" is fenced, never slept for:
// every send rides ONE chain (plugin.ts `enqueue`), so a frame for another session reaches the relay only
// after every frame queued before it has fully returned (skip key retracted, record's done debt settled).
const FENCE = "ses_fence";
/** Relay-side: touch `marker` when the fence session's `op` frame arrives. */
const fence = (sb: Sandbox, q: { json: any }, op: string, marker: string): void => {
  if (q.json.sessionId === FENCE && q.json.op === op) sb.write(marker, "");
};

spec("BS-AG-288", "an update the relay refused is sent again on the next identical busy; a delivered one is not", async (sb) => {
  const S = "ses_288";
  const [refusedSeen, deliveredSeen] = [sb.path("~/refused-seen"), sb.path("~/delivered-seen")];
  let refused = false;
  sb.relay.on("POST /v1/cc/event", (q) => {
    fence(sb, q, "start", refusedSeen);
    fence(sb, q, "done", deliveredSeen);
    return q.json.sessionId === S && q.json.op === "update" && !refused ? ((refused = true), { status: 500, json: { error: "boom" } }) : undefined;
  });
  await sb.opencode({ mode: "v1", steps: [
    ...opened(S), ev("session.updated", { info: { id: S, title: "Renamed" } }), busy(S),
    ...opened(FENCE), { waitFile: refusedSeen }, busy(S), // the 500 is known: sent again
    ev("session.idle", { sessionID: FENCE }), { waitFile: deliveredSeen }, busy(S), // the 200 is known: a repeat
  ] });
  const sent = await Promise.all(sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === S).map((q) => sb.relay.answered(q)));
  expect(sent.map((q) => [q.json.op, q.status])).toEqual([["start", 200], ["update", 500], ["update", 200], ["end", 200]]);
});

spec("BS-AG-289", "a done the relay refused stays owed: an idle after the refusal sends it again, and once delivered the debt is cleared", async (sb) => {
  const S = "ses_289";
  const [refusedSeen, deliveredSeen] = [sb.path("~/refused-seen"), sb.path("~/delivered-seen")];
  let refused = false;
  let owed: unknown;
  sb.relay.on("POST /v1/cc/event", (q) => {
    if (q.json.sessionId === FENCE && q.json.op === "start") owed = sb.file(`sessions/${S}.json`).json().donePending;
    fence(sb, q, "start", refusedSeen);
    fence(sb, q, "done", deliveredSeen);
    return q.json.sessionId === S && q.json.op === "done" && !refused ? ((refused = true), { status: 500, json: { error: "boom" } }) : undefined;
  });
  const go = join(sb.root, "tmp", "go");
  const idle = ev("session.status", { sessionID: S, status: { type: "idle" } });
  const run = sb.opencode({ mode: "v1", steps: [
    // An idle reduced while the done is still in flight (OpenCode's twin turn-end signal, back to back) is a
    // repeat whatever the relay answers; until a later idle, the record's donePending owes it (the helper's net).
    ...opened(S), ev("session.idle", { sessionID: S }),
    ...opened(FENCE), { waitFile: refusedSeen }, idle, // the 500 is known: sent again
    ev("session.idle", { sessionID: FENCE }), { waitFile: deliveredSeen }, idle, // the 200 is known: a repeat
    { waitFile: go },
  ] });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 5 }); // the fence's done: the retry has fully returned
  const rec = sb.file(`sessions/${S}.json`).json(); // before dispose's end deletes the record
  sb.write(go, "");
  await run;

  const sent = await Promise.all(sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === S).map((q) => sb.relay.answered(q)));
  expect(sent.map((q) => [q.json.op, q.status])).toEqual([["start", 200], ["done", 500], ["done", 200], ["end", 200]]);
  expect(owed).toBe(true);
  expect(rec.donePending).toBeUndefined();
});

spec("BS-AG-315", "2.x honest states ride append-last blob keys in a fixed order", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_315";
  sb.write(`sessions/${S}.abcd1234.agy-reply`, "d"); // a receipt, so every frame also carries `replies`
  await sb.opencode({
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D),
      v2ev("session.execution.started", { sessionID: S }),
      v2ev("session.retry.scheduled", { sessionID: S, at: 1795478150500, error: { status: 429 } }),
      v2ev("session.compaction.started", { sessionID: S }),
      v2ev("session.created", { sessionID: "ses_315c", parentID: S, title: "child" }, D),
      v2ev("session.execution.started", { sessionID: "ses_315c" }),
      v2ev("session.execution.failed", { sessionID: S, error: { type: "provider.quota", message: "bad\nkey" } }),
      v2ev("session.execution.started", { sessionID: S }),
      v2ev("session.execution.interrupted", { sessionID: S }),
      { sleep: 100 },
    ],
  });
  const frames = await blobsOf(sb, S);
  expect(frames.map((f) => `${f.op} ${f.status}`)).toEqual(["start working", "update working", "update working", "done done", "update working", "done done", "end done"]);
  const [, retry, compact, failed, , interrupted] = frames;
  expect(retry).toMatchObject({ detail: "retrying", retryAt: 1795478151, retryReason: "rateLimited" });
  expect(compact).toMatchObject({ phase: "compacting" });
  expect(failed).toMatchObject({ outcome: "failed", outcomeReason: "bad key", stopCode: "limit", bgAgents: 1 });
  expect(interrupted).toMatchObject({ outcome: "interrupted" });
  expect(interrupted).not.toHaveProperty("outcomeReason");

  const ORDER = ["controls", "phase", "retryAt", "retryReason", "outcome", "outcomeReason", "stopCode", "resetAt", "bgAgents", "replies"];
  for (const f of frames.slice(0, 6)) {
    const keys = Object.keys(f);
    const extras = keys.filter((k) => ORDER.includes(k));
    expect(extras).toEqual(ORDER.filter((k) => k in f)); // their relative order is fixed…
    expect(keys.slice(-extras.length)).toEqual(extras); // …and they come after every other key
    expect(f.replies).toEqual({ abcd1234: "d" });
  }
});

spec("BS-AG-320", "a phone reply in the inbox is prompted into the 2.x session as a steer and receipted on the next frame", { timeoutMs: 60_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const variants = [
    { sid: "ses_320ok", prompt: "ok", receipt: "d" },
    { sid: "ses_320dup", prompt: "conflict", receipt: "d" },
    { sid: "ses_320err", prompt: "error", receipt: "x" },
    { sid: "ses_320none", prompt: false, receipt: "x" },
  ] as const;
  sb.write("sessions/ses_other.abcd1234.agy-inbox", '{"mid":"abcd1234","text":"not ours","ts":1}');
  sb.write("sessions/abc.abcd1234.agy-inbox", '{"mid":"abcd1234","text":"not opencode","ts":1}');
  for (const v of variants) {
    sb.write(`sessions/${v.sid}.abcd1234.agy-reply`, "q");
    sb.write(`sessions/${v.sid}.abcd1234.agy-inbox`, '{"mid":"abcd1234","text":"also run lint","ts":1}');
    const { calls } = await sb.opencode({
      mode: "v2", ctx: { prompt: v.prompt },
      steps: [v2ev("session.created", { sessionID: v.sid, title: "T" }, D), v2ev("session.execution.started", { sessionID: v.sid }), ...(v.prompt ? [{ waitCall: "prompt" }] : []), { sleep: 1800 }],
    });
    expect([v.sid, sb.file(`sessions/${v.sid}.abcd1234.agy-reply`).text]).toEqual([v.sid, v.receipt]);
    expect(sb.file(`sessions/${v.sid}.abcd1234.agy-inbox`).exists).toBe(false);
    const prompts = calls.filter((c) => c.call === "prompt");
    expect(prompts).toEqual(v.prompt ? [{ call: "prompt", input: { sessionID: v.sid, text: "also run lint", delivery: "steer", id: "msg_nomo_abcd1234" } }] : []);
    const last = (await blobsOf(sb, v.sid)).filter((f) => f.op === "update").at(-1);
    expect([v.sid, last?.replies]).toEqual([v.sid, { abcd1234: v.receipt }]);
  }
  expect(sb.file("sessions/ses_other.abcd1234.agy-inbox").text).toBe('{"mid":"abcd1234","text":"not ours","ts":1}');
  expect(sb.file("sessions/abc.abcd1234.agy-inbox").text).toBe('{"mid":"abcd1234","text":"not opencode","ts":1}');
  expect(sb.ls("sessions").filter((n) => n.startsWith("ses_other.") || n.startsWith("abc."))).toEqual(["abc.abcd1234.agy-inbox", "ses_other.abcd1234.agy-inbox"]);
});
