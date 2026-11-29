// AG: OpenCode session-state reducer (src/opencode/state.ts) — the built plugin driven by opencode-driver.mjs
// (a stand-in OpenCode server process).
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
const blobsOf = (sb: Sandbox, sid: string): Promise<Record<string, any>[]> => Promise.all(sb.relay.events().filter((e) => e.sessionId === sid).map(async (e) => ({ op: e.op, prio: e.prio, ...(e.blob ? await sb.phone.open(e.blob) : {}) })));

spec("BS-AG-286", "a session that is created but never goes busy sends nothing at all", async (sb) => {
  const S = "ses_286";
  await oc(sb, {
    mode: "v1",
    steps: [ev("session.created", { info: { id: S, title: "Fork" } }), ev("session.idle", { sessionID: S }), ev("todo.updated", { sessionID: S, todos: [{ content: "a", status: "pending" }] }), ev("session.deleted", { info: { id: S } }), { sleep: 100 }],
  });
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
});

spec("BS-AG-287", "identical busy frames are sent once; a title change rides the next busy, not a frame of its own", async (sb) => {
  const S = "ses_287";
  await oc(sb, { mode: "v1", steps: [...opened(S), busy(S), busy(S), ev("session.updated", { info: { id: S, title: "New" } }), { sleep: 100 }, busy(S), { sleep: 100 }] });
  const frames = await blobsOf(sb, S);
  expect(frames.map((f) => `${f.op} ${f.title}`)).toEqual(["start Work", "update New", "end New"]);
});

spec("BS-AG-292", "the model is the bare id of the newest assistant message; a user message changes nothing", async (sb) => {
  const S = "ses_292";
  await oc(sb, {
    mode: "v1",
    steps: [
      ev("session.created", { info: { id: S, title: "T" } }),
      ev("message.updated", { sessionID: S, info: { id: "m1", sessionID: S, role: "assistant", providerID: "anthropic", modelID: "claude-sonnet-4-5" } }),
      busy(S),
      ev("message.updated", { sessionID: S, info: { id: "m2", sessionID: S, role: "user", providerID: "openai", modelID: "gpt-5" } }),
      ev("todo.updated", { sessionID: S, todos: [{ content: "a", status: "pending" }] }), { sleep: 100 },
    ],
  });
  const frames = await blobsOf(sb, S);
  expect(frames.map((f) => `${f.op} ${f.model}`)).toEqual(["start claude-sonnet-4-5", "update claude-sonnet-4-5", "end claude-sonnet-4-5"]);
});

spec("BS-AG-291", "OpenCode's default session title is never shown", async (sb) => {
  const S = "ses_291";
  await oc(sb, { mode: "v1", steps: [ev("session.created", { info: { id: S, title: "New session - 2026-08-19T03:12:11.101Z" } }), busy(S), { sleep: 100 }] });
  const [first] = await blobsOf(sb, S);
  expect(first!.op).toBe("start");
  expect(first!.title).toBe(""); // the blob's "no title" (the key is always present; empty = the phone shows the folder)
});

spec("BS-AG-293", "plan mode rides the working detail as lowercase `planning` until an assistant message names another agent", async (sb) => {
  const S = "ses_293";
  await oc(sb, {
    mode: "v1",
    steps: [
      ev("session.created", { info: { id: S, title: "T", agent: "plan" } }), busy(S),
      ev("message.updated", { sessionID: S, info: { id: "m1", sessionID: S, role: "assistant", agent: "build" } }),
      ev("todo.updated", { sessionID: S, todos: [{ content: "a", status: "pending" }] }),
      ev("session.updated", { info: { id: S, agent: "plan" } }),
      ev("todo.updated", { sessionID: S, todos: [{ content: "b", status: "pending" }] }),
      ev("session.idle", { sessionID: S }), { sleep: 100 },
    ],
  });
  const frames = await blobsOf(sb, S);
  expect(frames.map((f) => `${f.op} ${f.status} ${f.detail ?? "-"}`)).toEqual([
    "start working planning", "update working -", "update working -", "done done -", "end done -",
  ]);
});

spec("BS-AG-296", "a busy for a session never seen created is adopted as an update; an idle for one never seen does nothing", async (sb) => {
  await oc(sb, { mode: "v1", steps: [busy("ses_296x"), ev("session.status", { sessionID: "ses_296y", status: { type: "idle" } }), { sleep: 100 }] });
  expect(sb.relay.events().filter((e) => e.sessionId === "ses_296x").map((e) => e.op)).toEqual(["update", "end"]);
  expect(sb.relay.events().filter((e) => e.sessionId === "ses_296y")).toEqual([]);
});

spec("BS-AG-290", "a retry carries the fixed `retrying` detail, never the provider's message, and a retry storm is one frame", async (sb) => {
  const S = "ses_290";
  const retry = ev("session.status", { sessionID: S, status: { type: "retry", message: "429 too many", attempt: 2 } });
  await oc(sb, { mode: "v1", steps: [...opened(S), retry, retry, retry, retry, retry, { sleep: 100 }] });
  const updates = sb.relay.events().filter((e) => e.sessionId === S && e.op === "update");
  expect(updates).toHaveLength(1);
  const text = await sb.phone.openText(updates[0].blob);
  expect(JSON.parse(text).detail).toBe("retrying");
  expect(text).not.toContain("429");
  expect(text).not.toContain("too many");
});
