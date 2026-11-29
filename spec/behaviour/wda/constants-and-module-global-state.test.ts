// WDA: Constants and module-global state — the sweep cadence.
import { expect } from "bun:test";
import { spec } from "../../harness";

const POLL_MS = 300; // NOMO_POLL_MS stands in for the 5 s production cadence

spec("BS-WDA-02", "a failed end keeps the record, and the next sweep one poll interval later retries it", async (sb) => {
  sb.record("s1", { pid: await sb.deadPid() });
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "boom" } });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: String(POLL_MS) } });
  const ends = () => sb.relay.find("POST /v1/cc/event").filter((p) => p.json.sessionId === "s1");
  const [first, second] = await sb.waitFor(() => ends().length >= 2 && ends(), { what: "two end POSTs for s1" });
  await sb.helper.stop();

  expect(first!.json).toMatchObject({ sessionId: "s1", op: "end" });
  expect(second!.json).toEqual({ ...first!.json, ts: expect.any(Number) });
  expect(second!.at - first!.at).toBeGreaterThanOrEqual(POLL_MS);
  expect(sb.file("sessions/s1.json").exists).toBe(true);
});
