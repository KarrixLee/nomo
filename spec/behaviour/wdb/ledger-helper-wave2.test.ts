// WDB (ledger wave 2, NOM-226): the branches the first ledger pass left partial — the done-debt trace's
// exact keys, a Codex retire through a located TUI, stale holds that never defer a debt, the hold prune's
// resolve set, a healthy Codex daemon's bridge over many cycles and a re-pair, one proxy death in a shared
// cooldown, and the update-debt / reseal edges.
import { expect } from "bun:test";
import { crypto, expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const bridgeOn = { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" };
const MIN = 60_000;
const debt = (ts: number) => ({ lastEvent: "done", op: "done", sentDone: true, donePending: true, ts, title: "T" });
const postsFor = (sb: Sandbox, id: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === id);
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const sealed = (sb: Sandbox, status = "working", extra: object = {}) =>
  sb.phone.seal({ status, title: "T", machine: "Test Mac", label: "proj", pluginVersion: PLUGIN_VERSION, ...extra });

spec("BS-WDB-60", "a failed done re-post's breadcrumb carries exactly why (status, or error) and how long — no envelope field", async (sb) => {
  const tsA = Date.now() - 10_000;
  sb.record("a", debt(tsA));
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  await sb.helper.sweepOnce({ env: quiet });
  sb.record("b", debt(Date.now() - 10_000));
  sb.relay.on("POST /v1/cc/event", { drop: true });
  await sb.helper.sweepOnce({ env: quiet });

  const lines = sb.trace("pending-done");
  const a = lines.find((l) => l.sessionId === "a")!;
  const b = lines.find((l) => l.sessionId === "b")!;
  expect(Object.keys(a).sort()).toEqual(["at", "attempts", "delivered", "event", "ms", "outcome", "pid", "sessionId", "status", "ts"]);
  expect(a).toMatchObject({ outcome: "failed", delivered: false, attempts: 0, status: 503, at: Math.floor(tsA / 1000) });
  expect(Object.keys(b).sort()).toEqual(["at", "attempts", "delivered", "error", "event", "ms", "outcome", "pid", "sessionId", "ts"]);
  expect(b).toMatchObject({ outcome: "failed", delivered: false, error: expect.any(String) });
  for (const l of [a, b]) expect(l.ms).toBeGreaterThanOrEqual(0);
});

spec("BS-WDB-61", "a Codex done row whose TUI is found by locating (nothing cached) becomes the owner marker, and its retire line names that TUI; a not-yet-eligible row leaves no line", async (sb) => {
  const tui = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/proj") });
  const ts = Date.now() - 76 * MIN;
  sb.record("cx1", { agent: "codex", pid: tui.pid, lastEvent: "done", op: "done", sentDone: true, title: "T", ts });
  sb.record("young", { lastEvent: "done", op: "done", sentDone: true, title: "T", ts: Date.now() - 74 * MIN });
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "cx1").map((r) => r.json.op)).toEqual(["end"]);
  expectJson(sb.file("sessions/cx1.json").json(), {
    pid: tui.pid, machine: TEST_PAIRING.machineName, label: "proj", ts, agent: "codex", tuiPid: tui.pid, retiredAt: expect.any(Number),
  });
  expect(sb.trace("retire")).toEqual([expect.objectContaining({ sessionId: "cx1", reason: "idle-done", recordTs: ts, tuiPid: tui.pid, outcome: "retired" })]);
  expect(sb.ls("sessions").filter((f) => f.startsWith("codex-pid-"))).toEqual([]); // discovery stays off the TUI
  expect(sb.file("sessions/young.json").exists).toBe(true);
});

spec("BS-WDB-62", "a done debt is still paid under a stale hold: a dead holder's, or a live holder's marker past 10 min", async (sb) => {
  const holds = { d1: { pid: await sb.deadPid(), at: Date.now() }, d2: { pid: sb.livePid(), at: Date.now() - 11 * MIN } };
  for (const [id, h] of Object.entries(holds)) {
    sb.record(id, debt(Date.now() - 10_000));
    sb.relay.sessions.set(id, { lastTs: Date.now() - 60_000, ended: false }); // the relay holds the row (D78)
    sb.write(`sessions/${id}.hold`, { blob: "card", ...h });
  }
  await sb.helper.sweepOnce({ env: quiet });

  for (const id of Object.keys(holds)) {
    expect({ id, ops: postsFor(sb, id).map((r) => `${r.json.op}:${r.status}`) }).toEqual({ id, ops: ["done:200"] });
    expect(sb.file(`sessions/${id}.json`).json()).not.toHaveProperty("donePending");
  }
  expect(sb.trace("pending-done").filter((l) => l.outcome === "held")).toEqual([]);
});

