// Pure per-record gates of the watchdog (src/entries/cc-watchdog.ts): the verdict/eligibility predicates each
// sweep net keys on. Inputs mirror src/entries/cc-watchdog.test.ts. Injected predicates are spelled as data:
// `alivePids` (the pids the liveness probe answers true for), `transcriptMtimeMs` (the transcript-mtime
// reader's answer; null = unreadable).
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import type { SessionRecord, PendingConfig } from "../../src/core/shared";
import type { DiscoveredSession } from "../../src/core/adapter";
import { codexAdapter, claudeAdapter } from "../../src/core/adapter";
import {
  buildProvisionalRecord, CLAUDE_AWAITING_PROMPT_REAP_MS, classifySession, devinTurnRejected, heartbeatKind,
  isClaudeIdleReapEligible, isRetireEligible, isWaitingSession, pendingPairingExpired, planPickerPendingExpired,
  PLAN_PICKER_PENDING_MAX_MS, postOutcomeForStatus, provisionalsCoveredByReal, RETIRE_AFTER_MS, shouldHeartbeat,
  shouldIdleProvisionalCheck, shouldInterruptCheck, shouldPendingApprovalCheck, shouldPendingDoneCheck,
  shouldPlanPickerVerificationCheck, shouldRepairTitle, WAITING_HEARTBEAT_AFTER_MS,
} from "../../src/entries/cc-watchdog";

