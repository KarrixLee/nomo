// WDB ledger GAP fills (NOM-226): the long-running helper — the per-cycle pidfile gate, the Codex bridge's
// socket lifecycle, a wedged proxy child, and a presence gone answer that races a re-pair.
import { expect } from "bun:test";
import { crypto, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const bridgeOn = { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" };
const running = (sb: Sandbox, pid: number) => !sb.runs.some((r) => r.pid === pid);
/** Is this pid (a proxy child the fake codex logged) still a live process? */
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const lanAnswers = (sb: Sandbox, port: number) => sb.phone.lan("ping", {}, { port }).then(() => true, () => false);

spec("BS-WDB-44", "a helper whose pidfile still names its pid but another version exits at its next cycle; a different build stamp alone does not", async (sb) => {
  const h = await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => sb.file("lan.json").exists && sb.file("lan.json").json<{ port?: number }>().port, { what: "lan.json" });
  const port = sb.file("lan.json").json<{ port: number }>().port;
  await sb.waitFor(() => lanAnswers(sb, port), { what: "the LAN listener" });

  sb.write("watchdog.pid", `${h.pid} ${PLUGIN_VERSION} another-build`);
  await Bun.sleep(500); // several cycles
  expect(running(sb, h.pid)).toBe(true);
  expect(await lanAnswers(sb, port)).toBe(true);

  sb.write("watchdog.pid", `${h.pid} 0.0.1`); // a newer build superseded this daemon's version
  const t0 = Date.now();
  const r = await h.done;
  expect(r.exitCode).toBe(0);
  expect(r.stdout + r.stderr).toBe("");
  expect(Date.now() - t0).toBeLessThan(100 + 2000); // POLL_MS plus one cycle
  expect(await lanAnswers(sb, port)).toBe(false);
});

spec("BS-WDB-51", "the Codex bridge follows the control socket while the helper runs: attach, stop, re-attach, and tear down when unpaired", { timeoutMs: 40_000 }, async (sb) => {
  const h = await sb.helper.start({ env: bridgeOn });
  // No daemon: the helper tries `codex app-server daemon start` once and names the outage once.
  await sb.waitFor(() => sb.fakeCalls("codex").some((a) => a.join(" ") === "app-server daemon start"), { what: "the daemon start attempt" });
  await sb.waitFor(() => sb.trace("codex-bridge-down").length === 1, { what: "the first outage line" });

  // The daemon that start brought up appears: the next cycle attaches the bridge, same helper.
  let app = await sb.codexAppServer();
  const spawns = () => app.log().filter((e) => e.kind === "spawn");
  const handshook = (pid: number) => app.log().some((e) => e.kind === "recv" && e.pid === pid && e.msg?.method === "thread/loaded/list");
  await sb.waitFor(() => spawns().length === 1 && handshook(spawns()[0]!.pid), { what: "the bridge's handshake" });
  expect(spawns()[0]!.argv).toEqual(["proxy"]);
  // …and Codex blobs sealed now no longer say cxbridge:down.
  sb.record("cx1", { agent: "codex", title: "T", lastEvent: "done", op: "done", sentDone: true, donePending: true, ts: Date.now() - 10_000 });
  const done = await sb.waitFor(() => sb.relay.events().find((e) => e.sessionId === "cx1"), { what: "cx1's done" });
  expect((await sb.phone.open(done.blob)).dbg).not.toContain("cxbridge:down");

  // The daemon goes away: the proxy child is stopped and this outage gets its own line.
  await app.stop();
  const first = spawns()[0]!.pid;
  await sb.waitFor(() => !alive(first), { what: "the first proxy to be stopped" });
  await sb.waitFor(() => sb.trace("codex-bridge-down").length === 2, { what: "the second outage line" });
  expect(sb.trace("codex-bridge-down").map((l) => l.cause)).toEqual(["socket-unavailable", "socket-unavailable"]);

  // It comes back: a fresh proxy, still the same helper.
  app = await sb.codexAppServer();
  await sb.waitFor(() => spawns().length === 2 && handshook(spawns()[1]!.pid), { what: "the second bridge's handshake" });

  // Unpaired (a pairing in progress keeps the helper looping): the bridge is torn down.
  const pending = { pairingId: "fedcba9876543210fedcba9876543210", pcSecret: "pending-secret-0000000000000000" };
  await sb.relay.addPairing(pending.pairingId, pending.pcSecret, "pending");
  sb.write("config.json", { url: sb.relay.url, ...pending, qrSecretB64: crypto.b64url(crypto.randomBytes(16)), createdAt: Date.now() });
  const second = spawns()[1]!.pid;
  await sb.waitFor(() => !alive(second), { what: "the second proxy to be stopped" });
  expect(running(sb, h.pid)).toBe(true);
  expect(spawns()).toHaveLength(2);
  await sb.helper.stop();
});

spec("BS-WDB-52", "a wedged codex app-server proxy child never freezes the sweep loop", async (sb) => {
  await sb.codexAppServer(); // a daemon whose control socket accepts
  sb.fakeBin("codex", '[ "$1 $2" = "app-server proxy" ] && exec /bin/sleep 30\nexit 1'); // spawned, never writes, never exits
  await sb.helper.start({ env: bridgeOn });
  await sb.waitFor(() => sb.fakeCalls("codex").some((a) => a[0] === "app-server" && a[1] === "proxy"), { what: "the proxy child" });

  for (const id of ["d1", "d2"]) {
    sb.record(id, { pid: await sb.deadPid() });
    const t0 = Date.now();
    await sb.waitFor(() => !sb.file(`sessions/${id}.json`).exists, { what: `${id} ended`, timeoutMs: 5000 });
    expect(Date.now() - t0).toBeLessThan(2000);
    expect(sb.relay.events().filter((e) => e.sessionId === id).map((e) => e.op)).toEqual(["end"]);
  }
  await sb.helper.stop();
});

spec("BS-WDB-59", "a presence gone answer that lands after a re-pair counts against the old pairing only and never tears the new one down", async (sb) => {
  const B = { ...sb.pairing, pairingId: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", pcSecret: "pairing-b-secret-000000000000000" };
  await sb.relay.addPairing(B.pairingId, B.pcSecret);
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 })); // A is one strike from teardown
  const gone = { status: 404, json: { error: "not found" } };
  // A's ping 404s, and while it is on the wire the user re-pairs to B; B's first ping 404s too, then B answers.
  let swapped = false;
  let bGone = 1;
  sb.relay.on("POST /v1/cc/presence", (req) => {
    if (req.headers["x-cc-pairing"] === TEST_PAIRING.pairingId) {
      if (!swapped) { swapped = true; sb.write("config.json", B); }
      return gone;
    }
    return bGone-- > 0 ? gone : undefined;
  });
  const h = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity", NOMO_POLL_MS: "100", NOMO_TIME_SCALE: "0.01" } });
  const fromB = () => sb.relay.find("POST /v1/cc/presence").filter((r) => r.headers["x-cc-pairing"] === B.pairingId);
  await sb.waitFor(() => fromB().filter((r) => r.status === 200).length >= 1, { what: "B's presence answered" });
  await sb.waitFor(() => !sb.file("gone-strikes").exists, { what: "B's answer to reset the streak" });

  expect(sb.relay.find("POST /v1/cc/presence").filter((r) => r.headers["x-cc-pairing"] === TEST_PAIRING.pairingId).map((r) => r.status)).toEqual([404]);
  expect(fromB()[0]!.status).toBe(404);
  expect(running(sb, h.pid)).toBe(true); // A's strike 2 found B on disk; B's own 404 was B's strike 1
  expect(sb.file("config.json").json<Record<string, unknown>>()).toEqual(B);
  await sb.helper.stop();
});
