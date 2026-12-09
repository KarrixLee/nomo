// WDA: Command intake (phone → Mac) — sealed commands arrive on the response to the helper's own
// event POST (or straight over LAN); each is authenticated, validated and de-duplicated before it
// interrupts a turn, focuses a terminal or answers a reply. One trace line per command says what happened.
import { expect } from "bun:test";
import { unlinkSync } from "node:fs";
import { expectJson, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const withLan = { NOMO_NO_SERVICES: "bridge,activity,presence" };
const traces = (sb: Sandbox) => sb.trace("focus-terminal");
const interrupt = (sb: Sandbox, sessionId: string, extra: Record<string, unknown> = {}) =>
  sb.phone.command({ kind: "interrupt-session", sessionId, ...extra });

let triggers = 0;
/** The worker hands queued commands to the next watchdog POST; a dead row makes that POST. */
async function trigger(sb: Sandbox): Promise<string> {
  const id = `trigger-${++triggers}`;
  sb.record(id, { pid: await sb.deadPid() });
  return id;
}
/** One sweep that carries `commands` back on its POST response and drains them. */
async function deliver(sb: Sandbox, commands: [id: string, blob: string][], env: Record<string, string> = {}): Promise<void> {
  for (const [id, blob] of commands) sb.relay.queueCommand(blob, id);
  await trigger(sb);
  await sb.helper.sweepOnce({ env: { ...quiet, ...env } });
}
/** The same against a running helper: wait until the drain has traced `total` commands in all. */
async function deliverLive(sb: Sandbox, commands: [id: string, blob: string][], total: number): Promise<void> {
  for (const [id, blob] of commands) sb.relay.queueCommand(blob, id);
  await trigger(sb);
  await sb.waitFor(() => traces(sb).length >= total, { what: `${total} command trace lines` });
}

spec("BS-WDA-12", "an interrupt command piggybacked on a sweep POST raises the session's flag", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await deliver(sb, [["c1", await interrupt(sb, "s1", { nonce: "n1" })]]);

  expect(sb.relay.find("POST /v1/cc/event").filter((p) => (p.reply as any)?.commands)).toHaveLength(1); // delivered once
  const flag = sb.file("sessions/s1.interrupt");
  expect(flag.mode).toBe("0600");
  expectJson(flag.json(), { at: expect.any(Number) });
  expect(traces(sb)).toEqual([expect.objectContaining({ id: "c1", sessionId: "s1", kind: "interrupt-session", agent: "claude", result: "interrupt-flagged" })]);
});

spec("BS-WDA-13", "a replayed nonce, a repeated id and a second tap in one batch never act twice", async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  const blob = await interrupt(sb, "s1");
  const flagGone = () => !sb.file("sessions/s1.interrupt").exists;
  await deliverLive(sb, [["c1", blob]], 1);
  expect(flagGone()).toBe(false);
  unlinkSync(sb.path("sessions/s1.interrupt")); // the hook consumed it

  await deliverLive(sb, [["c2", blob]], 2); // the same sealed command under a fresh id
  await deliverLive(sb, [["c1", blob]], 3); // the same delivery again
  expect(flagGone()).toBe(true);
  await deliverLive(sb, [["c3", await interrupt(sb, "s1")], ["c4", await interrupt(sb, "s1")]], 5);

  expect(traces(sb).map((t) => [t.id, t.result, t.why])).toEqual([
    ["c1", "interrupt-flagged", undefined],
    ["c2", "replay", undefined],
    ["c1", "duplicate", "id"],
    ["c3", "interrupt-flagged", undefined],
    ["c4", "duplicate", "batch"],
  ]);
  expect(flagGone()).toBe(false);
});

spec("BS-WDA-14", "a command sealed under another key, or tampered with, is refused as decrypt-failed", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  const foreign = await sb.phone.seal({ kind: "interrupt-session", sessionId: "s1", ts: Date.now(), nonce: "f1" }, new Uint8Array(32).fill(9));
  const bytes = Buffer.from(await interrupt(sb, "s1"), "base64");
  bytes[20] ^= 0x01;
  await deliver(sb, [["c1", foreign], ["c2", bytes.toString("base64")]]);

  expect(traces(sb).map((t) => [t.id, t.result])).toEqual([["c1", "decrypt-failed"], ["c2", "decrypt-failed"]]);
  expect(sb.file("sessions/s1.interrupt").exists).toBe(false);
});