spec("BS-WDB-63", "the prune resolves only a dead holder's named card; an id-less dead marker and a pid-less one are removed unresolved, a live one kept", async (sb) => {
  sb.write("sessions/a.hold", { blob: "x", at: Date.now(), pid: await sb.deadPid(), requestId: "R" });
  sb.write("sessions/b.hold", { blob: "x", at: Date.now(), pid: sb.livePid(), requestId: "L" });
  sb.write("sessions/c.hold", { blob: "x", at: Date.now(), pid: await sb.deadPid() });
  sb.write("sessions/d.hold", { blob: "x", at: Date.now() });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  await sb.waitFor(() => sb.trace("hold-prune").length > 0, { what: "the prune's trace line" });
  await Bun.sleep(500); // more sweeps: nothing else is resolved
  await sb.helper.stop();

  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((r) => r.json)).toEqual([{ requestId: "R" }]);
  expect(["a", "b", "c", "d"].filter((id) => sb.file(`sessions/${id}.hold`).exists)).toEqual(["b"]);
  expect(sb.trace("hold-prune")).toEqual([expect.objectContaining({ removed: 3 })]);
});

spec("BS-WDB-64", "with the Codex daemon up the helper never starts one, refreshes subscriptions each cycle on one proxy, and rebuilds the bridge on a re-pair", { timeoutMs: 40_000 }, async (sb) => {
  const app = await sb.codexAppServer();
  await sb.helper.start({ env: bridgeOn });
  const spawns = () => app.log().filter((e) => e.kind === "spawn");
  const lists = (pid: number) => app.log().filter((e) => e.kind === "recv" && e.pid === pid && e.msg?.method === "thread/loaded/list");
  await sb.waitFor(() => spawns()[0] && lists(spawns()[0]!.pid).length >= 4, { what: "three refreshes after the handshake" });
  const first = spawns()[0]!.pid;
  expect(spawns()).toHaveLength(1);
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") !== "app-server proxy")).toEqual([]); // no daemon start, ever
  expect([...sb.trace("codex-daemon-start"), ...sb.trace("codex-bridge-down")]).toEqual([]);

  const B = { ...sb.pairing, pairingId: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", pcSecret: "pairing-b-secret-000000000000000" };
  await sb.relay.addPairing(B.pairingId, B.pcSecret);
  sb.write("config.json", B);
  await sb.waitFor(() => !alive(first), { what: "the old pairing's proxy to be stopped" });
  await sb.waitFor(() => spawns()[1] && lists(spawns()[1]!.pid).length >= 1, { what: "the new bridge's handshake" });
  expect(spawns()).toHaveLength(2);
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") !== "app-server proxy")).toEqual([]);
  await sb.helper.stop();
});

spec("BS-WDB-65", "a proxy whose stdout ends is one outage line and one daemon start; losing the socket inside that cooldown adds no start", { timeoutMs: 40_000 }, async (sb) => {
  const SCALE = 0.01; // the 300 s cooldown becomes 3 s
  const app = await sb.codexAppServer();
  await sb.helper.start({ env: { ...bridgeOn, NOMO_TIME_SCALE: String(SCALE) } });
  const spawns = () => app.log().filter((e) => e.kind === "spawn");
  const handshook = (k: number) => {
    const pid = spawns()[k]?.pid;
    return pid !== undefined && app.log().some((e) => e.kind === "recv" && e.pid === pid && e.msg?.method === "thread/loaded/list");
  };
  await sb.waitFor(() => handshook(0), { what: "the bridge's handshake" });

  app.send({ $endStdout: true });
  await sb.waitFor(() => handshook(1), { what: "the reconnect" });
  await sb.waitFor(() => sb.trace("codex-bridge-down").length === 1, { what: "the outage line" });
  await Bun.sleep(300);
  const starts = () => sb.trace("codex-daemon-start").filter((l) => l.outcome === "attempt");
  expect(sb.trace("codex-bridge-down")).toEqual([expect.objectContaining({ cause: "proxy-stdout-ended" })]);
  expect(starts()).toHaveLength(1);

  // The daemon now goes away for real, still inside the first start's cooldown.
  await app.stop();
  await sb.waitFor(() => sb.trace("codex-bridge-down").length === 2, { what: "the socket outage line" });
  const [first] = starts();
  const socketDown = sb.trace("codex-bridge-down")[1]!;
  expect(socketDown).toMatchObject({ cause: "socket-unavailable" });
  expect(socketDown.ts - first!.ts).toBeLessThan(300_000 * SCALE);
  expect(starts()).toHaveLength(1);
  await sb.waitFor(() => starts().length === 2, { what: "the next start after the cooldown", timeoutMs: 10_000 });
  expect(starts()[1]!.ts - first!.ts).toBeGreaterThanOrEqual(300_000 * SCALE);
  await sb.helper.stop();
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start")).toHaveLength(2);
});

spec("BS-WDB-66", "a terminal done record still marked updatePending is never re-sent and is left byte-identical", async (sb) => {
  const path = sb.record("s1", { lastEvent: "done", op: "done", prio: 0, sentDone: true, ts: Date.now() - 2_000, blob: await sealed(sb, "done"), updatePending: true });
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });

  expect(postsFor(sb, "s1")).toEqual([]);
  expect(sb.trace("pending-update")).toEqual([]);
  expect(sb.file(path).text).toBe(before);
});

