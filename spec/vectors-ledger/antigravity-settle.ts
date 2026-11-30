// antigravityRunSettled (src/entries/cc-watchdog.ts): has an Antigravity turn ended with no event? Inputs mirror
// src/core/antigravity.test.ts ("FIX 1" and "the 10 s settle tick" describes).
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import type { SessionRecord } from "../../src/core/shared";
import { ANTIGRAVITY_SETTLE_GRACE_MS, antigravityRunSettled } from "../../src/entries/cc-watchdog";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const NOW = 1_800_000_000_000;
type R = Partial<SessionRecord>;
const rec = (over: R): SessionRecord => ({ op: "update", lastEvent: "working", ts: NOW - 60_000, agent: "antigravity", ...over }) as SessionRecord;
type Run = { readAt: number; status: string; lastModifiedMs?: number; lastUserInputMs?: number; notFullyIdle?: boolean };

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts antigravityRunSettled",
  note: "input.run is what the injected run-status probe returns for the conversation (null = no probe result).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const settle = (name: string, record: SessionRecord, run: Run | null) => rows.push({
      name: `antigravityRunSettled ${name}`, input: { sessionId: CONV, record, now: NOW, run },
      expected: antigravityRunSettled(CONV, record, NOW, () => (run ?? undefined) as never),
    });

    // FIX 1
    const working = (over: R = {}) => rec({ ts: NOW - ANTIGRAVITY_SETTLE_GRACE_MS, ...over });
    const idleAt = (ms: number): Run => ({ readAt: NOW, status: "CASCADE_RUN_STATUS_IDLE", lastModifiedMs: ms });
    const turn = working({ turnStartedAt: Math.floor((NOW - ANTIGRAVITY_SETTLE_GRACE_MS) / 1000) });
    const input = turn.ts - 594;
    settle("Stop IDLE before the stamp settles via this turn's prompt", turn, { readAt: NOW, status: "CASCADE_RUN_STATUS_IDLE", lastModifiedMs: input, lastUserInputMs: input });
    settle("Stop IDLE with a previous turn's prompt → not", turn, { readAt: NOW, status: "CASCADE_RUN_STATUS_IDLE", lastModifiedMs: input, lastUserInputMs: input - 60_000 });
    settle("RUNNING with this turn's prompt → not", turn, { readAt: NOW, status: "CASCADE_RUN_STATUS_RUNNING", lastModifiedMs: input, lastUserInputMs: input });
    settle("IDLE modified after the stamp → settled", working(), idleAt(NOW - 5_000));
    settle("inside the grace → not", working({ ts: NOW - 1_000 }), idleAt(NOW));
    settle("RUNNING → not", working(), { readAt: NOW, status: "CASCADE_RUN_STATUS_RUNNING", lastModifiedMs: NOW });
    settle("IDLE older than the row's stamp → not", working(), idleAt(NOW - ANTIGRAVITY_SETTLE_GRACE_MS - 1));
    settle("IDLE with no parseable time → not", working(), { readAt: NOW, status: "CASCADE_RUN_STATUS_IDLE" });
    settle("no probe result → not", working(), null);
    settle("another agent → not", working({ agent: "cursor" }), idleAt(NOW));
    settle("done row → not", working({ op: "done", lastEvent: "done" }), idleAt(NOW));

    // the 10 s settle tick guards
    const TURN = Math.floor((NOW - 30_000) / 1000);
    const w2 = (over: R = {}) => rec({ ts: NOW - 30_000, turnStartedAt: TURN, ...over });
    const idle = (over: Partial<Run> = {}): Run => ({
      readAt: NOW, status: "CASCADE_RUN_STATUS_IDLE", lastModifiedMs: NOW - 30_500, lastUserInputMs: NOW - 30_500, notFullyIdle: false, ...over,
    });
    settle("read confirmed at the row's stamp → not", w2(), idle({ readAt: NOW - 30_000 }));
    settle("read confirmed 1 ms after the stamp → settled", w2(), idle({ readAt: NOW - 29_999 }));
    settle("RUNNING + notFullyIdle → not", w2(), idle({ status: "CASCADE_RUN_STATUS_RUNNING", notFullyIdle: true }));
    settle("IDLE + notFullyIdle → not", w2(), idle({ notFullyIdle: true }));
    return rows;
  },
};
export default family;
