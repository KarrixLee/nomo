// planOutbox — the courier's pure planner: merge, one-at-a-time, important-first, and what is deleted unsent.
// Mirrors src/core/courier.test.ts ("planOutbox: …").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { planOutbox } from "../../src/core/courier";
import type { InFlight, PlanEntry } from "../../src/core/courier";
import { OUTBOX_EXPIRE_MS, OUTBOX_HELD_END_MAX_MS, OUTBOX_UNKNOWN_MAX_MS } from "../../src/core/outbox";
import type { OutboxFrame } from "../../src/core/outbox";

const NOW = 1_800_000_000_000;
const PAIR = "pair-1";

function frame(sessionId: string, op: OutboxFrame["op"], prio: 0 | 1, ts: number, extra: Partial<OutboxFrame> = {}): OutboxFrame {
  return {
    v: 1, sessionId, op, prio, pairingId: PAIR, agent: "claude", event: "e", version: "2.5.4", writtenAt: ts,
    body: { v: 2, sessionId, op, prio, ts, ...(op === "end" ? {} : { blob: `b-${sessionId}-${ts}` }) }, ...extra,
  };
}

interface In { entries: PlanEntry[]; inFlight: InFlight[]; pairingId: string | null; now: number; retryAllowed: boolean }

const family: LedgerFamily = {
  source: "src/core/courier.ts (planOutbox)",
  note: "input is planOutbox's argument verbatim. expected projects the plan to names: send = entry names in start order, drop = [name, reason] in decision order, waiting = per-session count (a Map in TS).",
  rows: () => {
    const rows: LedgerRow[] = [];
    let seq = 0;
    const entry = (f: OutboxFrame | null, writtenAt = f?.writtenAt ?? NOW, held = false): PlanEntry =>
      ({ name: `${writtenAt}-1-${seq++}${held ? ".held" : ""}.json`, writtenAt, held, frame: f });
    const flight = (e: PlanEntry): InFlight => ({
      name: e.name, sessionId: e.frame!.sessionId, ts: e.frame!.body.ts as number, writtenAt: e.writtenAt,
      important: e.frame!.op !== "update" || e.frame!.prio === 1,
    });
    const plan = (name: string, entries: PlanEntry[], inFlight: InFlight[] = [], over: { pairingId?: string | null; retryAllowed?: boolean; now?: number } = {}) => {
      const input: In = JSON.parse(JSON.stringify({
        entries, inFlight, pairingId: over.pairingId === undefined ? PAIR : over.pairingId, now: over.now ?? NOW + 1000, retryAllowed: over.retryAllowed ?? true,
      }));
      const p = planOutbox(input);
      rows.push({
        name: `planOutbox ${name}`, input,
        expected: { send: p.send.map((e) => e.name), drop: p.drop.map((d) => [d.entry.name, d.reason]), waiting: Object.fromEntries(p.waiting) },
      });
    };

    // merging
    plan("merge: older prio-0 update merged by a newer one", [entry(frame("A", "update", 0, NOW)), entry(frame("A", "update", 0, NOW + 5))]);
    plan("merge: important frames never merged", [
      ...[frame("A", "update", 1, NOW), frame("A", "start", 0, NOW + 1), frame("A", "done", 0, NOW + 2), frame("A", "end", 0, NOW + 3)].map((f) => entry(f)),
      entry(frame("A", "update", 0, NOW + 10)),
    ]);
    plan("merge: a newer prio-0 frame in flight merges an older waiting one", [entry(frame("A", "update", 0, NOW))], [flight(entry(frame("A", "update", 0, NOW + 5)))]);
    plan("merge: an older prio-0 frame in flight merges nothing", [entry(frame("A", "update", 0, NOW + 5))], [flight(entry(frame("A", "update", 0, NOW)))]);

    // ordering
    plan("order: body.ts beats the file name", [entry(frame("A", "update", 1, NOW + 50), NOW - 60_000), entry(frame("A", "start", 0, NOW + 10), NOW)]);
    plan("order: important frame starts past a plain one in flight", [entry(frame("A", "update", 1, NOW + 5))], [flight(entry(frame("A", "update", 0, NOW)))]);
    plan("order: plain frame waits behind a plain one in flight", [entry(frame("A", "update", 0, NOW + 5))], [flight(entry(frame("A", "update", 0, NOW)))]);
    const importantFlying = flight(entry(frame("A", "update", 1, NOW)));
    for (const f of [frame("A", "update", 1, NOW + 5), frame("A", "done", 0, NOW + 6), frame("A", "update", 0, NOW + 7)]) {
      plan(`order: nothing starts while an important frame is in flight (${f.op} prio ${f.prio})`, [entry(f)], [importantFlying]);
    }
    plan("order: blob-less end never overtakes", [entry(frame("A", "end", 0, NOW + 5))], [flight(entry(frame("A", "update", 0, NOW)))]);
    plan("order: blob-bearing end keeps rule 4", [entry(frame("A", "end", 0, NOW + 5, { body: { v: 2, sessionId: "A", op: "end", prio: 0, ts: NOW + 5, blob: "b" } }))], [flight(entry(frame("A", "update", 0, NOW)))]);
    const plainA = entry(frame("A", "update", 0, NOW), NOW);
    const doneB = entry(frame("B", "done", 0, NOW + 9), NOW + 9);
    const plainC = entry(frame("C", "update", 0, NOW + 1), NOW + 1);
    plan("order: sessions independent, important first then oldest", [plainA, doneB, plainC]);
    plan("order: sessions independent, one with a frame in flight starts nothing", [plainA, doneB, plainC], [flight(entry(frame("C", "update", 0, NOW - 5)))]);

    // deleted unsent
    const stale = entry(frame("A", "update", 0, NOW, { pairingId: "old-pair" }));
    const ok = entry(frame("B", "update", 0, NOW));
    plan("drop: wrong pairingId", [stale, ok]);
    plan("drop: unpaired drops everything", [stale, ok], [], { pairingId: null });
    const old = entry(frame("A", "update", 1, NOW));
    plan("drop: expired past 10 min", [old], [], { now: NOW + OUTBOX_EXPIRE_MS + 1 });
    plan("drop: not expired inside 10 min", [old], [], { now: NOW + OUTBOX_EXPIRE_MS - 1 });
    const unknown = entry(null, NOW);
    plan("drop: unknown format left alone while young", [unknown], [], { now: NOW + 60_000 });
    plan("drop: unknown format dropped after a day", [unknown], [], { now: NOW + OUTBOX_UNKNOWN_MAX_MS + 1 });
    plan("drop: malformed dropped at once", [{ ...entry(null, NOW), malformed: true }], [], { now: NOW + 1 });
    const held = entry(frame("A", "end", 0, NOW), NOW, true);
    plan("held end: sent when the back-off allows", [held], [], { retryAllowed: true });
    plan("held end: waits for the back-off clock", [held], [], { retryAllowed: false });
    plan("held end: exempt from the 10-min rule", [held], [], { now: NOW + OUTBOX_EXPIRE_MS + 1 });
    plan("held end: expires after an hour", [held], [], { now: NOW + OUTBOX_HELD_END_MAX_MS + 1 });
    plan("held end: superseded by a newer frame", [held, entry(frame("A", "start", 0, NOW + 100))], [], { retryAllowed: false });
    return rows;
  },
};
export default family;
