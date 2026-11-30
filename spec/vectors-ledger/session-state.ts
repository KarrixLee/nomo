// computeSessionState — the Mac's display-state ranking (end > done > hold > attn > work), its refusals, and
// what CC's own session file may and may not change. Mirrors src/core/session-state.test.ts
// ("computeSessionState — …").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { CC_IDLE_DONE_GRACE_MS, computeSessionState, SESSION_STATE_STALE_MS, STATE_HOLD_MAX_AGE_MS } from "../../src/core/session-state";
import type { CcSessionFile, SessionStateInput } from "../../src/core/session-state";
import type { DecisionHold, SessionRecord } from "../../src/core/shared";

/** JSON round-trip: the row's input is exactly what the TS function saw (undefined keys omitted). */
const j = <T>(x: T): T => JSON.parse(JSON.stringify(x ?? null));

const NOW = 1_800_000_000_000;
const PAIRING = "pairing-abc";
const SESSION = "996bca26-c381-4cf3-acb8-314eb3e8c0a8";
const RECORD_AT = NOW - 30_000;
const CC_AT = NOW - 1_000;

const rec = (over: Partial<SessionRecord> = {}): SessionRecord => ({
  pid: 4391, machine: "mac-mini", label: "api-status", ts: NOW, op: "update", prio: 0, blob: "sealed-blob", pairingId: PAIRING, ...over,
});
const older = (over: Partial<SessionRecord> = {}): SessionRecord => rec({ ts: RECORD_AT, ...over });
const hold = (over: Partial<DecisionHold> = {}): DecisionHold => ({ blob: "sealed-decision-pending", at: NOW - 6_000, pid: 5555, ...over });
const cc = (over: Partial<CcSessionFile> = {}): CcSessionFile => ({
  pid: 4391, sessionId: SESSION, startedAt: NOW - 3_600_000, procStart: "Sat Aug  1 20:11:34 2026",
  entrypoint: "cli", name: "api-status-53", nameSource: "derived", status: "idle", statusUpdatedAt: NOW - 1_000, ...over,
});
const LIVE = { hold: hold(), holdPidAlive: true };

