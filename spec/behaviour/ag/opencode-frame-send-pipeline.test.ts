// AG: OpenCode frame send pipeline (src/opencode/plugin.ts `send`, `ocExtraFields`) — the built plugin driven
// by opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Env, type Sandbox } from "../../harness";

const DRIVER = join(import.meta.dir, "opencode-driver.mjs");
let seq = 0;
/** Run one OpenCode scenario (see opencode-driver.mjs) and return its exit and the host calls it logged. */
async function oc(sb: Sandbox, scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}) {
  const n = ++seq;
  const dir = join(sb.root, "tmp");
  const log = join(dir, `oc-${n}.calls.jsonl`);
  const directory = join(sb.root, "work", "api");
  mkdirSync(directory, { recursive: true });
  sb.write(join(dir, `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
  const r = await sb.exec([process.execPath, DRIVER, join(dir, `oc-${n}.json`), ...(opts.argv ?? [])], { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
  const calls: any[] = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  return { r, calls, directory };
}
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
  const run = oc(sb, { mode: "v1", steps: [...opened(S), ev("todo.updated", { sessionID: S, todos }), ev("todo.updated", { sessionID: S, todos }), { waitFile: go }] });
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
  await oc(sb, { mode: "v1", steps: [...opened(T), ev("todo.updated", { sessionID: T, todos: big }), { sleep: 200 }] });
  const full = sb.relay.find("POST /v1/cc/full");
  expect(full.length).toBeGreaterThan(0); // the cut update (and the end frame at dispose, which carries the plan too)
  for (const q of full) expect([q.json.sessionId, q.json.what]).toEqual([T, "plan"]);
  const whole = await sb.phone.openText(full[0]!.json.blob);
  expect(whole).toContain("step 59");
});

spec("BS-AG-288", "an update the relay refused is sent again on the next identical busy; a delivered one is not", async (sb) => {
  const S = "ses_288";
  let refused = false;
  sb.relay.on("POST /v1/cc/event", (q) => (q.json.op === "update" && !refused ? ((refused = true), { status: 500, json: { error: "boom" } }) : undefined));
  await oc(sb, { mode: "v1", steps: [...opened(S), ev("session.updated", { info: { id: S, title: "Renamed" } }), busy(S), busy(S), busy(S), { sleep: 100 }] });
  const sent = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === S);
  expect(sent.map((q) => [q.json.op, q.status])).toEqual([["start", 200], ["update", 500], ["update", 200], ["end", 200]]);
});

spec("BS-AG-289", "a done the relay refused is owed: the next idle sends it again, and once delivered the debt is cleared", async (sb) => {
  const S = "ses_289";
  let refused = false;
  sb.relay.on("POST /v1/cc/event", (q) => (q.json.op === "done" && !refused ? ((refused = true), { status: 500, json: { error: "boom" } }) : undefined));
  const go = join(sb.root, "tmp", "go");
  const idle = ev("session.status", { sessionID: S, status: { type: "idle" } });
  const run = oc(sb, { mode: "v1", steps: [...opened(S), ev("session.idle", { sessionID: S }), idle, idle, { sleep: 200 }, { waitFile: go }] });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 3 });
  await Bun.sleep(300);
  const rec = sb.file(`sessions/${S}.json`).json();
  sb.write(go, "");
  await run;

  const sent = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === S);
  expect(sent.map((q) => [q.json.op, q.status])).toEqual([["start", 200], ["done", 500], ["done", 200], ["end", 200]]);
  expect(rec.donePending).toBeUndefined();
});

spec("BS-AG-315", "2.x honest states ride append-last blob keys in a fixed order", async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_315";
  sb.write(`sessions/${S}.abcd1234.agy-reply`, "d"); // a receipt, so every frame also carries `replies`
  await oc(sb, {
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D),
      v2ev("session.execution.started", { sessionID: S }),
      v2ev("session.retry.scheduled", { sessionID: S, at: 1795478150500, error: { status: 429 } }),
      v2ev("session.compaction.started", { sessionID: S }),
      v2ev("session.created", { sessionID: "ses_315c", parentID: S, title: "child" }, D),
      v2ev("session.execution.started", { sessionID: "ses_315c" }),
      v2ev("session.execution.failed", { sessionID: S, error: { message: "bad\nkey" } }),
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
  expect(failed).toMatchObject({ outcome: "failed", outcomeReason: "bad key", bgAgents: 1 });
  expect(interrupted).toMatchObject({ outcome: "interrupted" });
  expect(interrupted).not.toHaveProperty("outcomeReason");

  const ORDER = ["controls", "phase", "retryAt", "retryReason", "outcome", "outcomeReason", "bgAgents", "replies"];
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
    const { calls } = await oc(sb, {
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
