// WDB: Undelivered-update net and the shared back-off — an update the relay never confirmed
// (`updatePending`) is re-sent verbatim, stamped now; failures back the WHOLE pairing off, doubling per
// failure from one poll interval (5 s … 60 s in production; NOMO_POLL_MS scales the base, NOMO_TIME_SCALE the cap).
import { expect } from "bun:test";
import { expectJson, PLUGIN_VERSION, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDB-11", "an update debt is re-sent once, stamped now; failed re-sends space out on one pairing-wide doubling clock", async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T", machine: "Test Mac", label: "proj", sid: "s1", pluginVersion: PLUGIN_VERSION });
  const ts = Date.now() - 2_000;
  const path = sb.record("s1", { lastEvent: "working", op: "update", prio: 0, ts, blob, updatePending: true });
  const { updatePending: _, ...settled } = sb.file(path).json();
  await sb.helper.sweepOnce({ env: quiet });

  const posts = sb.relay.find("POST /v1/cc/event").filter((r) => r.json.sessionId === "s1");
  expect(posts).toHaveLength(1);
  expectJson(posts[0]!.json, { v: 2, sessionId: "s1", op: "update", prio: 0, ts: expect.any(Number), blob });
  expect(posts[0]!.json.ts).toBeGreaterThan(ts);
  expectJson(sb.file(path).json(), settled); // only the marker is gone

  // Two indebted sessions, a relay that keeps failing: one attempt per back-off window for BOTH together.
  const POLL = 200;
  const SCALE = (12 * POLL) / 60_000; // the 60 s cap becomes 12 polls, as in production (5 s … 60 s)
  for (const id of ["s2", "s3"]) sb.record(id, { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 2_000, blob, updatePending: true });
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: String(SCALE) } });
  await sb.waitFor(() => sb.trace("pending-update").length >= 8, { what: "seven failed re-sends", timeoutMs: 20_000 });
  await sb.helper.stop();

  const tries = sb.trace("pending-update").filter((t) => t.sessionId !== "s1");
  expect(tries.slice(0, 7).map((t) => t.backoffMs)).toEqual([1, 2, 4, 8, 12, 12, 12].map((k) => k * POLL)); // 5, 10, 20, 40, 60, 60, 60 s
  for (const t of tries) expect(t).toMatchObject({ outcome: "failed", delivered: false, status: 503 });
  // On the helper's own clock, with no slack: each failed try says when the next may go (`retryAt`: its sweep's
  // time plus `backoffMs`), armed in the sweep that sent it (after the try before it was written, and no later
  // than its own POST began, `ts - ms`), and the next POST never begins earlier. The gap between trace lines
  // undercounted the wait by the earlier POST's own duration (NOM-366, as NOM-363 for the done debt).
  const began = (t: Record<string, any>) => t.ts - t.ms;
  for (let i = 1; i < tries.length; i++) {
    const [prev, next] = [tries[i - 1]!, tries[i]!];
    const armedFrom = prev.retryAt - prev.backoffMs;
    expect({ i, armedFrom: armedFrom <= began(prev) && (i < 2 || armedFrom >= tries[i - 2]!.ts) }).toEqual({ i, armedFrom: true });
    expect({ i, paced: began(next) >= prev.retryAt }).toEqual({ i, paced: true });
  }
  for (const id of ["s2", "s3"]) expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ updatePending: true });
});

spec("BS-WDB-12", "an update debt with no blob can never be sent: the marker is dropped without a request", async (sb) => {
  const path = sb.record("s1", { lastEvent: "working", op: "update", ts: Date.now() - 2_000, updatePending: true });
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.relay.events().filter((e) => e.sessionId === "s1")).toEqual([]);
  expect(Object.keys(sb.file(path).json())).not.toContain("updatePending");
});