spec("BS-WDA-15", "only a sealed ts inside [now − 120 s, now + 30 s] (epoch ms) is fresh", { entries: ["cc-watchdog"] }, async (sb) => {
  // The helper's clock is pinned half a second before T, so each pair straddles its edge by ±1.5 s
  // whatever the start-up costs (NOMO_TEST_NOW_MS keeps ticking from there).
  const T = Date.now();
  const cases = { old: T - 121_000, inside: T - 119_000, future: T + 31_000, skewed: T + 29_000, seconds: Math.floor(T / 1000) };
  const commands: [string, string][] = [];
  for (const [id, ts] of Object.entries(cases)) {
    sb.record(id, { lastEvent: "working", op: "update" });
    commands.push([id, await interrupt(sb, id, { ts })]);
  }
  await deliver(sb, commands, { NOMO_TEST_NOW_MS: String(T - 500) });

  const byId = Object.fromEntries(traces(sb).map((t) => [t.id, t]));
  expect(byId.inside.result).toBe("interrupt-flagged");
  expect(byId.skewed.result).toBe("interrupt-flagged");
  for (const id of ["old", "future", "seconds"]) expect(byId[id].result).toBe("stale");
  expect(byId.old.age).toBeGreaterThan(120_000);
  expect(byId.future.age).toBeLessThan(-30_000);
  expect(byId.seconds.age).toBeGreaterThan(1e12); // seconds read as ms: decades stale
  expect(Object.keys(cases).filter((id) => sb.file(`sessions/${id}.interrupt`).exists)).toEqual(["inside", "skewed"]);
});

spec("BS-WDA-16", "an unknown kind, an untracked session and a non-command payload are refused and write nothing", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await deliver(sb, [
    ["c1", await sb.phone.seal({ kind: "rm-rf", sessionId: "s1", ts: Date.now(), nonce: "a" })],
    ["c2", await interrupt(sb, "nope")],
    ["c3", await sb.phone.seal({ hello: 1 })],
  ]);

  expect(traces(sb).map((t) => [t.id, t.result])).toEqual([["c1", "bad-kind"], ["c2", "unknown-session"], ["c3", "malformed"]]);
  expect(sb.ls("sessions")).toEqual(["s1.json"]);
});

spec("BS-WDA-17", "an interrupt for a turn that is already done raises no flag (it would stop the next turn)", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.record("s1", { op: "done", lastEvent: "done", sentDone: true });
  await deliver(sb, [["c1", await interrupt(sb, "s1")]]);

  expect(traces(sb)).toEqual([expect.objectContaining({ id: "c1", result: "not-running" })]);
  expect(sb.file("sessions/s1.interrupt").exists).toBe(false);
});

spec("BS-WDA-18", "at most 8 commands are taken from one response", async (sb) => {
  const commands: { id: string; blob: string }[] = [];
  for (let i = 1; i <= 9; i++) {
    sb.record(`s${i}`, { lastEvent: "working", op: "update" });
    commands.push({ id: `c${i}`, blob: await interrupt(sb, `s${i}`) });
  }
  // Only the trigger's POST carries them (the nine live rows may post on the same sweep).
  const id = await trigger(sb);
  sb.relay.on("POST /v1/cc/event", (req) => (req.json.sessionId === id ? { json: { ok: true, commands } } : undefined));
  await sb.helper.sweepOnce({ env: quiet });

  expect(traces(sb).map((t) => t.id)).toEqual(["c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8"]);
  expect(sb.file("sessions/s9.interrupt").exists).toBe(false);
});

spec("BS-WDA-20", "a LAN command acts at once, and its worker twin then reads as a replay", async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "1000" } });
  await sb.lanReady();
  const blob = await interrupt(sb, "s1");

  const t0 = Date.now();
  const lan = await sb.phone.lan("command", { blob });
  expect(lan.reply?.payload).toEqual({ ok: true });
  // The helper writes the flag, then its focus-terminal line: wait for both, or a read between them sees no
  // line (54 ms apart on a macOS runner).
  await sb.waitFor(() => sb.file("sessions/s1.interrupt").exists && traces(sb).length > 0, { what: "s1.interrupt and its focus-terminal line", timeoutMs: 1000 });
  expect(Date.now() - t0).toBeLessThan(1000);
  expect(traces(sb)).toEqual([expect.objectContaining({ id: `lan:${lan.nonce}`, result: "interrupt-flagged" })]);

  await deliverLive(sb, [["c1", blob]], 2);
  expect(traces(sb)[1]).toMatchObject({ id: "c1", result: "replay" });
});

