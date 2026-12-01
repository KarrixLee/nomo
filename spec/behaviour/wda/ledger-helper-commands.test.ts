// WDA (ledger GAP fill, NOM-226): command intake — a failed focus never releases a hold, agents without a
// TUI locator are unsupported, the interrupt goes out per agent, and reply commands' batch / receipt rules.
import { expect } from "bun:test";
import { statSync } from "node:fs";
import { expectJson, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const withLan = { NOMO_NO_SERVICES: "bridge,activity,presence" };
const traces = (sb: Sandbox) => sb.trace("focus-terminal");

let triggers = 0;
/** The worker hands queued commands to the next watchdog POST; a dead row makes that POST. */
async function trigger(sb: Sandbox): Promise<string> {
  const id = `trigger-${++triggers}`;
  sb.record(id, { pid: await sb.deadPid() });
  return id;
}
async function deliver(sb: Sandbox, commands: [id: string, blob: string][]): Promise<void> {
  for (const [id, blob] of commands) sb.relay.queueCommand(blob, id);
  await trigger(sb);
  await sb.helper.sweepOnce({ env: quiet });
}
async function deliverLive(sb: Sandbox, commands: [id: string, blob: string][], total: number): Promise<void> {
  for (const [id, blob] of commands) sb.relay.queueCommand(blob, id);
  await trigger(sb);
  await sb.waitFor(() => traces(sb).length >= total, { what: `${total} command trace lines` });
}
const send = (sb: Sandbox, sessionId: string, mid: string, kind = "send-message") => sb.phone.command({ kind, sessionId, mid, text: "hi" });

spec("BS-WDA-54", "a focus whose osascript fails does not release the live Codex request_user_input hold", { platforms: ["darwin"] }, async (sb) => {
  sb.fakeBin("osascript", "exit 1");
  const tui = await sb.tty("/Applications/kitty.app/Contents/MacOS/codex");
  sb.record("s1", { agent: "codex", title: "T", pid: tui.pid, lastEvent: "needsAttention", op: "update", prio: 1 });
  const card = { status: "decisionPending", title: "T", agent: "codex", permissionToolName: "request_user_input", permissionRequestId: "req-54" };
  sb.write("sessions/s1.hold", { blob: await sb.phone.seal(card), at: Date.now(), pid: sb.livePid() });
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  await deliverLive(sb, [["c1", await sb.phone.command({ kind: "focus-terminal", sessionId: "s1" })]], 1);

  expect(traces(sb)[0]).toMatchObject({ id: "c1", result: "osascript-failed", agent: "codex", pid: tui.pid });
  expect(traces(sb)[0]).not.toHaveProperty("releasedTuiInput");
  expect(sb.fakeCalls("osascript").length).toBeGreaterThan(0);
  expect((await sb.phone.lan("answer-poll", { requestId: "req-54" })).reply?.payload).toEqual({ status: "pending" });
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);
});

spec("BS-WDA-55", "focus-terminal for an agent with no TUI locator (Cursor, Antigravity, Devin) is unsupported and runs no osascript", { entries: ["cc-watchdog"] }, async (sb) => {
  const agents = ["cursor", "antigravity", "devin"];
  for (const agent of agents) sb.record(agent, { agent, title: "T", lastEvent: "needsAttention", op: "update", prio: 1 });
  await deliver(sb, await Promise.all(agents.map(async (a) => [`c-${a}`, await sb.phone.command({ kind: "focus-terminal", sessionId: a })] as [string, string])));

  expect(traces(sb).map((t) => [t.id, t.agent, t.result])).toEqual(agents.map((a) => [`c-${a}`, a, "unsupported"]));
  expect(sb.fakeCalls("osascript")).toEqual([]);
});

spec("BS-WDA-56", "the phone's interrupt is dispatched per agent: Antigravity, Devin and OpenCode flags; Cursor and unknown agents unsupported", { entries: ["cc-watchdog"] }, async (sb) => {
  const ids = { agy: "antigravity", dv: "devin", oc: "opencode", cur: "cursor", fut: "futureagent" } as const;
  for (const [id, agent] of Object.entries(ids)) sb.record(id, { agent, title: "T", lastEvent: "working", op: "update", turnId: "t1" });
  const sessions = () => sb.ls("sessions").filter((f) => !f.startsWith("trigger-"));
  const before = sessions();
  await deliver(sb, await Promise.all(Object.keys(ids).map(async (id) => [`c-${id}`, await sb.phone.command({ kind: "interrupt-session", sessionId: id })] as [string, string])));

  expect(traces(sb).map((t) => [t.sessionId, t.agent, t.result])).toEqual([
    ["agy", "antigravity", "interrupt-flagged"],
    ["dv", "devin", "interrupt-flagged"],
    ["oc", "opencode", "interrupt-flagged"],
    ["cur", "cursor", "unsupported"],
    ["fut", "futureagent", "unsupported"],
  ]);
  const flags = ["agy.agy-interrupt", "dv.interrupt", "oc.oc-interrupt"];
  expect(sessions()).toEqual([...before, ...flags].sort());
  for (const f of flags) {
    expect(sb.file(`sessions/${f}`).mode).toBe("0600");
    expectJson(sb.file(`sessions/${f}`).json(), { at: expect.any(Number) });
  }
  expect(sb.relay.events().filter((e) => e.sessionId in ids)).toEqual([]);
});

