// AD: Presence ping — who is coding, is anyone waiting; the tier it learns; its pacing and last clear.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { expectRecentMs, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

// The helper with only presence running (and its sweep, which presence does not depend on).
const presenceOnly = { NOMO_NO_SERVICES: "lan,bridge,activity" };
const ROUTE = "POST /v1/cc/presence";

spec("BS-AD-48", "presence lists each coding agent once, says whether one waits, and applies the tier the reply names", async (sb) => {
  sb.record("a", { lastEvent: "working", op: "update" });
  sb.record("b", { agent: "codex", lastEvent: "needsAttention", op: "update", prio: 1, pluginVersion: "2.5.4" });
  sb.record("c", { agent: "cursor", lastEvent: "done", op: "done", sentDone: true });
  sb.record("d", { lastEvent: "working", op: "update" });
  const sweep = () => sb.helper.sweepOnce({ env: presenceOnly });
  const versions: Record<string, string> = { claude: PLUGIN_VERSION, codex: "2.5.4", cursor: PLUGIN_VERSION };

  await sweep();
  const [first, ...more] = sb.relay.find(ROUTE);
  expect(more).toEqual([]);
  expect(first!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": PLUGIN_VERSION,
  });
  const body = first!.json;
  expect(Object.keys(body)).toEqual(["coding", "waiting", "agent", "pluginVersion"]);
  // A done session is not coding; claude counts once for two sessions. (Order follows the directory read.)
  expect([...body.coding].sort()).toEqual(["claude", "codex"]);
  expect(body.waiting).toBe(true);
  expect(body.pluginVersion).toBe(versions[body.agent]);
  expect(sb.file("free-mode").exists).toBe(false);

  sb.relay.on(ROUTE, { json: { ok: true, tier: "free" } });
  const t0 = Date.now();
  await sweep();
  expectRecentMs(Number(sb.file("free-mode").text), t0);

  sb.relay.on(ROUTE, { json: { ok: true, tier: "pro" } });
  await sweep();
  expect(sb.file("free-mode").exists).toBe(false);

  sb.relay.on(ROUTE, { status: 403, json: { error: "entitlement suspended" } });
  await sweep();
  expect(sb.file("free-mode").text).toMatch(/^\d{13}$/);
});

// NOMO_TIME_SCALE=0.01: check every 50 ms, refresh every 600 ms, at least 270 ms between two POSTs.
const SCALE = 0.01;
const EVERY = 60_000 * SCALE;
const MIN_GAP = 27_000 * SCALE;
// Gaps are measured from the previous POST's answer (`answeredAt`) to the next one's arrival (`at`): the
// helper times the next POST from the end of the last attempt, so this needs no slack for latency.
const scaled = { ...presenceOnly, NOMO_TIME_SCALE: String(SCALE) };

spec("BS-AD-49", "an older worker's 400 to the version keys gets an immediate resend without them, and they stay off afterwards", async (sb) => {
  sb.record("a", { lastEvent: "working", op: "update" });
  // The 400 comes back slowly (3 checks): timed from the probe's start, the refresh would come early.
  sb.relay.on(ROUTE, (req) => (req.json?.agent !== undefined ? { status: 400, json: { error: "bad presence" }, delayMs: 150 } : undefined));
  await sb.helper.start({ env: scaled });
  await sb.relay.waitFor(ROUTE, { count: 3, timeoutMs: 10_000, answered: true });
  await sb.helper.stop();

  const [probe, resend, refresh] = await Promise.all(sb.relay.find(ROUTE).map((q) => sb.relay.answered(q)));
  expect(probe!.json).toEqual({ coding: ["claude"], waiting: false, agent: "claude", pluginVersion: PLUGIN_VERSION });
  expect(probe!.status).toBe(400);
  expect(resend!.json).toEqual({ coding: ["claude"], waiting: false });
  expect(resend!.at - probe!.answeredAt!).toBeLessThan(MIN_GAP); // at once, not after the gap
  expect(refresh!.json).toEqual({ coding: ["claude"], waiting: false });
  // One attempt is the probe and its resend: the refresh is timed from the resend's answer, the POST stored.
  expect(refresh!.at - resend!.answeredAt!).toBeGreaterThanOrEqual(EVERY);
});

