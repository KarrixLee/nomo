// WDA: the helper's sweep — reaping dead sessions, malformed records, phone commands.
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec, TEST_PAIRING } from "../../harness";

// One sweep, no side services: only the sweep's own requests reach the relay.
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDA-01", "a dead session is ended with a blob-less end and its record deleted", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid(), sessionStartedAt: 1700000000000 });
  const t0 = Date.now();
  const r = await sb.helper.sweepOnce({ env: quiet });

  expect(r.exitCode).toBe(0);
  const [post, ...more] = sb.relay.find("POST /v1/cc/event");
  expect(more).toEqual([]);
  expect(post!.headers).toMatchObject({
    "content-type": "application/json", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret,
    "x-cc-version": PLUGIN_VERSION, "x-cc-approvals": "on", "x-cc-role": "watchdog",
  });
  expectJson(post!.json, { v: 2, sessionId: "s1", op: "end", prio: 0, ts: expect.any(Number), startedAt: 1700000000000 });
  expect(post!.json.ts).toBeGreaterThanOrEqual(t0);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
});

// The checklist row says x.hold is "untouched by this path": the record path leaves it, but the same sweep's
// hold prune removes a junk marker (BS-WDB-24), so this case pins only the record path.
spec("BS-WDA-04", "malformed records are deleted without a request", async (sb) => {
  sb.write("sessions/bad.json", "{not json");
  sb.write("sessions/nots.json", { pid: sb.livePid() });
  sb.write("sessions/x.hold", "junk");
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]);
  expect(sb.file("sessions/bad.json").exists).toBe(false);
  expect(sb.file("sessions/nots.json").exists).toBe(false);
});

spec("BS-WDA-12", "an interrupt command piggybacked on a sweep POST raises the session's flag", async (sb) => {
  sb.record("s1", { lastEvent: "working", op: "update" });
  sb.record("trigger", { pid: await sb.deadPid() }); // its end POST is what carries the command back
  sb.relay.queueCommand(await sb.phone.command({ kind: "interrupt-session", sessionId: "s1", nonce: "n1" }), "c1");
  await sb.helper.sweepOnce({ env: quiet });

  const flag = sb.file("sessions/s1.interrupt");
  expect(flag.mode).toBe("0600");
  expectJson(flag.json(), { at: expect.any(Number) });
  expect(sb.trace("focus-terminal")).toContainEqual(expect.objectContaining({ id: "c1", kind: "interrupt-session", result: "interrupt-flagged" }));
});