spec("BS-WDA-57", "two messages with different mids to one Antigravity session in one batch are both queued; the same mid twice is a batch duplicate", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("ag1", { agent: "antigravity", title: "T", lastEvent: "working", op: "update", transcript: sb.path("~/.gemini/antigravity-cli/brain/ag1/transcript.jsonl") });
  await deliver(sb, [
    ["c1", await send(sb, "ag1", "mid-aaaaaaaa")],
    ["c2", await send(sb, "ag1", "mid-bbbbbbbb")],
    ["c3", await send(sb, "ag1", "mid-bbbbbbbb")],
  ]);

  expect(traces(sb).map((t) => [t.id, t.result, t.why ?? t.mid])).toEqual([
    ["c1", "reply-queued", "mid-aaaaaaaa"],
    ["c2", "reply-queued", "mid-bbbbbbbb"],
    ["c3", "duplicate", "batch"],
  ]);
  expect(sb.file("sessions/ag1.mid-aaaaaaaa.agy-reply").text).toBe("q");
  expect(sb.file("sessions/ag1.mid-bbbbbbbb.agy-reply").text).toBe("q");
});

spec("BS-WDA-58", "a non-reply agent's x receipt is written and published once; a cancel of nothing writes and publishes nothing", { entries: ["cc-watchdog"] }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  sb.record("s1", { lastEvent: "working", op: "update", blob });
  // A greet beat restates the stored blob verbatim; each receipt publish seals a NEW blob (fresh IV).
  const published = () => [...new Set(sb.relay.events().filter((e) => e.sessionId === "s1" && e.blob !== blob).map((e) => e.blob))];
  await deliver(sb, [
    ["c1", await send(sb, "s1", "mid-aaaaaaaa")],
    ["c2", await send(sb, "s1", "mid-aaaaaaaa")], // the phone's re-send, same batch
    ["c3", await send(sb, "s1", "mid-bbbbbbbb", "cancel-message")],
  ]);
  expect(traces(sb).map((t) => [t.id, t.result])).toEqual([["c1", "unsupported"], ["c2", "duplicate"], ["c3", "unsupported"]]);
  const receipt = sb.path("sessions/s1.mid-aaaaaaaa.agy-reply");
  expect(sb.file(receipt).text).toBe("x");
  expect(sb.file("sessions/s1.mid-bbbbbbbb.agy-reply").exists).toBe(false);
  expect(published()).toHaveLength(1); // one receipt publish, none for the cancel
  expect(await sb.phone.open(published()[0])).toEqual({ status: "working", title: "T", replies: { "mid-aaaaaaaa": "x" } });

  // A later re-send of the same mid: the receipt is left as it is and nothing is published.
  const aged = Date.now() - 60_000;
  sb.write(receipt, "x", { mtimeMs: aged });
  await deliver(sb, [["c4", await send(sb, "s1", "mid-aaaaaaaa")]]);
  expect(traces(sb).at(-1)).toMatchObject({ id: "c4", result: "unsupported" });
  expect(Math.abs(statSync(receipt).mtimeMs - aged)).toBeLessThan(1000);
  expect(published()).toHaveLength(1);
});

spec("BS-WDA-60", "a Codex interrupt the app-server refuses with a JSON-RPC error is traced interrupt-failed, and nothing is retried", async (sb) => {
  const app = await sb.codexAppServer({ errors: { "turn/interrupt": { code: -32600, message: "no active turn" } } });
  sb.record("s1", { agent: "codex", title: "T", lastEvent: "working", turnId: "t1" });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" } });
  await app.waitFor("the bridge's handshake", (m) => m.method === "thread/loaded/list");
  await deliverLive(sb, [["c1", await sb.phone.command({ kind: "interrupt-session", sessionId: "s1" })]], 1);

  expect(app.received().filter((m) => m.method === "turn/interrupt").map((m) => m.params)).toEqual([{ threadId: "s1", turnId: "t1" }]);
  expect(traces(sb)).toHaveLength(1);
  expect(traces(sb)[0]).toMatchObject({ id: "c1", sessionId: "s1", agent: "codex", result: "interrupt-failed" });
  expect(sb.ls("sessions").filter((f) => f.startsWith("s1."))).toEqual(["s1.json"]); // no hook flag instead
});