type R = Partial<SessionRecord> & Record<string, unknown>;
const rec = (over: R = {}): SessionRecord => ({ pid: 4242, machine: "mac", label: "proj", ts: 1_000_000, ...over }) as SessionRecord;
const REAP_MS = 1_800_000;
const SHORT_MS = CLAUDE_AWAITING_PROMPT_REAP_MS;
const HB_MS = 300_000;

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts (classifySession, isClaudeIdleReapEligible, shouldHeartbeat, heartbeatKind, shouldPendingDoneCheck, shouldInterruptCheck, shouldPendingApprovalCheck, shouldRepairTitle, provisionalsCoveredByReal, isRetireEligible, pendingPairingExpired, postOutcomeForStatus, planPickerPendingExpired, isWaitingSession, devinTurnRejected, shouldIdleProvisionalCheck, shouldPlanPickerVerificationCheck; buildProvisionalRecord builds the provisional rows)",
  note: "alivePids = the pids the injected liveness probe answers true for. transcriptMtimeMs = the injected transcript-mtime reader's answer (null = unreadable); rows without it use records with no transcript, so the default reader is never reached. adapter = the AgentAdapter passed (codex has the pending-approval classifier, claude has none). shouldHeartbeat/heartbeatKind call isClaudeIdleReapEligible with its default reader, which is never reached in these rows (no transcript, or an earlier gate decides). A non-finite pid cannot come out of JSON.parse, so only absent/null/string pids are vectored. devinTurnRejected: rejectedAtSec = the sessions.db chain-head rejection time the injected reader answers (null = none), dbMtimeMs = the injected sessions.db mtime. A provisional row's input is the buildProvisionalRecord arguments; its record is in expected.record.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const push = (name: string, input: unknown, expected: unknown) => rows.push({ name, input, expected });

    // classifySession
    const cls = (name: string, record: SessionRecord | null, now: number, alivePids: number[]) =>
      push(`classifySession ${name}`, { record, now, alivePids }, classifySession(record, now, (p) => alivePids.includes(p)));
    cls("null record → delete", null, 1_000_000, []);
    cls("no pid → delete", { machine: "m", label: "l", ts: 1 } as unknown as SessionRecord, 1, []);
    cls("null pid → delete", { pid: null, machine: "m", label: "l", ts: 1 } as unknown as SessionRecord, 1, []);
    cls("string pid → delete", { pid: "4242", machine: "m", label: "l", ts: 1 } as unknown as SessionRecord, 1, [4242]);
    cls("no ts → delete", { pid: 4242, machine: "m", label: "l" } as unknown as SessionRecord, 1, [4242]);
    cls("stale >24h dead pid → stale", rec(), 1_000_000 + 86_400_000 + 1, []);
    cls("stale >24h live pid → stale", rec(), 1_000_000 + 86_400_000 + 1, [4242]);
    cls("exactly 24h dead pid → end", rec(), 1_000_000 + 86_400_000, []);
    cls("codex tuiPid dead, app-server pid live → end", rec({ agent: "codex", pid: 937, tuiPid: 64799 }), 1_000_000, [937]);
    cls("codex tuiPid live, app-server pid dead → keep", rec({ agent: "codex", pid: 937, tuiPid: 64799 }), 1_000_000, [64799]);

    // isClaudeIdleReapEligible
    const now = 100_000_000;
    const reap = (name: string, record: SessionRecord, n: number, transcriptMtimeMs?: number | null) =>
      push(`isClaudeIdleReapEligible ${name}`, { record, now: n, ...(transcriptMtimeMs !== undefined ? { transcriptMtimeMs } : {}) },
        isClaudeIdleReapEligible(record, n, () => transcriptMtimeMs ?? undefined));
    reap("devin working quiet 30 min → eligible", rec({ agent: "devin", lastEvent: "working", ts: now - REAP_MS }), now);
    reap("devin working 1 ms under 30 min → not", rec({ agent: "devin", lastEvent: "working", ts: now - REAP_MS + 1 }), now);
    reap("cursor working quiet 30 min → eligible", rec({ agent: "cursor", lastEvent: "working", ts: now - REAP_MS }), now);
    reap("antigravity working quiet 30 min → eligible", rec({ agent: "antigravity", lastEvent: "working", ts: now - REAP_MS }), now);
    reap("resumed sessionStart no marker past 30 min → eligible", rec({ lastEvent: "sessionStart", ts: now - REAP_MS }), now);
    const opened = (over: R = {}) => rec({ lastEvent: "sessionStart", op: "start", awaitingPrompt: true, ...over });
    reap("awaitingPrompt + working past short clock → eligible", opened({ lastEvent: "working", op: "update", ts: now - (SHORT_MS + 1_000) }), now);
    reap("awaitingPrompt + needsAttention → not", opened({ lastEvent: "needsAttention", ts: now - (SHORT_MS + 1_000) }), now);
    reap("awaitingPrompt + done → not", opened({ lastEvent: "done", op: "done", ts: now - (SHORT_MS + 1_000) }), now);
    reap("awaitingPrompt + codex → not", opened({ agent: "codex", ts: now - (SHORT_MS + 1_000) }), now);
    reap("awaitingPrompt + opencode → not", opened({ agent: "opencode", ts: now - (SHORT_MS + 1_000) }), now);
    reap("awaitingPrompt + provisional → not", opened({ provisional: true, ts: now - (SHORT_MS + 1_000) }), now);
    const vetoRec = opened({ ts: now - (SHORT_MS + 1_000), transcript: "/tmp/t.jsonl" });
    reap("awaitingPrompt transcript written inside short clock → not", vetoRec, now, now - (SHORT_MS - 1_000));
    reap("awaitingPrompt transcript quiet past short clock → eligible", vetoRec, now, now - (SHORT_MS + 1_000));
    reap("awaitingPrompt transcript unreadable → eligible", vetoRec, now, null);

    // shouldHeartbeat / heartbeatKind
    const hb = (name: string, record: SessionRecord, n: number, lastHeartbeat: number | null, correctedThisSweep: boolean) =>
      push(`shouldHeartbeat ${name}`, { record, now: n, lastHeartbeat, correctedThisSweep },
        shouldHeartbeat(record, n, lastHeartbeat ?? undefined, correctedThisSweep));
    hb("reap-eligible working (30 min quiet) → no beat", rec({ lastEvent: "working", ts: now - REAP_MS }), now, null, false);
    hb("working 10 min quiet → beat", rec({ lastEvent: "working", ts: now - 600_000 }), now, null, false);
    hb("awaitingPrompt row 10 min quiet → no beat", opened({ blob: "B", ts: now - 600_000 }), now, null, false);
    hb("same row without awaitingPrompt → beat", rec({ lastEvent: "sessionStart", op: "start", blob: "B", ts: now - 600_000 }), now, null, false);
    const hbNow = 5_000_000;
    const quiet = rec({ ts: hbNow - HB_MS });
    hb("throttled 1 s after last beat → no beat", quiet, hbNow, hbNow - 1_000, false);
    hb("throttle 1 ms before re-arm → no beat", quiet, hbNow, hbNow - HB_MS + 1, false);
    hb("throttle re-arms exactly 5 min after last beat → beat", quiet, hbNow, hbNow - HB_MS, false);
    hb("corrected this sweep → no beat", quiet, hbNow, null, true);
    hb("working idle 2 h op:update → no beat (reap owns it)", rec({ lastEvent: "working", op: "update", blob: "WORK", ts: hbNow - 7_200_000 }), hbNow, null, false);
    const hk = (name: string, record: SessionRecord, n: number, pairingIsNew: boolean) =>
      push(`heartbeatKind ${name}`, { record, now: n, lastHeartbeat: null, lastWaitingBeat: null, correctedThisSweep: false, pairingIsNew },
        heartbeatKind(record, n, undefined, undefined, false, pairingIsNew));
    hk("awaitingPrompt row past short clock, new pairing → none", opened({ blob: "B", ts: now - (SHORT_MS + 1_000) }), now, true);
    hk("same row without awaitingPrompt, new pairing → greet", rec({ lastEvent: "sessionStart", op: "start", blob: "B", ts: now - (SHORT_MS + 1_000) }), now, true);

    // shouldPendingDoneCheck
    push("shouldPendingDoneCheck provisional donePending → skip", { record: rec({ donePending: true, provisional: true }) }, shouldPendingDoneCheck(rec({ donePending: true, provisional: true })));
    push("shouldPendingDoneCheck real donePending → check", { record: rec({ donePending: true }) }, shouldPendingDoneCheck(rec({ donePending: true })));

    // a done record with donePending closes every other net
    const owed = rec({ lastEvent: "done", op: "done", sentDone: true, donePending: true, transcript: "/tmp/t.jsonl" });
    push("done debt closes the other nets", { record: owed, interruptNow: owed.ts, adapter: "codex", reapNow: owed.ts + 10_000_000, transcriptMtimeMs: null, heartbeatNow: owed.ts + 10_000_000, lastHeartbeat: null, correctedThisSweep: false }, {
      shouldInterruptCheck: shouldInterruptCheck(owed, owed.ts),
      shouldPendingApprovalCheck: shouldPendingApprovalCheck(owed, codexAdapter),
      isClaudeIdleReapEligible: isClaudeIdleReapEligible(owed, owed.ts + 10_000_000, () => undefined),
      shouldHeartbeat: shouldHeartbeat(owed, owed.ts + 10_000_000, undefined, false),
    });

    // shouldRepairTitle
    for (const [name, r] of [
      ["claude title-less → no", rec({ title: "" })],
      ["codex provisional title-less → no", rec({ agent: "codex", provisional: true })],
      ["codex real title-less → yes", rec({ agent: "codex" })],
    ] as const) push(`shouldRepairTitle ${name}`, { record: r, now: 1_000_000 }, shouldRepairTitle(r, 1_000_000));

    // provisionalsCoveredByReal
    const entry = (sessionId: string, over: R) => ({ sessionId, rec: rec(over) });
    const cov = (name: string, entries: ReturnType<typeof entry>[]) =>
      push(`provisionalsCoveredByReal ${name}`, { entries }, provisionalsCoveredByReal(entries));
    cov("claude record and another provisional at the same pid → none", [
      entry("codex-pid-100", { pid: 100, provisional: true, agent: "codex" }),
      entry("real-claude", { pid: 100 }),
      entry("codex-pid-100-dup", { pid: 100, provisional: true, agent: "codex" }),
    ]);
    cov("real codex record at the same pid → covered", [
      entry("codex-pid-100", { pid: 100, provisional: true, agent: "codex" }),
      entry("real-a", { pid: 100, agent: "codex" }),
      entry("codex-pid-200", { pid: 200, provisional: true, agent: "codex" }),
    ]);

    // isRetireEligible
    const rNow = 100_000_000;
    const ret = (name: string, r: SessionRecord) => push(`isRetireEligible ${name}`, { record: r, now: rNow }, isRetireEligible(r, rNow));
    ret("lastEvent done, op absent, at horizon → yes", rec({ lastEvent: "done", ts: rNow - RETIRE_AFTER_MS }));
    ret("lastEvent done, op absent, 1 ms under → no", rec({ lastEvent: "done", ts: rNow - RETIRE_AFTER_MS + 1 }));
    ret("working 10× horizon → no", rec({ lastEvent: "working", op: "update", ts: rNow - RETIRE_AFTER_MS * 10 }));
    ret("needsAttention 10× horizon → no", rec({ lastEvent: "needsAttention", op: "update", prio: 1, ts: rNow - RETIRE_AFTER_MS * 10 }));
    ret("working idle 2 h → no", rec({ lastEvent: "working", op: "update", blob: "WORK", ts: rNow - 7_200_000 }));
    ret("codex provisional done → yes", rec({ agent: "codex", provisional: true, op: "done", lastEvent: "done", ts: rNow - RETIRE_AFTER_MS * 5 }));
    ret("codex retired-owner marker → no", rec({ agent: "codex", op: "done", lastEvent: "done", ts: rNow - RETIRE_AFTER_MS * 5, retiredAt: rNow }));
    ret("claude provisional done → no", rec({ provisional: true, op: "done", lastEvent: "done", ts: rNow - RETIRE_AFTER_MS * 5 }));
    ret("cursor provisional done → no", rec({ agent: "cursor", provisional: true, op: "done", lastEvent: "done", ts: rNow - RETIRE_AFTER_MS * 5 }));

    // shouldInterruptCheck
    const iNow = 2_000_000;
    const irec = (over: R) => rec({ transcript: "/tmp/t.jsonl", lastEvent: "working", ...over });
    for (const [name, r] of [
      ["needsAttention at age 0 → check", irec({ lastEvent: "needsAttention", ts: iNow })],
      ["needsAttention aged 1 h → check", irec({ lastEvent: "needsAttention", ts: iNow - 3_600_000 })],
      ["done → skip", irec({ lastEvent: "done", ts: iNow - 60_000 })],
      ["sessionStart → skip", irec({ lastEvent: "sessionStart", ts: iNow - 60_000 })],
    ] as const) push(`shouldInterruptCheck ${name}`, { record: r, now: iNow }, shouldInterruptCheck(r, iNow));

    // shouldPendingApprovalCheck
    const arec = (over: R) => rec({ transcript: "/tmp/r.jsonl", lastEvent: "working", agent: "codex", ...over });
    for (const [name, r, adapter] of [
      ["codex sessionStart → check", arec({ lastEvent: "sessionStart" }), "codex"],
      ["codex lastEvent done → skip", arec({ lastEvent: "done" }), "codex"],
      ["codex op done → skip", arec({ op: "done" }), "codex"],
      ["claude working (its adapter has a classifier) → check", arec({ agent: undefined }), "claude"],
    ] as const) push(`shouldPendingApprovalCheck ${name}`, { record: r, adapter },
      shouldPendingApprovalCheck(r, adapter === "codex" ? codexAdapter : claudeAdapter));

    // pendingPairingExpired
    const pending = (createdAt?: number) => ({ url: "https://w.test", pairingId: "p", pcSecret: "s", qrSecret: new Uint8Array(16), ...(createdAt !== undefined ? { createdAt } : {}) }) as PendingConfig;
    for (const [name, n, fb] of [
      ["no createdAt, 1 ms before fallback → live", 999, 1000],
      ["no createdAt, at fallback → expired", 1000, 1000],
    ] as const) push(`pendingPairingExpired ${name}`, { pending: { url: "https://w.test", pairingId: "p", pcSecret: "s" }, now: n, fallbackDeadline: fb },
      pendingPairingExpired(pending(), n, fb));

    // postOutcomeForStatus
    for (const status of [200, 204, 400, 401, 404, 409, 410, 429, 500]) push(`postOutcomeForStatus ${status}`, { status }, postOutcomeForStatus(status));

    // planPickerPendingExpired
    const NOW = 9_000_000;
    const verifying = (over: R = {}) => rec({
      agent: "codex", transcript: "/tmp/019fb1fc.jsonl", lastEvent: "working", op: "update", prio: 0, sentDone: false,
      planPickerVerificationPending: true, blob: "WORKING", title: "Validate the live picker", pairingId: "p", ts: NOW - 5_000, ...over,
    });
    const attentionOver: R = { planPickerVerificationPending: undefined, pendingPlanPicker: true, lastEvent: "needsAttention", prio: 1 };
    for (const [name, r] of [
      ["verification marker at TTL → expired", verifying({ planPickerPendingSince: NOW - PLAN_PICKER_PENDING_MAX_MS })],
      ["verification marker 1 ms under TTL → live", verifying({ planPickerPendingSince: NOW - PLAN_PICKER_PENDING_MAX_MS + 1 })],
      ["attention marker at TTL → expired", verifying({ ...attentionOver, planPickerPendingSince: NOW - PLAN_PICKER_PENDING_MAX_MS })],
      ["attention marker 1 ms under TTL → live", verifying({ ...attentionOver, planPickerPendingSince: NOW - PLAN_PICKER_PENDING_MAX_MS + 1 })],
      ["no since, ts at TTL → expired", verifying({ ts: NOW - PLAN_PICKER_PENDING_MAX_MS })],
      ["no marker → never", verifying({ planPickerVerificationPending: undefined, planPickerPendingSince: 0 })],
    ] as const) push(`planPickerPendingExpired ${name}`, { record: r, now: NOW }, planPickerPendingExpired(r, NOW));

    // ── wave 2 (ledger fill): exact boundaries and the branches the B cases cannot pin ──
    reap("claude working quiet exactly 30 min → eligible", rec({ lastEvent: "working", ts: now - REAP_MS }), now);
    reap("claude working 1 ms under 30 min → not", rec({ lastEvent: "working", ts: now - REAP_MS + 1 }), now);
    for (const [name, age] of [["working 19 s → skip", 19_000], ["working exactly 20 s → skip", 20_000], ["working 20 001 ms → check", 20_001]] as const) {
      const r = irec({ lastEvent: "working", ts: iNow - age });
      push(`shouldInterruptCheck ${name}`, { record: r, now: iNow }, shouldInterruptCheck(r, iNow));
    }
    hb("op update quiet exactly 5 min → beat", rec({ op: "update", ts: hbNow - HB_MS }), hbNow, null, false);
    hb("no op field (pre-v2) quiet exactly 5 min → beat", rec({ ts: hbNow - HB_MS }), hbNow, null, false);
    hb("op done quiet exactly 5 min → no beat", rec({ op: "done", ts: hbNow - HB_MS }), hbNow, null, false);

    // A discovered (provisional) row is never attention-state, and an idle one is a posted done no net re-arms.
    const pdisc = { pid: 5150, sessionId: "codex-pid-5150", title: "api-status", label: "api-status" } as DiscoveredSession;
    for (const idle of [false, true]) {
      const r = buildProvisionalRecord({ ...pdisc, idle }, "Mac", "B", { agent: "codex" }, 1_000, "p", idle);
      push(`provisional ${idle ? "idle" : "working"} discovery row gates`, { discovered: { ...pdisc, idle }, machine: "Mac", blob: "B", blobAgentFields: { agent: "codex" }, now: 1_000, pairingId: "p", idle }, {
        record: r,
        isWaitingSession: isWaitingSession(r),
        shouldPendingApprovalCheck: shouldPendingApprovalCheck(r, codexAdapter),
        shouldPlanPickerVerificationCheck: shouldPlanPickerVerificationCheck(r, 1_000),
        shouldIdleProvisionalCheck: shouldIdleProvisionalCheck(r, codexAdapter),
        shouldHeartbeat10MLater: shouldHeartbeat(r, r.ts + 10_000_000, undefined, false),
      });
    }

    // devinTurnRejected (whole seconds; DEVIN_REJECT_SETTLE_S = 3)
    const DNOW = 50_000_000;
    const dv = rec({ agent: "devin", lastEvent: "needsAttention", ts: DNOW - 10_000 });
    const dvr = (name: string, record: SessionRecord, rejectedAtSec: number | null, dbMtimeMs: number) =>
      push(`devinTurnRejected ${name}`, { sessionId: "dv", record, now: DNOW, rejectedAtSec, dbMtimeMs },
        devinTurnRejected("dv", record, DNOW, () => rejectedAtSec ?? undefined, () => dbMtimeMs));
    dvr("rejection after the last event, 5 s old → yes", dv, Math.floor((DNOW - 5_000) / 1000), DNOW - 5_000);
    dvr("rejection exactly 3 s old → yes", dv, Math.floor(DNOW / 1000) - 3, DNOW - 3_000);
    dvr("rejection 1 s old (under the settle) → no", dv, Math.floor((DNOW - 1_000) / 1000), DNOW - 1_000);
    dvr("rejection older than the last event → no", dv, Math.floor((DNOW - 120_000) / 1000), DNOW - 5_000);
    dvr("no rejection → no", dv, null, DNOW - 5_000);
    dvr("sessions.db not written since the last event → no", dv, Math.floor((DNOW - 5_000) / 1000), DNOW - 20_000);
    dvr("working row → yes", rec({ agent: "devin", lastEvent: "working", ts: DNOW - 10_000 }), Math.floor((DNOW - 5_000) / 1000), DNOW - 5_000);
    dvr("done row → no", rec({ agent: "devin", lastEvent: "done", ts: DNOW - 10_000 }), Math.floor((DNOW - 5_000) / 1000), DNOW - 5_000);

    cov("claude provisional and claude real at one pid → none; codex covered", [
      entry("codex-pid-77", { pid: 77, provisional: true, agent: "codex" }),
      entry("real", { pid: 77, agent: "codex" }),
      entry("claude-prov", { pid: 88, provisional: true }),
      entry("claude-real", { pid: 88 }),
    ]);

    // isWaitingSession
    for (const [name, r] of [
      ["needsAttention → waiting", rec({ lastEvent: "needsAttention" })],
      ["pendingPlanPicker only → waiting", rec({ pendingPlanPicker: true })],
      ["prio 1 only → waiting", rec({ prio: 1 })],
      ["working prio 0 → not", rec({ lastEvent: "working", prio: 0 })],
      ["sessionStart → not", rec({ lastEvent: "sessionStart" })],
      ["bare record → not", rec()],
      ["op done prio 1 → not", rec({ op: "done", prio: 1 })],
      ["lastEvent done with pendingPlanPicker → not", rec({ lastEvent: "done", pendingPlanPicker: true })],
    ] as const) push(`isWaitingSession ${name}`, { record: r }, isWaitingSession(r));

    // heartbeatKind: every ownership guard stands the greet down; the waiting clock edge
    const hkFull = (name: string, record: SessionRecord, n: number, lastWaitingBeat: number | null, correctedThisSweep: boolean, pairingIsNew: boolean) =>
      push(`heartbeatKind ${name}`, { record, now: n, lastHeartbeat: null, lastWaitingBeat, correctedThisSweep, pairingIsNew },
        heartbeatKind(record, n, undefined, lastWaitingBeat ?? undefined, correctedThisSweep, pairingIsNew));
    const greetRec = (over: R = {}) => rec({ ts: 1_000_000, lastEvent: "working", op: "update", prio: 0, blob: "B", ...over });
    hkFull("fresh working row, new pairing → greet", greetRec(), 1_001_000, null, false, true);
    hkFull("greet guard: op done → none", greetRec({ op: "done" }), 1_001_000, null, false, true);
    hkFull("greet guard: doneAttempts → none", greetRec({ doneAttempts: 1 }), 1_001_000, null, false, true);
    hkFull("greet guard: a net owns it this sweep → none", greetRec(), 1_001_000, null, true, true);
    hkFull("greet guard: missing ts → none", greetRec({ ts: undefined }), 1_001_000, null, false, true);
    const parked = rec({ ts: 1_000_000 - 10_000, lastEvent: "needsAttention", op: "update", prio: 1, blob: "B" });
    push("heartbeatKind waiting clock constant", {}, { WAITING_HEARTBEAT_AFTER_MS });
    hkFull("waiting 4 999 ms after the pairing's last fast beat → none", parked, 1_000_000 + 4_999, 1_000_000, false, false);
    hkFull("waiting exactly 5 000 ms after the pairing's last fast beat → waiting", parked, 1_000_000 + 5_000, 1_000_000, false, false);

    return JSON.parse(JSON.stringify(rows)) as LedgerRow[];
  },
};
export default family;