const family: LedgerFamily = {
  source: "src/core/session-state.ts (computeSessionState)",
  note: "input is the SessionStateInput verbatim (JSON; an absent key is undefined). A NaN attentionStalledAt / hold.at cannot ride JSON, so those test variants appear as null (the same non-finite branch). expected null = refused.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const st = (name: string, over: Partial<SessionStateInput> = {}) => {
      const input = j({ sessionId: SESSION, record: rec(), pairingId: PAIRING, pidAlive: true, now: NOW, ...over }) as SessionStateInput;
      rows.push({ name: `computeSessionState ${name}`, input, expected: j(computeSessionState(input)) });
    };
    /** The world with a usable CC file: the probe agrees with the file's own claimed start. */
    const withCc = (name: string, file: Partial<CcSessionFile>, over: Partial<SessionStateInput> = {}) =>
      st(name, { cc: cc(file), ccProcStartedAt: file.startedAt ?? NOW - 3_600_000, ...over });

    // the ranking table
    st("rank1 end: delivered op:end", { record: rec({ op: "end" }) });
    st("rank1 end: pre-delivery corrective", { correctives: { ended: true } });
    st("rank1 stale: 1 ms past the 24 h cap", { record: rec({ ts: NOW - SESSION_STATE_STALE_MS - 1 }) });
    st("rank1 stale: exactly at the cap is working", { record: rec({ ts: NOW - SESSION_STATE_STALE_MS }) });
    st("rank1 reap: pid gone", { pidAlive: false });
    st("rank1 reap: record gone", { record: null, pidAlive: false });
    st("rank2 hold: hold blob verbatim", { record: rec({ prio: 1 }), ...LIVE });
    st("rank3 done: op:done", { record: rec({ op: "done" }) });
    st("rank3 done: lastEvent done", { record: rec({ op: "update", lastEvent: "done" }) });
    st("rank3 done: corrective done", { correctives: { done: true } });
    st("rank3 done authored: corrective done over a needsAttention blob", { record: rec({ op: "done", lastEvent: "done", prio: 1, blob: "sealed-needs-attention" }) });
    st("rank3 done authored: stamped at the record ts", { record: rec({ op: "done", ts: RECORD_AT }) });
    st("sid: LAN-authored plaintext carries sid", { record: rec({ op: "done", lastEvent: "done", prio: 1, blob: "sealed" }) });
    st("rank4 attn: prio 1, no hold", { record: rec({ prio: 1 }) });
    st("rank5 work: live pid", {});
    st("order: end beats done/hold/attn", { record: rec({ op: "end", prio: 1 }), ...LIVE });
    st("order: done beats hold/attn", { record: rec({ op: "done", prio: 1 }), ...LIVE });
    st("order: hold beats attn", { record: rec({ prio: 1 }), ...LIVE });
    st("order: prio 0 is work", { record: rec({ prio: 0 }) });
    st("ride-along: codex agent and startedAt", { record: rec({ agent: "codex", sessionStartedAt: 1_700_000_000_000 }) });

    // attn/net
    const stalled = (over: Partial<SessionRecord>) => rec({ attentionStalledAt: NOW - 5_000, ...over });
    st("attn/net: prio 1 + attentionStalledAt", { record: stalled({ prio: 1 }) });
    st("attn/net additive: no marker is plain attn", { record: rec({ prio: 1, attentionStalledAt: undefined }) });
    st("attn/net never relabels: hold", { record: stalled({ prio: 1 }), ...LIVE });
    st("attn/net never relabels: done", { record: stalled({ op: "done", prio: 1 }) });
    st("attn/net never relabels: end", { record: stalled({ op: "end", prio: 1 }) });
    st("attn/net never relabels: reap", { record: stalled({ prio: 1 }), pidAlive: false });
    st("attn/net never relabels: work", { record: stalled({ prio: 0 }) });
    st("attn/net garbage: null marker", { record: rec({ prio: 1, attentionStalledAt: null as unknown as number }) });
    st("attn/net garbage: string marker", { record: rec({ prio: 1, attentionStalledAt: "soon" as unknown as number }) });
    st("attn/net with attentionKind: stalled question", { record: rec({ prio: 1, attentionKind: "userInput", attentionStalledAt: NOW - 5_000 }) });

    // attentionKind
    st("attentionKind rides: needsAttention", { record: rec({ prio: 1, attentionKind: "userInput" }) });
    st("attentionKind rides: decisionPending", { record: rec({ prio: 1, attentionKind: "userInput" }), ...LIVE });
    st("attentionKind rides: held question on a prio-0 record", { record: rec({ prio: 0, attentionKind: "userInput" }), ...LIVE });
    st("attentionKind never relabels: done", { record: rec({ op: "done", prio: 0, attentionKind: "userInput" }) });
    st("attentionKind never relabels: working", { record: rec({ prio: 0, attentionKind: "userInput" }) });
    st("attentionKind never relabels: end", { record: rec({ op: "end", attentionKind: "userInput" }) });
    st("attentionKind never relabels: reap", { record: rec({ prio: 1, attentionKind: "userInput" }), pidAlive: false });
    st("attentionKind omitted: no marker", { record: rec({ prio: 1, attentionKind: undefined }) });

    // refusals
    st("refusal: no blob", { record: rec({ blob: undefined }) });
    st("refusal: empty blob", { record: rec({ blob: "" }) });
    st("refusal: other pairing", { record: rec({ pairingId: "pairing-old" }) });
    st("refusal: record pairing unknown", { record: rec({ pairingId: undefined }) });
    st("refusal: unpaired", { pairingId: undefined });
    st("no ts: stamped now, not dropped", { record: rec({ ts: undefined as unknown as number }) });

    // a live hold outranks a prio:0 write
    st("hold vs prio0: write during the hold keeps the card", { record: rec({ prio: 0, ts: NOW }), hold: hold({ at: NOW - 6_000 }), holdPidAlive: true });
    st("hold vs terminal: done takes the card down", { record: rec({ op: "done", prio: 0 }), ...LIVE });
    st("hold vs terminal: end takes the card down", { record: rec({ op: "end" }), ...LIVE });
    st("hold vs terminal: dead pid takes the card down", { ...LIVE, pidAlive: false });
    st("hold release: dead holder", { record: rec({ prio: 1 }), hold: hold(), holdPidAlive: false });
    st("hold release: TTL", { record: rec({ prio: 1 }), hold: hold({ at: NOW - STATE_HOLD_MAX_AGE_MS - 1 }), holdPidAlive: true });
    st("hold release: empty blob", { record: rec({ prio: 1 }), hold: hold({ blob: "" }), holdPidAlive: true });
    st("hold release: no marker", { record: rec({ prio: 1 }), hold: null, holdPidAlive: true });
    st("hold release: null at", { record: rec({ prio: 1 }), hold: hold({ at: null as unknown as number }), holdPidAlive: true });
    st("hold release: no pid", { record: rec({ prio: 1 }), hold: hold({ pid: undefined as unknown as number }), holdPidAlive: true });

    // what CC's file may and may not do
    const busyNow = { status: "busy" as const, statusUpdatedAt: CC_AT };
    withCc("cc holds back done: busy later", busyNow, { record: older({ op: "done" }) });
    for (const later of [1_000, 10_000, 60_000]) withCc(`cc holds back done: same at now+${later}`, busyNow, { record: older({ op: "done" }), now: NOW + later });
    withCc("cc holds back done: new title re-describes", busyNow, { record: older({ op: "done", title: "Fix the LAN feed" }) });
    withCc("cc holds back done: new status write re-describes", { status: "busy", statusUpdatedAt: CC_AT + 5_000 }, { record: older({ op: "done" }), now: NOW + 5_000 });
    withCc("cc busy older than the record holds nothing back", { status: "busy", statusUpdatedAt: NOW - 1 }, { record: rec({ op: "done" }) });
    withCc("cc future status write ignored", { status: "busy", statusUpdatedAt: NOW + 60_000 }, { record: older({ op: "done" }) });
    withCc("cc advances working: idle past grace", { status: "idle", statusUpdatedAt: RECORD_AT + CC_IDLE_DONE_GRACE_MS + 1 }, { record: older() });
    withCc("cc advances working: idle at grace edge stays working", { status: "idle", statusUpdatedAt: RECORD_AT + CC_IDLE_DONE_GRACE_MS }, { record: older() });
    withCc("cc corroborates done", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ op: "done" }) });
    st("cc corroborates done: same record without cc", { record: older({ op: "done" }) });
    st("cc never creates a row", { record: null, cc: cc({ status: "busy", statusUpdatedAt: CC_AT }), ccProcStartedAt: NOW - 3_600_000 });
    withCc("cc never overrides hold or rank1: hold, busy", busyNow, { record: older({ prio: 1 }), ...LIVE });
    withCc("cc never overrides hold or rank1: hold, idle", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ prio: 1 }), ...LIVE });
    withCc("cc never overrides hold or rank1: reap", busyNow, { record: older(), pidAlive: false });
    withCc("cc never overrides hold or rank1: end", busyNow, { record: older({ op: "end" }) });
    withCc("cc never clears attention: prio 1", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ prio: 1 }) });
    withCc("cc never clears attention: lastEvent needsAttention", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ lastEvent: "needsAttention" }) });
    const unusable: [string, Partial<SessionStateInput>][] = [
      ["no cc input", {}],
      ["cc null", { cc: null }],
      ["no probe", { cc: cc({ statusUpdatedAt: CC_AT }) }],
      ["no status", { cc: cc({ status: undefined }), ccProcStartedAt: NOW - 3_600_000 }],
      ["3-day-old status", { cc: cc({ statusUpdatedAt: NOW - 3 * 86_400_000 }), ccProcStartedAt: NOW - 3_600_000 }],
      ["other sessionId", { cc: cc({ sessionId: "other", statusUpdatedAt: CC_AT }), ccProcStartedAt: NOW - 3_600_000 }],
      ["other pid", { cc: cc({ pid: 9999, statusUpdatedAt: CC_AT }), ccProcStartedAt: NOW - 3_600_000 }],
    ];
    for (const [name, over] of unusable) {
      st(`cc unusable degrades: ${name}, working`, { record: older(), ...over });
      st(`cc unusable degrades: ${name}, done`, { record: older({ op: "done" }), ...over });
    }
    // The store-level corpus (lan-listener.test.ts "the CC file is ignored unless…"): record s1/pid 4242, op done.
    for (const [name, bent] of [
      ["other sessionId", { pid: 4242, sessionId: "someone-else", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["other pid", { pid: 9999, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["start 2 h off", { pid: 4242, sessionId: "s1", startedAt: NOW - 7_200_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["no status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, statusUpdatedAt: NOW - 1_000 }],
      ["3-day-old status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 3 * 86_400_000 }],
      ["future status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW + 60_000 }],
    ] as const) {
      st(`cc store corpus ignored: ${name}`, {
        sessionId: "s1", record: rec({ pid: 4242, op: "done", ts: NOW - 30_000 }), cc: bent as CcSessionFile, ccProcStartedAt: NOW - 3_600_000,
      });
    }
    const idle = { status: "idle" as const, statusUpdatedAt: RECORD_AT + CC_IDLE_DONE_GRACE_MS + 1 };
    withCc("cc title fallback: record has none", idle, { record: older({ title: undefined }) });
    withCc("cc title fallback: record title wins", idle, { record: older({ title: "Fix the LAN feed" }) });
    withCc("cc title fallback: non-derived nameSource", { ...idle, nameSource: "user" }, { record: older({ title: undefined }) });

    // Codex divergence
    st("codex suffix: work/cx", { record: rec({ agent: "codex" }) });
    st("codex suffix: done/cx", { record: rec({ agent: "codex", op: "done" }) });
    withCc("codex ignores cc: busy over done", busyNow, { record: older({ agent: "codex", op: "done" }) });
    withCc("codex ignores cc: idle over working", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ agent: "codex" }) });
    withCc("provisional ignores cc: busy over done", busyNow, { record: older({ provisional: true, op: "done" }) });
    withCc("provisional ignores cc: idle over working", { status: "idle", statusUpdatedAt: CC_AT }, { record: older({ provisional: true }) });
    for (const agent of ["claude", "codex"] as const) {
      st(`no suffix ${agent}: end`, { record: rec({ agent, op: "end" }) });
      st(`no suffix ${agent}: reap`, { record: rec({ agent }), pidAlive: false });
      st(`no suffix ${agent}: hold`, { record: rec({ agent, prio: 1 }), ...LIVE });
      st(`no suffix ${agent}: attn`, { record: rec({ agent, prio: 1 }) });
    }
    return rows;
  },
};
export default family;