spec("BS-AD-50", "two pairing-gone presence answers tear the pairing down; a bare route 404 is not a strike", async (sb) => {
  const env = { ...scaled, NOMO_POLL_MS: "100" };
  sb.relay.on(ROUTE, { status: 404, json: { error: "not found" } });
  const helper = await sb.helper.start({ env });
  const r = await helper.done;

  expect(r.exitCode).toBe(0);
  expect(sb.relay.find(ROUTE)).toHaveLength(2);
  expect(sb.file("config.json").exists).toBe(false);
  expect(sb.file("free-mode").exists).toBe(false);

  // An older server without the route: 404 with no body says nothing about the pairing.
  sb.write("config.json", sb.pairing);
  sb.relay.on(ROUTE, { status: 404, text: "" });
  await sb.helper.start({ env });
  // Counted as strikes, the second would already have torn the pairing down and stopped the helper.
  await sb.relay.waitFor(ROUTE, { count: 5, timeoutMs: 10_000 });
  await sb.helper.stop();

  expect(sb.file("config.json").exists).toBe(true);
  expect(sb.file("gone-strikes").exists).toBe(false);
  expect(sb.file("free-mode").exists).toBe(false);
});

spec("BS-AD-51", "a state change is posted at the 27 s minimum gap, an unchanged accepted state every 60 s, nothing when unpaired", { timeoutMs: 40_000 }, async (sb) => {
  // A coarser scale than the other cases, so the upper bounds hold on a busy machine:
  // check 250 ms, min gap 1350 ms, refresh 3000 ms.
  const k = 0.05;
  const [check, minGap, every] = [5_000 * k, 27_000 * k, 60_000 * k];
  await sb.helper.start({ env: { ...presenceOnly, NOMO_TIME_SCALE: String(k) } });
  const first = await sb.relay.waitFor(ROUTE, { count: 1, answered: true });
  sb.record("a", { lastEvent: "working", op: "update" }); // the state changes right after the first POST
  const change = await sb.relay.waitFor(ROUTE, { count: 2, answered: true });
  const refresh = await sb.relay.waitFor(ROUTE, { count: 3, timeoutMs: 15_000 });
  await sb.helper.stop();

  expect(first.json.coding).toEqual([]);
  expect(change.json.coding).toEqual(["claude"]);
  expect(change.at - first.answeredAt!).toBeGreaterThanOrEqual(minGap);
  expect(change.at - first.answeredAt!).toBeLessThan(every); // the change went out on its own, not with the refresh
  expect(refresh.json.coding).toEqual(["claude"]);
  expect(refresh.at - change.answeredAt!).toBeGreaterThanOrEqual(every);
  expect(refresh.at - change.answeredAt!).toBeLessThan(every + check + 1000);

  // Unpaired: the helper sends nothing.
  rmSync(sb.path("config.json"));
  await sb.helper.sweepOnce({ env: presenceOnly });
  expect(sb.relay.find(ROUTE)).toHaveLength(3);
});

spec("BS-AD-52", "an idle exit clears a non-empty presence with one empty POST, unless a successor helper holds the pidfile", async (sb) => {
  // Production gaps (27 s / 60 s): within this case only the start-up POST and the final clear can go out.
  const env = { ...presenceOnly, NOMO_IDLE_GRACE_MS: "300", NOMO_POLL_MS: "100" };
  const run = async (handOver: () => void) => {
    const before = sb.relay.find(ROUTE).length;
    sb.record("a", { lastEvent: "working", op: "update" });
    const helper = await sb.helper.start({ env });
    expect((await sb.relay.waitFor(ROUTE, { count: before + 1 })).json.coding).toEqual(["claude"]);
    rmSync(sb.path("sessions/a.json")); // nothing left → the idle grace starts
    handOver();
    expect((await helper.done).exitCode).toBe(0);
    return sb.relay.find(ROUTE).slice(before + 1);
  };

  const cleared = await run(() => {});
  expect(cleared.map((r) => r.text)).toEqual(['{"coding":[],"waiting":false}']);

  const successor = sb.liveProcess(`bun ${sb.root}/plugin/dist/cc-watchdog.mjs`);
  const pidfile = `${successor.pid} ${PLUGIN_VERSION}\n`;
  const handedOver = await run(() => sb.write("watchdog.pid", pidfile));
  expect(handedOver).toEqual([]);
  expect(sb.file("watchdog.pid").text).toBe(pidfile);
});
