// WDB: Re-pair reseal (NOM-174) — a record whose blob was sealed for a previous pairing is rebuilt from its
// own fields, sealed under the CURRENT key and sent to the current pairing; the old blob is never sent.
import { expect } from "bun:test";
import { crypto, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-WDB-13", "a row sealed for an old pairing is resealed under the current key; a failed reseal waits out the back-off", async (sb) => {
  const ts = Date.now() - 10 * 60_000;
  const oldBlob = await sb.phone.seal({ status: "done", title: "T" }, crypto.randomBytes(32));
  const path = sb.record("s1", { lastEvent: "done", op: "done", sentDone: true, title: "T", ts, pairingId: "OLD", blob: oldBlob });
  const before = sb.file(path).text;

  // The relay is down: the record is left as it is and the next try waits one back-off window.
  const POLL = 300;
  sb.relay.on("POST /v1/cc/event", { status: 503 });
  const started = Date.now(); // read before the helper runs: its first sweep's time is no earlier
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: String(POLL) } });
  await sb.waitFor(() => sb.trace("reseal").length >= 2, { what: "two reseal attempts" });
  await sb.helper.stop();
  const [first, second] = sb.trace("reseal");
  expect(first).toMatchObject({ sessionId: "s1", outcome: "failed", delivered: false, status: 503, backoffMs: POLL });
  // On the helper's own clock, with no slack: the failed try says when the next may go (`retryAt`, armed from
  // its sweep's time, so no later than its POST began, `ts - ms`), and the next POST never begins earlier. A
  // missing retryAt reads NaN and fails both. The gap between the two lines undercounted the wait by the first
  // POST's own duration (NOM-366).
  const began = (t: Record<string, any>) => t.ts - t.ms;
  const armedFrom = first!.retryAt - first!.backoffMs;
  expect(armedFrom).toBeGreaterThanOrEqual(started);
  expect(armedFrom).toBeLessThanOrEqual(began(first!));
  expect(began(second!)).toBeGreaterThanOrEqual(first!.retryAt);
  expect(sb.file(path).text).toBe(before);

  // The relay is back: one done frame, sealed under the current key, and the record restamped.
  sb.relay.on("POST /v1/cc/event", () => undefined);
  const seen = sb.relay.requests.length;
  await sb.helper.sweepOnce({ env: quiet });
  const posts = sb.relay.find("POST /v1/cc/event").filter((r) => r.n > seen && r.json.sessionId === "s1");
  expect(posts).toHaveLength(1);
  const post = posts[0]!.json;
  expect(post).toMatchObject({ v: 2, op: "done", prio: 0 });
  expect(post.blob).not.toBe(oldBlob);
  expect(await sb.phone.open(post.blob)).toMatchObject({ status: "done", title: "T", at: Math.floor(ts / 1000) });
  const rec = sb.file(path).json();
  expect(rec).toMatchObject({ pairingId: TEST_PAIRING.pairingId, blob: post.blob });
});
