// WDB: the helper's second half — idle reap, heartbeats, idle exit.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;

spec("BS-WDB-01", "a working session silent for 31 minutes is closed with one done", async (sb) => {
  const ts = Date.now() - 31 * MIN;
  sb.record("s1", { lastEvent: "working", op: "update", ts, title: "T" });
  await sb.helper.sweepOnce({ env: quiet });

  const events = sb.relay.events();
  expect(events.map((e) => `${e.op}/${e.prio}`)).toEqual(["done/0"]);
  const blob = await sb.phone.open(events[0].blob);
  expect(blob).toMatchObject({ status: "done", title: "T", at: Math.floor(ts / 1000) });
  const rec = sb.file("sessions/s1.json");
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({ lastEvent: "done", sentDone: true, op: "done" });
  expect(Object.keys(rec.json())).not.toContain("doneAttempts");
  expect(Object.keys(rec.json())).not.toContain("awaitingPrompt");
});

spec("BS-WDB-23", "a heartbeat re-posts the stored blob verbatim with the watchdog headers (BS-WDB-19 setup)", async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T", machine: "Test Mac", label: "proj", sid: "s1", pluginVersion: PLUGIN_VERSION });
  const path = sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 6 * MIN, blob });
  const before = sb.file(path).text;
  await sb.helper.sweepOnce({ env: quiet });

  const [beat, ...more] = sb.relay.find("POST /v1/cc/event");
  expect(more).toEqual([]);
  expectJson(beat!.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob });
  expect(beat!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on", "x-cc-role": "watchdog",
  });
  expect(sb.file(path).text).toBe(before);
});

spec("BS-WDB-28", "with nothing to do the helper takes its idle exit and releases the pidfile", async (sb) => {
  const helper = await sb.helper.start({ env: { ...quiet, NOMO_IDLE_GRACE_MS: "300", NOMO_POLL_MS: "100" } });
  const r = await helper.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout + r.stderr).toBe("");
  expect(sb.file("watchdog.pid").exists).toBe(false);
});