spec("BS-WDB-67", "an undelivered Codex question is re-sent with its userInput attentionKind", async (sb) => {
  const blob = await sealed(sb, "needsAttention", { agent: "codex" });
  const path = sb.record("q1", {
    agent: "codex", lastEvent: "needsAttention", op: "update", prio: 1, attentionKind: "userInput", ts: Date.now() - 2_000, blob, updatePending: true,
  });
  await sb.helper.sweepOnce({ env: quiet });

  const [resend, ...more] = postsFor(sb, "q1");
  expect(more).toEqual([]);
  expectJson(resend!.json, { v: 2, sessionId: "q1", op: "update", prio: 1, ts: expect.any(Number), blob, attentionKind: "userInput" });
  expect(sb.file(path).json()).not.toHaveProperty("updatePending");
});

spec("BS-WDB-68", "a delivered re-send resets the pairing's back-off: the next failure waits one base interval again", async (sb) => {
  const POLL = 200;
  const blob = await sealed(sb);
  sb.record("s2", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 2_000, blob, updatePending: true });
  let s2Fails = 2;
  sb.relay.on("POST /v1/cc/event", (req) => {
    if (req.json.sessionId === "s2") return s2Fails-- > 0 ? { status: 503 } : undefined;
    return req.json.sessionId === "s3" ? { status: 503 } : undefined;
  });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: "0.1" } });
  await sb.waitFor(() => sb.trace("pending-update").some((l) => l.sessionId === "s2" && l.delivered), { what: "s2 delivered" });
  sb.record("s3", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 2_000, blob, updatePending: true });
  await sb.waitFor(() => sb.trace("pending-update").some((l) => l.sessionId === "s3"), { what: "s3's first try" });
  await sb.helper.stop();

  const lines = sb.trace("pending-update");
  expect(lines.filter((l) => l.sessionId === "s2").map((l) => [l.outcome, l.backoffMs])).toEqual([["failed", POLL], ["failed", 2 * POLL], ["delivered", 0]]);
  expect(lines.find((l) => l.sessionId === "s3")).toMatchObject({ outcome: "failed", backoffMs: POLL });
});

spec("BS-WDB-69", "a running row sealed for an old pairing is resealed as a working update, op and prio kept", async (sb) => {
  const oldBlob = await sb.phone.seal({ status: "working", title: "T" }, crypto.randomBytes(32));
  const ts = Date.now() - 10 * MIN;
  const path = sb.record("s1", { lastEvent: "working", op: "update", prio: 0, title: "T", ts, pairingId: "OLD", blob: oldBlob });
  await sb.helper.sweepOnce({ env: quiet });

  const [reseal, ...more] = postsFor(sb, "s1");
  expect(more).toEqual([]);
  expect(reseal!.json).toMatchObject({ v: 2, op: "update", prio: 0 });
  expect(await sb.phone.open(reseal!.json.blob)).toMatchObject({ status: "working", title: "T", at: Math.floor(ts / 1000) });
  expect(sb.file(path).json()).toMatchObject({ lastEvent: "working", op: "update", prio: 0, pairingId: TEST_PAIRING.pairingId, blob: reseal!.json.blob });
  expect(sb.trace("reseal")).toEqual([expect.objectContaining({ sessionId: "s1", outcome: "delivered", op: "update", lastEvent: "working" })]);
});
