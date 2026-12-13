// AD: Activity — line parsers and token rules (Codex rollouts: turns, token_count, subagents, forks).
import { expect } from "bun:test";
import { anHourAgo, type Sandbox, spec } from "../../harness";

const PARENT = "11111111-1111-4111-8111-111111111111";
const T0 = anHourAgo();
const at = (s: number) => new Date(T0 + s * 1000).toISOString();
const meta = (payload: object) => ({ timestamp: at(0), type: "session_meta", payload });
const model = (m: string) => ({ timestamp: at(0), type: "turn_context", payload: { model: m } });
const started = (turn: string, s: number) => ({ timestamp: at(s), type: "event_msg", payload: { type: "task_started", turn_id: turn } });
/** A token_count event: this turn's usage and the thread's cumulative total. */
const tokens = (s: number, total: number, last: Record<string, number>) =>
  ({ timestamp: at(s), type: "event_msg", payload: { type: "token_count", info: { total_token_usage: { total_tokens: total }, last_token_usage: last } } });

/** The codex row of the summary the last `reset` uploaded. */
async function codexRow(sb: Sandbox) {
  const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
  return (await sb.phone.open(full.json.blob)).days.find((d: { a: string }) => d.a === "codex");
}

spec("BS-AD-39", "Codex tokens: uncached input, output without reasoning, duplicates once; a subagent adds no turn and counts under its parent", async (sb) => {
  const usage = { input_tokens: 100, cached_input_tokens: 40, output_tokens: 30, reasoning_output_tokens: 10, cache_write_input_tokens: 0 };
  sb.codexRollout(PARENT, [meta({ id: PARENT }), model("gpt-5"), started("T", 1), tokens(2, 130, usage), tokens(3, 130, usage)]);
  await sb.run("reset");

  expect(await codexRow(sb)).toMatchObject({ s: 1, t: 1, u: [{ m: "gpt-5", i: 60, o: 20, cw: 0, cr: 40, r: 10 }] });

  const SUB = "22222222-2222-4222-8222-222222222222";
  sb.codexRollout(SUB, [
    meta({ id: SUB, source: { subagent: { thread_spawn: { parent_thread_id: PARENT } } } }),
    model("gpt-5-mini"), started("T2", 4), tokens(5, 15, { input_tokens: 10, output_tokens: 5 }),
  ]);
  await sb.run("reset");

  const row = await codexRow(sb);
  expect(row).toMatchObject({ s: 1, t: 1 }); // no new turn, no new session: the parent's
  expect(row.u).toContainEqual({ m: "gpt-5-mini", i: 10, o: 5, cw: 0, cr: 0 });
});

spec("BS-AD-40", "a forked rollout skips the copied parent head (and zero-usage events) and counts in full when the parent is gone", async (sb) => {
  const head = [tokens(1, 100, { input_tokens: 80, cached_input_tokens: 0, output_tokens: 20 }), tokens(2, 150, { input_tokens: 40, cached_input_tokens: 0, output_tokens: 10 })];
  const fork = (from: string) => [meta({ forked_from_id: from }), model("gpt-5"), ...head, tokens(3, 150, { input_tokens: 0, cached_input_tokens: 0, output_tokens: 0 }), tokens(4, 185, { input_tokens: 30, cached_input_tokens: 0, output_tokens: 5 })];
  sb.codexRollout(PARENT, [meta({ id: PARENT }), model("gpt-5"), ...head]);
  sb.codexRollout("33333333-3333-4333-8333-333333333333", fork(PARENT));
  await sb.run("reset");

  // parent 120/30 + the fork's own 30/5 only
  expect((await codexRow(sb)).u).toEqual([{ m: "gpt-5", i: 150, o: 35, cw: 0, cr: 0 }]);

  sb.codexRollout("44444444-4444-4444-8444-444444444444", fork("55555555-5555-4555-8555-555555555555"));
  await sb.run("reset");

  // no parent rollout to match against: every event of this fork counts (+150 / +35)
  expect((await codexRow(sb)).u).toEqual([{ m: "gpt-5", i: 300, o: 70, cw: 0, cr: 0 }]);
});
