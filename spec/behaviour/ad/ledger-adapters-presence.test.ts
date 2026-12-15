// AD (ledger GAP fill): presence ping — answers that must leave the free-mode marker alone, the retry
// after a refused change, and the stops that send no clear.
import { expect } from "bun:test";
import { type Reply, spec } from "../../harness";

const presenceOnly = { NOMO_NO_SERVICES: "lan,bridge,activity" };
const ROUTE = "POST /v1/cc/presence";

spec("BS-AD-80", "429, 5xx, a JSON 404 that is not 'not found', 409 and a network error leave free mode alone; 410 is a gone strike that does not touch it either", async (sb) => {
  const marker = String(Date.now());
  sb.write("free-mode", marker);
  const sweep = async (reply: Reply) => {
    sb.relay.on(ROUTE, reply);
    const before = sb.relay.find(ROUTE).length;
    await sb.helper.sweepOnce({ env: presenceOnly });
    expect(sb.relay.find(ROUTE)).toHaveLength(before + 1);
    expect(sb.file("free-mode").text).toBe(marker);
    expect(sb.file("config.json").exists).toBe(true);
  };

  for (const reply of [
    { status: 429, json: { error: "slow down" } },
    { status: 500, json: { error: "boom" } },
    { status: 503, text: "" },
    { status: 404, json: { error: "no such route" } },
    { status: 409, json: { error: "pairing not claimed" } },
    { drop: true },
  ] as Reply[]) {
    await sweep(reply);
    expect(sb.file("gone-strikes").exists).toBe(false); // none of these says the pairing is gone
  }

  await sweep({ status: 410, json: { error: "gone" } });
  expect(sb.file("gone-strikes").exists).toBe(true); // the first strike: the pairing stays until a second
});

spec("BS-AD-81", "a change the relay refused (429) is retried at the 27 s minimum gap, not held for the 60 s heartbeat", { timeoutMs: 40_000 }, async (sb) => {
  // check 250 ms, min gap 1350 ms, refresh 3000 ms (BS-AD-51's scale).
  const k = 0.05;
  const [minGap, every] = [27_000 * k, 60_000 * k];
  let n = 0;
  sb.relay.on(ROUTE, () => (++n === 2 ? { status: 429, json: { error: "slow down" } } : undefined));
  await sb.helper.start({ env: { ...presenceOnly, NOMO_TIME_SCALE: String(k) } });
  const first = await sb.relay.waitFor(ROUTE, { count: 1 });
  sb.record("a", { lastEvent: "working", op: "update" }); // the state changes right after the first POST
  const refused = await sb.relay.waitFor(ROUTE, { count: 2, answered: true });
  const retry = await sb.relay.waitFor(ROUTE, { count: 3, timeoutMs: 15_000, answered: true });
  await sb.helper.stop();

  expect(first.json.coding).toEqual([]);
  expect(refused.json.coding).toEqual(["claude"]);
  expect(refused.status).toBe(429);
  expect(retry.json.coding).toEqual(["claude"]);
  expect(retry.status).toBe(200);
  // Timed from the refused POST's answer (the helper counts gaps from an attempt's end): no latency slack.
  expect(retry.at - refused.answeredAt!).toBeGreaterThanOrEqual(minGap);
  expect(retry.at - refused.answeredAt!).toBeLessThan(every); // the min gap, not the heartbeat
});

spec("BS-AD-82", "an idle exit whose accepted presence is already empty sends no clear; a SIGTERM stop sends none even when it is not", async (sb) => {
  // Production gaps (27 s / 60 s): within this case only the start-up POST can go out on its own.
  const env = { ...presenceOnly, NOMO_IDLE_GRACE_MS: "300", NOMO_POLL_MS: "100" };

  // Nothing coding: the start-up POST is the empty state, so the idle exit has nothing to clear.
  const idle = await sb.helper.start({ env });
  expect((await sb.relay.waitFor(ROUTE, { count: 1 })).text).toBe('{"coding":[],"waiting":false}');
  expect((await idle.done).exitCode).toBe(0);
  expect(sb.relay.find(ROUTE)).toHaveLength(1);

  // Coding, then SIGTERM (ownership loss / a manual stop): the successor owns presence, no clear is sent.
  sb.record("a", { lastEvent: "working", op: "update" });
  const helper = await sb.helper.start({ env: presenceOnly });
  expect((await sb.relay.waitFor(ROUTE, { count: 2 })).json.coding).toEqual(["claude"]);
  await sb.helper.stop();
  await helper.done;
  expect(sb.relay.find(ROUTE)).toHaveLength(2);
});
