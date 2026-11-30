// Ledger vectors: src/core/activity.ts addEvent / freeze / parseState — the day-row fold (dedupe, Claude output
// growth, midnight straddle, slot bitmap, frozen rows, out-of-range ts, tz adoption). Mirrors src/core/activity.test.ts.
import { addEvent, emptyState, freeze, parseClaudeLine, parseState, serializeState, type ActivityEvent, type State } from "../../src/core/activity";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const TZ = "Asia/Tokyo";
const NOW = Date.parse("2026-11-04T00:00:00Z");

type Step =
  | { op: "event"; event: ActivityEvent }
  | { op: "claudeLine"; line: string }
  | { op: "reload" }
  | { op: "freeze"; now: number };

const asst = (id: string, req: string, ts: string, out = 10, sid = "s1", thinking?: number) => JSON.stringify({
  type: "assistant", timestamp: ts, sessionId: sid, requestId: req, userType: "external",
  message: { id, model: "claude-x", usage: {
    input_tokens: 1, output_tokens: out, cache_creation_input_tokens: 2, cache_read_input_tokens: 3,
    ...(thinking !== undefined ? { output_tokens_details: { thinking_tokens: thinking } } : {}),
  } },
});
const line = (l: string): Step => ({ op: "claudeLine", line: l });
const turn = (ts: string | number, id: string, agent: ActivityEvent["agent"] = "claude"): Step =>
  ({ op: "event", event: { ts: typeof ts === "number" ? ts : Date.parse(ts), agent, sessionId: "s", kind: "turn", id } });

/** Run the steps on a state pinned to TZ (or loaded from `state`), recording each addEvent result
 *  (null = the line did not parse) and the final serialized state. */
function run(name: string, steps: Step[], state?: string): LedgerRow {
  let st: State;
  if (state === undefined) { st = emptyState(); st.tz = TZ; } else st = parseState(state);
  if (st.tz !== TZ) throw new Error("activity-state: initial state must be pinned to Asia/Tokyo");
  const results: (boolean | null)[] = [];
  for (const s of steps) {
    if (s.op === "event") results.push(addEvent(st, s.event));
    else if (s.op === "claudeLine") { const ev = parseClaudeLine(s.line); results.push(ev ? addEvent(st, ev) : null); }
    else if (s.op === "reload") st = parseState(serializeState(st));
    else freeze(st, s.now);
  }
  return { name, input: { tz: TZ, ...(state !== undefined ? { state } : {}), steps }, expected: { results, state: JSON.parse(serializeState(st)) } };
}

/** The state plugin 2.3.6 left after counting one CC line: no `ko` on any day. */
function state236(): string {
  const st = emptyState(); st.tz = TZ;
  addEvent(st, parseClaudeLine(asst("m1", "r1", "2026-11-03T01:00:00Z", 5))!);
  const o = JSON.parse(serializeState(st));
  for (const d of o.days) delete d.ko;
  return JSON.stringify(o);
}

/** parseState under a given process zone (the zone a state file without a valid tz adopts). */
function parseUnder(name: string, currentZone: string, text: string): LedgerRow {
  const real = process.env.TZ;
  process.env.TZ = currentZone;
  try {
    if (emptyState().tz !== currentZone) throw new Error(`activity-state: could not pin the process zone to ${currentZone}`);
    return { name, input: { currentZone, text }, expected: JSON.parse(serializeState(parseState(text))) };
  } finally {
    if (real === undefined) delete process.env.TZ; else process.env.TZ = real;
  }
}

const TS = "2026-11-03T01:00:00Z";
const BEFORE = "2026-11-02T14:59:50Z"; // 23:59:50 JST 11-02
const AFTER = "2026-11-02T15:00:10Z"; // 00:00:10 JST 11-03
const OLD = NOW - 50 * 86_400_000;
const codex = (o: number): Step => ({ op: "event", event: { ts: Date.parse(TS), agent: "codex", sessionId: "s", kind: "assistant", id: "cx:u:a:1", tokens: { i: 1, o, cw: 0, cr: 0 } } });

