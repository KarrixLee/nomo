// Codex TUI ownership (src/entries/cc-watchdog.ts correlateCodexTuiPid, resolveCodexTuiOwner). Inputs mirror the
// "correctResolvedPlanPicker" describe of src/entries/cc-watchdog.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import type { SessionRecord } from "../../src/core/shared";
import { CODEX_TUI_SESSION_START_SKEW_MS, correlateCodexTuiPid, resolveCodexTuiOwner } from "../../src/entries/cc-watchdog";

type R = Partial<SessionRecord>;
const rec = (over: R = {}): SessionRecord => ({ pid: 4242, machine: "mac", label: "proj", ts: 1_000_000, ...over }) as SessionRecord;
const blockedPlan = (over: R = {}) => rec({
  agent: "codex", transcript: "/tmp/rollout.jsonl", lastEvent: "needsAttention", op: "update", prio: 1, sentDone: false,
  pendingPlanPicker: true, blob: "PENDING-PLAN", title: "Implement the plan", pairingId: "p", ts: 7_999_000, ...over,
});
const ORIGIN = {
  hook_event_name: "UserPromptSubmit", cwd: "/Users/me/project", ppid: 937,
  ppid_command: "/Users/me/.codex/packages/standalone/current/codex app-server --listen unix://",
};
const daemonSession = (over: R = {}) => blockedPlan({ sessionStartedAt: 10_000, origin: ORIGIN, ...over } as R);
const tui = (pid: number, over: R = {}) => rec({ pid, agent: "codex", provisional: true, tuiCwd: "/Users/me/project", tuiStartedAt: 10_005, ...over });

const family: LedgerFamily = {
  source: "src/entries/cc-watchdog.ts (correlateCodexTuiPid, resolveCodexTuiOwner)",
  note: "alivePids = the pids the injected liveness probe answers true for. expected null = undefined (no owner).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const corr = (name: string, record: SessionRecord, candidates: SessionRecord[], alivePids: number[]) => rows.push({
      name: `correlateCodexTuiPid ${name}`, input: { record, candidates, alivePids },
      expected: correlateCodexTuiPid(record, candidates, (p) => alivePids.includes(p)) ?? null,
    });
    corr("one live exact-cwd provisional → its pid", daemonSession(), [tui(5150)], [5150]);
    corr("two qualifying candidates → none", daemonSession(), [tui(5150), tui(5151)], [5150, 5151]);
    corr("other cwd → none", daemonSession(), [tui(5150, { tuiCwd: "/Users/me/other" })], [5150]);
    corr("TUI born skew+1 ms before session → none", daemonSession(), [tui(5150, { tuiStartedAt: 10_000 - CODEX_TUI_SESSION_START_SKEW_MS - 1 })], [5150]);
    corr("TUI born exactly skew before session → its pid", daemonSession(), [tui(5150, { tuiStartedAt: 10_000 - CODEX_TUI_SESSION_START_SKEW_MS })], [5150]);
    corr("TUI born 2001 ms after session → none", daemonSession(), [tui(5150, { tuiStartedAt: 12_001 })], [5150]);
    corr("TUI born 2000 ms after session → its pid", daemonSession(), [tui(5150, { tuiStartedAt: 12_000 })], [5150]);
    corr("dead candidate → none", daemonSession(), [tui(5150)], []);
    corr("non-standalone app-server parent → none", daemonSession({ origin: { ...ORIGIN, ppid_command: "/Applications/ChatGPT.app/codex app-server" } } as R), [tui(5150)], [5150]);
    corr("non-provisional candidate → none", daemonSession(), [tui(5150, { provisional: undefined })], [5150]);
    corr("provisional record itself → none", daemonSession({ provisional: true }), [tui(5150)], [5150]);
    corr("no sessionStartedAt → none", daemonSession({ sessionStartedAt: undefined }), [tui(5150)], [5150]);

    const own = (name: string, record: SessionRecord, candidates: SessionRecord[], alivePids: number[]) => rows.push({
      name: `resolveCodexTuiOwner ${name}`, input: { record, candidates, alivePids },
      expected: resolveCodexTuiOwner(record, candidates, (p) => alivePids.includes(p)) ?? null,
    });
    own("direct codex CLI parent → record pid", blockedPlan({ pid: 5150, origin: { hook_event_name: "Stop", ppid: 5150, ppid_command: "codex", cwd: "/Users/me/project" } } as R), [], [5150]);
    own("codex exec parent → none", blockedPlan({ pid: 5150, origin: { hook_event_name: "Stop", ppid: 5150, ppid_command: "codex exec do-it", cwd: "/Users/me/project" } } as R), [], [5150]);
    own("live cached tuiPid wins", daemonSession({ tuiPid: 5151 }), [], [5151]);
    own("dead cached tuiPid falls through to correlation", daemonSession({ tuiPid: 5151 }), [tui(5150)], [5150]);
    own("live provisional owns itself", rec({ pid: 6000, agent: "codex", provisional: true }), [], [6000]);
    own("unrelated lone TUI (other cwd) → none", daemonSession(), [tui(5150, { tuiCwd: "/Users/me/other" })], [4242, 5150]);
    own("unique correlation → its pid", daemonSession(), [tui(5150)], [4242, 5150]);
    own("non-codex record → none", rec({ tuiPid: 5151 }), [], [5151]);
    return JSON.parse(JSON.stringify(rows)) as LedgerRow[];
  },
};
export default family;