spec("BS-WDA-21", "a LAN answer is echoed to /decision/resolve once, after the echo delay, never as a gone strike", async (sb) => {
  const SCALE = 0.1; // NOMO_TIME_SCALE: the 5 s echo delay becomes 500 ms
  const config = sb.file("config.json").text;
  await sb.helper.start({ env: { ...withLan, NOMO_TIME_SCALE: String(SCALE), NOMO_POLL_MS: "100" } });
  await sb.lanReady();
  const answerBlob = await sb.phone.answer({ requestId: "req-1", decision: "allow" });

  const t0 = Date.now();
  expect((await sb.phone.lan("answer", { requestId: "req-1", answerBlob })).reply?.payload).toEqual({ ok: true });
  const resolve = await sb.relay.waitFor("POST /v1/cc/decision/resolve", { answered: true });
  await Bun.sleep(300);
  await sb.helper.stop();

  expect(resolve.at - t0).toBeGreaterThanOrEqual(5000 * SCALE);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(resolve.text).toBe('{"requestId":"req-1"}');
  expect(Object.keys(resolve.headers)).toEqual(expect.arrayContaining(["content-type", "x-cc-pairing", "x-cc-auth", "x-cc-version"]));
  expect(resolve.headers).not.toHaveProperty("x-cc-role");
  expect(resolve.status).toBe(404); // the relay has no such decision
  expect(sb.file("config.json").text).toBe(config);
  expect(sb.file("gone-strikes").exists).toBe(false);
  // A 404 is a response ("already gone"), not a failed echo (plan D40's line is only for no response).
  expect(sb.trace("lan").filter((l) => l.result === "echo-failed")).toEqual([]);
});

spec("BS-WDA-22", "a reply to a non-reply agent is refused honestly (receipt x); a held session's card carries it, nothing is posted", async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  sb.record("s1", { lastEvent: "working", op: "update", blob });
  sb.record("s2", { lastEvent: "working", op: "update", blob });
  sb.write("sessions/s2.hold", { blob: await sb.phone.seal({ status: "decisionPending", title: "T", permissionRequestId: "r1" }), at: Date.now(), pid: sb.livePid() });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  for (const id of ["s1", "s2"]) await sb.waitFor(() => sb.relay.events().some((e) => e.sessionId === id), { what: `the greet beat for ${id}` });
  const before = sb.relay.requests.length;

  const send = (sessionId: string, mid: string) => sb.phone.command({ kind: "send-message", sessionId, mid, text: "hi" });
  await deliverLive(sb, [["c1", await send("s1", "mid-aaaaaaaa")], ["c2", await send("s2", "mid-bbbbbbbb")]], 2);
  const receipt = await sb.waitFor(() => sb.relay.events().slice(before).find((e) => e.sessionId === "s1"), { what: "s1's receipt POST" });
  await Bun.sleep(300); // a few more sweeps

  expect(traces(sb).map((t) => [t.id, t.result])).toEqual([["c1", "unsupported"], ["c2", "unsupported"]]);
  expect(sb.file("sessions/s1.mid-aaaaaaaa.agy-reply").text).toBe("x");
  const s1 = sb.file("sessions/s1.json").json();
  expect(await sb.phone.open(s1.blob)).toEqual({ status: "working", title: "T", replies: { "mid-aaaaaaaa": "x" } });
  expectJson(receipt, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob: s1.blob });

  expect(sb.file("sessions/s2.mid-bbbbbbbb.agy-reply").text).toBe("x");
  const card = await sb.phone.open(sb.file("sessions/s2.hold").json().blob);
  expect(card).toEqual({ status: "decisionPending", title: "T", permissionRequestId: "r1", replies: { "mid-bbbbbbbb": "x" } });
  expect(sb.relay.events().slice(before).filter((e) => e.sessionId === "s2")).toEqual([]);
});