const family: LedgerFamily = {
  source: "src/core/activity.ts (addEvent, freeze, parseState, serializeState, parseClaudeLine)",
  note: "Steps: event = addEvent(ev); claudeLine = addEvent(parseClaudeLine(line)) (null result = unparsed); reload = parseState(serializeState(state)); freeze = freeze(state, now). expected.state is serializeState's JSON. Zone Asia/Tokyo throughout; parseState rows give the process zone as currentZone.",
  rows: () => [
    run("addEvent claude repeated id keeps the largest output across reload and re-read", [
      line(asst("m1", "r1", TS, 5)), line(asst("m1", "r1", TS, 5)), { op: "reload" }, line(asst("m1", "r1", TS, 364)),
      line(asst("m1", "r1", TS, 5)), line(asst("m1", "r1", TS, 364)), line(asst("m1", "r1", TS, 300)),
    ]),
    run("addEvent claude reasoning growth is added across reload, a re-read adds nothing", [
      line(asst("m1", "r1", TS, 10, "s1", 0)), line(asst("m1", "r1", TS, 500, "s1", 300)), { op: "reload" },
      line(asst("m1", "r1", TS, 900, "s1", 600)),
      line(asst("m1", "r1", TS, 10, "s1", 0)), line(asst("m1", "r1", TS, 500, "s1", 300)), line(asst("m1", "r1", TS, 900, "s1", 600)),
    ]),
    run("addEvent claude message across local midnight counts on the day first seen (earlier line first)", [
      line(asst("m1", "r1", BEFORE, 5)), line(asst("m1", "r1", AFTER, 364)),
    ]),
    run("addEvent claude message across local midnight counts on the day first seen (later line first)", [
      line(asst("m2", "r2", AFTER, 364)), line(asst("m2", "r2", BEFORE, 5)),
    ]),
    run("addEvent claude id with no ko entry (2.3.6) takes later output growth", [
      line(asst("m1", "r1", TS, 5)), line(asst("m1", "r1", TS, 364)),
    ], state236()),
    run("addEvent codex repeated id is a plain duplicate", [codex(5), codex(50)]),
    run("addEvent slot bits OR within a day and after reload", [
      turn("2026-11-02T15:00:00Z", "a"), turn("2026-11-02T15:07:00Z", "b"), turn("2026-11-03T14:59:00Z", "c"),
      { op: "reload" }, turn("2026-11-02T15:12:00Z", "d"),
    ]),
    run("addEvent a frozen day row accepts nothing, old rows are pruned", [
      turn(OLD, "a"), { op: "freeze", now: NOW }, turn(OLD, "b"), { op: "freeze", now: NOW + 400 * 86_400_000 },
    ]),
    run("addEvent finite ts past Date's range is refused", [turn(1e20, "x")]),
    (() => {
      const st = emptyState(); st.tz = TZ;
      addEvent(st, { ts: Date.parse("2026-11-02T23:00:00Z"), agent: "claude", sessionId: "s", kind: "turn", id: "a" });
      const old = JSON.parse(serializeState(st));
      return parseUnder("parseState unknown tz is ignored, the current zone kept", "Europe/Paris", JSON.stringify({ ...old, tz: "Mars/Olympus" }));
    })(),
    (() => {
      const st = emptyState(); st.tz = TZ;
      addEvent(st, { ts: Date.parse("2026-11-02T23:00:00Z"), agent: "claude", sessionId: "s", kind: "turn", id: "a" });
      const { tz: _drop, ...old } = JSON.parse(serializeState(st));
      return parseUnder("parseState missing tz adopts the current zone, rows kept", "Europe/Paris", JSON.stringify(old));
    })(),
    (() => {
      const st = emptyState(); st.tz = TZ;
      addEvent(st, { ts: Date.parse("2026-11-02T23:00:00Z"), agent: "claude", sessionId: "s", kind: "turn", id: "a" });
      const old = JSON.parse(serializeState(st));
      return parseUnder("parseState valid foreign tz is kept", "Asia/Tokyo", JSON.stringify({ ...old, tz: "America/New_York" }));
    })(),
  ],
};
export default family;
