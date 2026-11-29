// AG: OpenCode send chain, repaint and planned-frame gate (src/opencode/plugin.ts) — the built plugin driven
// by opencode-driver.mjs (a stand-in OpenCode server process).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, TEST_PAIRING, spec, type Env, type Sandbox } from "../../harness";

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
const asked = (id: string, sessionID: string, extra: Record<string, unknown> = {}) =>
  ev("permission.asked", { id, sessionID, permission: "bash", patterns: ["ls"], metadata: { command: "ls" }, always: [], ...extra });
const FAST = { env: { NOMO_HOLD_POLL_MS: "100" } };
/** The relay's log as short lines: `event <op> <status>` / `decision` / `resolve`. */
async function relayLog(sb: Sandbox, sid: string): Promise<string[]> {
  const out: string[] = [];
  for (const q of sb.relay.requests) {
    if (q.route === "POST /v1/cc/event" && q.json.sessionId === sid) out.push(`event ${q.json.op} ${q.json.blob ? (await sb.phone.open(q.json.blob)).status : "-"}`);
    else if (q.route === "POST /v1/cc/decision" && q.json.sessionId === sid) out.push("decision");
    else if (q.route === "POST /v1/cc/decision/resolve") out.push("resolve");
  }
  return out;
}

spec("BS-AG-308", "a working frame queued behind a slow POST never lands on the card of a prompt held meanwhile", FAST, async (sb) => {
  const S = "ses_308";
  let release!: () => void;
  const parked = new Promise<void>((r) => { release = r; });
  let first = true;
  sb.relay.on("POST /v1/cc/event", async () => { if (first) { first = false; await parked; } return undefined; });
  const todo = ev("todo.updated", { sessionID: S, todos: [{ content: "a", status: "pending" }] });
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), todo, asked("per_1", S), { waitFile: go }] });
  await sb.relay.waitFor("POST /v1/cc/decision");
  release();
  await Bun.sleep(400);
  const held = await relayLog(sb, S);
  sb.write(go, "");
  await run;
  expect(held).toEqual(["event start working", "decision"]);
  expect(await relayLog(sb, S)).not.toContain("event update working");

  // Control: the same backed-up chain without the prompt sends the queued working update after the start.
  const T = "ses_308b";
  let firstT = true;
  let releaseT!: () => void;
  const parkedT = new Promise<void>((r) => { releaseT = r; });
  sb.relay.on("POST /v1/cc/event", async (q) => { if (firstT && q.json.sessionId === T) { firstT = false; await parkedT; } return undefined; });
  const runT = oc(sb, { mode: "v1", client: {}, steps: [...opened(T), ev("todo.updated", { sessionID: T, todos: [{ content: "a", status: "pending" }] }), { sleep: 300 }] });
  await sb.waitFor(() => sb.relay.events().some((e) => e.sessionId === T), { what: "the parked start" });
  await Bun.sleep(150); // the todo's working update is queued behind it by now
  releaseT();
  await runT;
  expect((await relayLog(sb, T)).filter((l) => l !== "resolve").slice(0, 2)).toEqual(["event start working", "event update working"]);
});

spec("BS-AG-305", "an ask answered at the computer resolves the phone card, then the row goes back to working", FAST, async (sb) => {
  const S = "ses_305";
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), { waitFile: go }, ev("permission.replied", { sessionID: S, requestID: "per_1", reply: "once" }), { sleep: 500 }] });
  const decision = await sb.relay.waitFor("POST /v1/cc/decision");
  sb.write(go, "");
  await run;

  const resolves = sb.relay.find("POST /v1/cc/decision/resolve");
  expect(resolves.map((q) => q.text)).toEqual([JSON.stringify({ requestId: decision.json.requestId })]);
  expect(resolves[0]!.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": PLUGIN_VERSION });
  expect(resolves[0]!.headers).not.toHaveProperty("x-cc-approvals");
  const log = await relayLog(sb, S);
  const after = log.slice(log.indexOf("resolve") + 1);
  expect(after[0]).toBe("event update working"); // the row is painted working again, never left on the card
  expect(after.at(-1)).toBe("event end done");
  expect(new Set(after.slice(0, -1))).toEqual(new Set(["event update working"]));
});

spec("BS-AG-307", "only a finished tool takes a held card down; a turn that merely ends leaves it", FAST, async (sb) => {
  const [A, B] = ["ses_307a", "ses_307b"];
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, {
    mode: "v1", client: {},
    steps: [
      ...opened(A), ...opened(B),
      asked("per_a", A, { tool: { messageID: "m1", callID: "c1" } }), asked("per_b", B, { tool: { messageID: "m2", callID: "c2" } }),
      { waitFile: go },
      ev("message.part.updated", { part: { type: "tool", sessionID: A, messageID: "m1", callID: "c1", state: { status: "completed" } } }),
      ev("session.idle", { sessionID: B }),
      { sleep: 400 }, { waitFile: `${go}2` },
    ],
  });
  const dA = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 }), sb.relay.find("POST /v1/cc/decision").find((q) => q.json.sessionId === A)!);
  sb.write(go, "");
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  await Bun.sleep(600);
  const resolves = sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json.requestId);
  const bLog = await relayLog(sb, B);
  sb.write(`${go}2`, "");
  await run;
  expect(resolves).toEqual([dA.json.requestId]);
  expect(bLog).toContain("event done done");
});

spec("BS-AG-297", "a deleted session ends its row; dispose ends every other live row exactly once", async (sb) => {
  const [S, T] = ["ses_297", "ses_297t"];
  await oc(sb, { mode: "v1", steps: [...opened(S), ev("session.deleted", { info: { id: S } }), ...opened(T), { sleep: 100 }] });
  const s = sb.relay.events().filter((e) => e.sessionId === S);
  expect(s.map((e) => e.op)).toEqual(["start", "end"]);
  expect((await sb.phone.open(s[1].blob)).status).toBe("done");
  expect(sb.relay.events().filter((e) => e.sessionId === T).map((e) => e.op)).toEqual(["start", "end"]);
});

spec("BS-AG-309", "dispose takes a pending hold's card down, then sends the end frames", FAST, async (sb) => {
  const S = "ses_309";
  const go = join(sb.root, "tmp", "go");
  const run = oc(sb, { mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), { waitFile: go }] });
  const decision = await sb.relay.waitFor("POST /v1/cc/decision");
  sb.write(go, "");
  await run;
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  const resolve = sb.relay.find("POST /v1/cc/decision/resolve");
  expect(resolve.map((q) => q.json.requestId)).toEqual([decision.json.requestId]);
  const end = sb.relay.find("POST /v1/cc/event").find((q) => q.json.op === "end")!;
  expect(resolve[0]!.n).toBeLessThan(end.n);
});