spec("BS-WDA-45", "a Codex interrupt goes to the app-server as turn/interrupt; no turn id or no daemon is reported, not sent", async (sb) => {
  const app = await sb.codexAppServer();
  sb.record("s1", { agent: "codex", title: "T", lastEvent: "working", turnId: "t1" });
  sb.record("s2", { agent: "codex", title: "T", lastEvent: "working" });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" } });
  await app.waitFor("the bridge's handshake", (m) => m.method === "thread/loaded/list");

  await deliverLive(sb, [["c1", await interrupt(sb, "s1")], ["c2", await interrupt(sb, "s2")]], 2);
  const interrupts = () => app.received().filter((m) => m.method === "turn/interrupt");
  expect(interrupts().map((m) => m.params)).toEqual([{ threadId: "s1", turnId: "t1" }]);
  expect(traces(sb).map((t) => [t.id, t.result])).toEqual([["c1", "interrupt-sent"], ["c2", "no-turn"]]);

  app.send({ $endStdout: true }); // the daemon goes away: its proxy's stdout ends, its socket is gone
  await app.stop();
  await sb.waitFor(() => sb.trace("codex-bridge-down").length > 0, { what: "the helper to notice the daemon is gone" });
  await deliverLive(sb, [["c3", await interrupt(sb, "s1")]], 3);
  expect(traces(sb)[2]).toMatchObject({ id: "c3", result: "bridge-unavailable" });
  expect(interrupts()).toHaveLength(1);
});

spec("BS-WDA-44", "Open on Mac focuses the TUI's terminal, and releases only a live Codex request_user_input hold", { platforms: ["darwin"] }, async (sb) => {
  // A real TUI per session; its command line names the terminal app (kitty) so focus is deterministic.
  const claude = await sb.tty("/Applications/kitty.app/Contents/MacOS/claude");
  const picker = await sb.tty("/Applications/kitty.app/Contents/MacOS/codex");
  const asked = await sb.tty("/Applications/kitty.app/Contents/MacOS/codex");
  sb.record("s1", { pid: claude.pid, lastEvent: "needsAttention", op: "update", prio: 1 });
  const card = { status: "decisionPending", title: "T", agent: "codex", permissionToolName: "request_user_input" };
  for (const [id, pid, extra] of [["s2", picker.pid, { permissionRequestId: "req-44" }], ["s3", asked.pid, { permissionRequestId: "req-45", permissionQuestions: [{ question: "Which?" }] }]] as const) {
    sb.record(id, { agent: "codex", title: "T", pid, lastEvent: "needsAttention", op: "update", prio: 1 });
    sb.write(`sessions/${id}.hold`, { blob: await sb.phone.seal({ ...card, ...extra }), at: Date.now(), pid: sb.livePid() });
  }
  await sb.helper.start({ env: { ...withLan, NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("lan.json").exists, { what: "lan.json (listener bound)" });
  const focus = (sessionId: string) => sb.phone.command({ kind: "focus-terminal", sessionId });
  const t0 = Math.floor(Date.now() / 1000);
  await deliverLive(sb, [["c1", await focus("s1")], ["c2", await focus("s2")], ["c3", await focus("s3")]], 3);

  const byId = Object.fromEntries(traces(sb).map((t) => [t.id, t]));
  expect(byId.c1).toMatchObject({ result: "focused", pid: claude.pid, agent: "claude", via: "app-activate" });
  expect(byId.c2).toMatchObject({ result: "focused", pid: picker.pid, agent: "codex", releasedTuiInput: true });
  expect(byId.c3).toMatchObject({ result: "focused", pid: asked.pid, agent: "codex" });
  expect(byId.c3).not.toHaveProperty("releasedTuiInput");
  const calls = sb.fakeCalls("osascript");
  expect(calls).toHaveLength(3);
  for (const argv of calls) expect(argv.join(" ")).toContain("net.kovidgoyal.kitty");

  const released = await sb.phone.lan("answer-poll", { requestId: "req-44" });
  expect(released.reply?.payload.status).toBe("answered");
  const answer = await sb.phone.open(released.reply!.payload.answerBlob);
  expectJson(answer, { requestId: "req-44", decision: "allow", ts: expect.any(Number) });
  expect(answer.ts).toBeGreaterThanOrEqual(t0); // epoch SECONDS
  expect(answer.ts).toBeLessThanOrEqual(Math.floor(Date.now() / 1000));
  expect((await sb.relay.waitFor("POST /v1/cc/decision/resolve")).json).toEqual({ requestId: "req-44" });
  expect((await sb.phone.lan("answer-poll", { requestId: "req-45" })).reply?.payload).toEqual({ status: "pending" });
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json.requestId)).toEqual(["req-44"]);
});
