// NEW (NOM-264): a done debt the relay keeps refusing must not hold every other session's sends back. The
// slow done tries (past the five fast ones, D79) wait on the pairing-wide resend back-off, and each one used
// to feed it: a debt whose frame the relay refuses (400 "bad event") closed the window again on every try,
// so the stale heartbeats of the sessions listed after it never went out. Only a failure that says the relay
// cannot be reached (no answer, a 5xx, 408, 429) feeds the shared clock now; a refused frame paces only its
// own debt, on the same doubling.
import { expect } from "bun:test";
import { PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const MIN = 60_000;
const POLL = 50;
const postsFor = (sb: Sandbox, id: string) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === id);

/** A done debt's slow tries keep their back-off, on the helper's own clock and with no slack: each failed try
 *  says when the next may go (`retryAt`: its sweep's time plus `backoffMs`), armed in the sweep that sent it
 *  (after the try before it was written, and no later than its own POST began, `ts - ms`), and the next POST
 *  never begins earlier. The gap between trace lines undercounted the wait by what ran before the earlier
 *  POST in its sweep, and by that POST's own duration (160 ms read after a 200 ms back-off, NOM-363). */
function expectPacedByRetryAt(tries: Record<string, any>[]): void {
  const began = (t: Record<string, any>) => t.ts - t.ms;
  for (let i = 1; i < tries.length; i++) {
    const [prev, next] = [tries[i - 1]!, tries[i]!];
    const armedFrom = prev.retryAt - prev.backoffMs;
    expect({ i, armedFrom: armedFrom <= began(prev) && (i < 2 || armedFrom >= tries[i - 2]!.ts) }).toEqual({ i, armedFrom: true });
    expect({ i, paced: began(next) >= prev.retryAt }).toEqual({ i, paced: true });
  }
}

spec("BS-NEW-2643", "a done debt whose frame the relay refuses (400) never starves the other sessions' stale heartbeats, and retries on its own doubling back-off", { timeoutMs: 30_000 }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", (req) => (req.json?.sessionId === "a1" ? { status: 400, json: { error: "bad event" } } : undefined));
  // Past its five fast tries already (doneAttempts on disk), so every try is a slow one.
  sb.record("a1", { lastEvent: "done", op: "done", sentDone: true, donePending: true, doneAttempts: 5, ts: Date.now() - 10_000, title: "T" });
  const quietIds = ["b1", "b2", "b3", "b4", "b5", "b6"];
  for (const id of quietIds) {
    const blob = await sb.phone.seal({ status: "working", title: "T", machine: "Test Mac", label: "proj", sid: id, pluginVersion: PLUGIN_VERSION });
    sb.record(id, { lastEvent: "working", op: "update", prio: 0, ts: Date.now() - 6 * MIN, blob });
  }
  // The 60 s back-off cap becomes 12 polls (600 ms).
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL), NOMO_TIME_SCALE: String((12 * POLL) / 60_000) } });
  await sb.waitFor(() => sb.trace("pending-done").filter((t) => t.sessionId === "a1").length >= 5 || null, { what: "five slow tries for a1", timeoutMs: 15_000 });
  await sb.helper.stop();

  // Every quiet session got its one stale beat (then the 5-minute throttle holds it).
  expect(quietIds.map((id) => [id, postsFor(sb, id).length])).toEqual(quietIds.map((id) => [id, 1]));
  // The refused debt kept retrying, never faster than its own doubling.
  const tries = sb.trace("pending-done").filter((t) => t.sessionId === "a1").slice(0, 5);
  expect(tries.map((t) => [t.outcome, t.status, t.attempts])).toEqual([5, 6, 7, 8, 9].map((n) => ["failed", 400, n]));
  expect(tries.map((t) => t.backoffMs)).toEqual([1, 2, 4, 8, 12].map((k) => k * POLL));
  expectPacedByRetryAt(tries);
});
