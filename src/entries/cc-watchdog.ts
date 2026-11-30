// cc-watchdog — the SHARED, AGENT-AGNOSTIC liveness/discovery daemon for the coding-CLI status
// pipeline (the "cc" prefix names that pipeline, NOT Claude specifically — it drives Claude Code AND
// Codex sessions; file/identifier/dist names are FROZEN, so the prefix stays).
//
// ALL per-agent behavior comes from the adapters (../core/adapter): which transcript-interrupt marker
// to scan for, what `agent` field a blob carries, and which live sessions a process-scan can discover
// ahead of the hooks. The daemon itself never branches on `agent === …`.
//
// Two gaps it closes:
//   1. REAP — the hook fires a SessionEnd on a clean exit, but force-closing a terminal kills the
//      agent with no hook at all, so the phone's Live Activity would show that session "working" until
//      the Worker's one-hour staleness eviction. The hook records each session's TUI pid (process.ppid)
//      in ~/.config/cc-status/sessions/; this process checks liveness with kill(pid,0) every few
//      seconds and POSTs an op:end for any dead one.
//   2. DISCOVER — Codex fires NO hook at session OPEN (its SessionStart fires only at the FIRST prompt,
//      openai/codex#15269), so a freshly-opened Codex TUI is invisible to the phone for 30 s+. Each
//      sweep asks every adapter to discover live sessions the hooks can't see yet
//      (adapter.discoverLive) and POSTs a PROVISIONAL row for each — op:start/"working" only when a
//      turn is genuinely in flight, op:done/"done" for an idle REPL at its prompt (the v0.8.4 idle-TUI
//      fix; a hook-less working row would otherwise show "Running" forever) — reconciled away once the
//      real hook fires. Claude implements no discovery (its SessionStart fires at true open).
//
// All corrective/discovery POSTs use the SAME v2 blind envelope + per-pairing headers as the hook.
//
// Contract — identical posture to cc-status.ts: NOTHING on stdout, swallow every error, never linger
// needlessly. Single-instance via ~/.config/cc-status/watchdog.pid. It used to auto-exit the instant
// zero sessions remained; it now lingers IDLE_GRACE_MS between sessions so discovery can surface the
// NEXT freshly-opened Codex TUI instantly instead of waiting for a hook to re-spawn it.
// PORTABLE: no `Bun.*` — file IO via node:fs/promises helpers.

import { lstat, readdir, readFile, unlink } from "node:fs/promises";
import { readFileSync, statSync, unlinkSync } from "node:fs";
import { basename } from "node:path";
import { Bytes, decryptBlob, encryptBlob } from "../core/crypto";
import {
  antigravitySurface, handleReplyCommand, nudgedRecently, readReceipts, receiptOf, replyMessageId, ReplyCommandDeps,
  ReplyCommandResult, sweepStrandedReplies, writeReceipt,
} from "../core/antigravity-inbox";
import { adapterFor, AgentAdapter, allAdapters, antigravityRunStatus, codexAdapter, codexTurnActiveFromTail, CodexPlanPickerEvidence, devinRejectedAt, devinSessionsDb, DiscoveredSession } from "../core/adapter";
import type { AntigravityRunState, LocateTuiReason } from "../core/adapter";
import { antigravityStopRequested } from "../core/antigravity";
import { focusTerminalForPid } from "../core/terminal-focus";
import type { FocusContext, FocusResult } from "../core/terminal-focus";
import { CodexRemoteInputBridge } from "../core/codex-remote-input-bridge";
import type { CodexThreadWaitState } from "../core/codex-remote-input-bridge";
import type { CodexTurnInterruptResult } from "../core/codex-app-server-client";
import { createLanHintPublisher, createLanListener, lanAnswerStore } from "../core/lan-listener";
import type { LanAnswerDelivery, LanAnswerStore, LanCommand, LanListener } from "../core/lan-listener";
import { lanRunningUnderTest } from "../core/lan-wire";
import { courierGate, disabledServices, envMs, hostname, scaled, timeScale } from "../core/test-seams"; // hostname: os.hostname(), or NOMO_TEST_HOSTNAME
import { stateHoldLive } from "../core/session-state";
import { resolveOnRelay } from "../core/codex-remote-input";
import { CODEX_PROXY_STDOUT_ENDED } from "../core/codex-proxy-transport";
import type { CodexAppServerSocketState, DecisionHold, PlanPickerTraceDecision } from "../core/shared";
import {
  AgentKind, AgentKindWire, agentKindOf, appendCodexBridgeMarker, appendFittedPlanAndDebug, atomicWrite, CC_DIR, CCOp, CCStatus, codexAppServerSocketAvailable, codexAppServerSocketState, Config, completePendingPairing, DECISION_HOLD_SUFFIX, decisionHoldFileName, formatPlanPickerDebug, formatWatchdogPidfile,
  startCodexAppServerDaemon,
  forgetDevinGrants, GONE_STRIKE_LIMIT, isFreeMode, lanBlockedByFreeMode, loadConfig, applyTierFromResponse, loadPendingConfig, localApprovalsState,
  PAIR_HTML_FILE, PairPollResult, parseWatchdogPidfile, PendingConfig, pidAlive, PLUGIN_VERSION, readDecisionHoldAt, readPrefix, readWatchdogPidfile, readSuffix, recordGoneStrike, removeRevokedConfig,
  resetGoneStrikes, resolveGitDir, scrubTraceCommandLines, SessionRecord, sessionBranch, sidField, SESSIONS_DIR, traceSession, tracePlanPickerDecision, watchdogBuildDiffers,
  carriedSessionKeys, recordVersionField, watchdogBuildStamp, watchdogHolderIsLive, WatchdogIdentityDeps, WATCHDOG_PID_PATH, watchdogVersionOutranks, writeInterruptFlagAt,
} from "../core/shared";
import { rememberBounded } from "../core/bounded-set";
import { startActivityLoop } from "../core/activity";
import { startPresenceLoop } from "../core/presence";
import { createCourier } from "../core/courier";
import { sessionFrameFiles } from "../core/outbox";
import type { Courier } from "../core/courier";

// The transcript-tail interrupt PARSERS live in the agent adapters now (the two detections are
// structurally different). Re-export them so existing importers/tests that reference "./cc-watchdog"
// keep resolving lastTurnLine / hasInterruptMarker / codexLastTurnEvent.
export { claudeTailPendingApproval, codexLastTurnEvent, codexTailPendingApproval, hasInterruptMarker, lastTurnLine } from "../core/adapter";

/** Poll cadence. Short enough that a closed terminal clears in seconds; cheap enough that an
 *  idle-but-nonempty sessions dir costs almost nothing per tick. NOMO_POLL_MS shortens it for the
 *  behaviour suite (test-seams.ts); unset, it is 5000. */
export const POLL_MS = envMs("NOMO_POLL_MS", 5000);
/** The QR's pending-pairing lifetime — matches the worker's 10-minute pending KV TTL. Past this, a
 *  still-pending config can never complete, so the self-heal must stop (else an unreachable worker +
 *  a lingering pending config = this detached process polling every 5 s until the machine reboots). */
export const PAIRING_TTL_MS = 600_000;
/** A session file older than this is abandoned — its POST has been retried and kept failing, or
 *  the machine slept through the death. Delete it without POSTing, which caps retries so a
 *  permanently-failing POST can't loop forever. Matches the server's own plausibility window. */
const SESSION_STALE_MS = 86_400_000; // 24h
/** How long the daemon lingers with ZERO session records before exiting. It used to quit the instant
 *  the sessions dir emptied (the hook re-spawns it on the next event). But discovery must keep running
 *  BETWEEN sessions so a freshly-opened Codex TUI is surfaced the moment it appears — not only after a
 *  hook happens to re-spawn us. 30 min sits well above a short gap between turns/sessions yet still lets
 *  a truly idle machine's detached poller retire instead of polling forever. */
export const IDLE_GRACE_MS = envMs("NOMO_IDLE_GRACE_MS", 1_800_000); // 30 min; NOMO_IDLE_GRACE_MS is a test seam
/** `cc-watchdog --sweep-once` (plan §6.3): run one loop iteration, drain the outbox, exit 0. For the
 *  behaviour suite and for a person debugging by hand; a normal spawn never passes it. */
const SWEEP_ONCE = process.argv.includes("--sweep-once");

// --- PID-gated staleness heartbeat ----------------------------------------------------------
//
// Three HEALTHY situations fire zero Claude Code hooks for long stretches: a subagent/Task tool
// call running 30+ min (one PreToolUse at its start, then silence), a long tool-less generation,
// and waiting on the user's permission answer. The island's server-side stale-date (600 s) is
// re-armed only by an inbound push, and a push only happens on an inbound event — so a genuinely-
// alive-but-silent session would show "Disconnected?" and eventually be evicted. This heartbeat
// closes that gap from the ONE side that knows the process is alive: the PID check. It re-sends the
// session's LAST blob verbatim (under its last op/prio), so a heartbeat never flips the state.

/** How long a session must go event-quiet before the watchdog heartbeats it. WHY 5 min: it sits
 *  far above a normally-active session's ≤15 s hook cadence (so we never heartbeat a session the
 *  hooks are already keeping fresh) yet well inside the island's 600 s stale-date — two heartbeats
 *  land before it would evict. It doubles as the per-session throttle window. */
const HEARTBEAT_AFTER_MS = 300_000; // 5 min

/** Per-session last-heartbeat epoch-ms (in-memory; see the original design note — a heartbeat-eligible
 *  session is by definition alive, so the process persists across the sweeps that could heartbeat it,
 *  and the throttle never needs to survive a restart). */
const heartbeatAt = new Map<string, number>();

// --- Corrective-done retry bound (memory-backed, so a failing DISK can't unbound it) -----------
//
// The three corrective-done nets (interrupt / idle-Claude reap / undelivered-done) bound their retries
// with `record.doneAttempts`, which is PERSISTED inside a try/catch: if the record rewrite itself keeps
// failing (full disk, read-only home, a clobbered sessions dir), the counter never advances and the net
// re-POSTs a doomed done every 5 s FOREVER — the exact "cap retries so a permanently-failing POST can't
// spin" discipline the persisted counter was meant to enforce. This in-memory mirror (same shape as
// heartbeatAt) is consulted ALONGSIDE the persisted value — the bound is max(disk, memory) — so it holds
// regardless of disk state. Cleared whenever a net settles/clears the counter or the record goes away.

/** Per-session corrective-done attempt count for THIS watchdog process. */
const doneAttemptsMem = new Map<string, number>();

/** The attempt count a net must bound against: the higher of the persisted counter and this process's
 *  in-memory mirror, so a record rewrite that never lands can't reset the bound to zero every sweep. */
export function effectiveDoneAttempts(record: SessionRecord, sessionId: string): number {
  const persisted = typeof record.doneAttempts === "number" && Number.isFinite(record.doneAttempts) ? record.doneAttempts : 0;
  return Math.max(persisted, doneAttemptsMem.get(sessionId) ?? 0);
}

/** Remember this session's new attempt count (called with the value just persisted, so memory and disk
 *  agree when the write lands and memory WINS when it doesn't). */
export function noteDoneAttempt(sessionId: string, attempts: number): void {
  doneAttemptsMem.set(sessionId, attempts);
}

/** Drop a session's in-memory attempt count — on a delivered/settled corrective (the persisted counter
 *  is cleared in the same breath) or when the record is removed. */
export function clearDoneAttempts(sessionId: string): void {
  doneAttemptsMem.delete(sessionId);
}

/** Test-only reset of the module-global retry memory (mirrors what a fresh daemon starts with). */
export function resetDoneAttemptMemory(): void {
  doneAttemptsMem.clear();
}

// --- Stale-snapshot guard (never write back a record the world moved past) ---------------------
//
// Every net receives the record SNAPSHOT the sweep read at the top of its iteration, then awaits a POST
// (up to 2 s) before rewriting the file. A real hook can land in that window — a user prompt flipping the
// session to `working`, a Stop, a SessionEnd delete — and a blind `{...snapshot, …}` rewrite would
// RESURRECT the pre-POST state, stamping a live session back to `done` and silencing every self-heal net
// that gates itself off on a done record. hook.ts's markDoneDelivered already documents the rule for the
// other side of this race: RE-READ immediately before writing and clear only the marker. These helpers
// are that rule, made pure and testable.

/** Read a session record straight from disk, or null when absent/unreadable/corrupt. */
async function readRecordAt(path: string): Promise<SessionRecord | null> {
  try {
    return JSON.parse(await readFile(path, "utf8")) as SessionRecord;
  } catch {
    return null;
  }
}

/** Has the on-disk record MOVED since the snapshot the sweep read? Keyed on the three fields a real
 *  hook always rewrites: the event clock and the two state fields. Pure. */
export function recordMovedSince(snapshot: SessionRecord, fresh: SessionRecord): boolean {
  return fresh.ts !== snapshot.ts || fresh.lastEvent !== snapshot.lastEvent || fresh.op !== snapshot.op;
}

/** Is this record in a terminal done state? (The state every corrective-done net pins.) */
function isDoneState(record: SessionRecord): boolean {
  return record.op === "done" || record.lastEvent === "done";
}

/** What correctPendingDone should WRITE after a delivered (or capped) done, given the freshly re-read
 *  record. Pure — the whole stale-snapshot matrix is unit-testable:
 *   - re-read unavailable (null: absent/unreadable) → the `settled` snapshot rewrite, i.e. EXACTLY the
 *     pre-guard behavior. The guard can only ever REDUCE clobber, never add a new failure mode.
 *   - unchanged → `settled` (pin the terminal done + drop the debt, as before).
 *   - moved and no longer done (a user prompt landed mid-POST) → null: write NOTHING. Stamping the
 *     snapshot back would flip a live `working` session to `done` and self-silence every net.
 *   - moved but still done → clear ONLY the debt marker on the FRESH record (never the snapshot), and
 *     only when it still carries one. */
export function pendingDoneSettleWrite(
  snapshot: SessionRecord, fresh: SessionRecord | null, settled: SessionRecord,
): SessionRecord | null {
  if (fresh === null) return settled;
  if (!recordMovedSince(snapshot, fresh)) return settled;
  if (!isDoneState(fresh)) return null;
  if (fresh.donePending !== true) return null;
  return { ...fresh, donePending: undefined, doneAttempts: undefined };
}

/** What correctPendingDone should WRITE after a transiently-FAILED re-POST: the bumped retry counter,
 *  applied to whichever record is current. Same stale-snapshot rules as pendingDoneSettleWrite — a
 *  session that moved on to `working` gets nothing written (the in-memory mirror still bounds the
 *  retry). Pure. */
export function pendingDoneRetryWrite(
  snapshot: SessionRecord, fresh: SessionRecord | null, attempts: number,
): SessionRecord | null {
  if (fresh === null) return { ...snapshot, doneAttempts: attempts };
  if (!recordMovedSince(snapshot, fresh)) return { ...fresh, doneAttempts: attempts };
  if (!isDoneState(fresh)) return null;
  return { ...fresh, doneAttempts: attempts };
}

export type SessionVerdict = "keep" | "end" | "stale" | "delete";

/** Pure per-file decision. `end` → the process is gone: POST an op:end, then delete. `stale` → a VALID
 *  record aged past the 24 h cap: POST a best-effort terminal end (so the phone row resolves instead of
 *  silently vanishing), then delete regardless. `delete` → malformed / un-ageable (no pid, no ts): just
 *  remove it, nothing to POST. `keep` → still alive: leave it for next sweep. Staleness is checked before
 *  liveness so an abandoned file is always retired. Liveness is an injected predicate, so this stays pure
 *  and testable without touching real processes. */
export function classifySession(record: SessionRecord | null, now: number, isAlive: (pid: number) => boolean): SessionVerdict {
  if (!record || typeof record.pid !== "number" || !Number.isFinite(record.pid)) return "delete";
  if (typeof record.ts !== "number") return "delete"; // no timestamp → can't age it → nothing to POST
  // A retired Codex marker is not a session and must never age into another op:end. It exists solely
  // to reserve the exact interactive owner from discovery; keep it while that TUI lives, then quietly
  // delete it. A real hook rebuilds the record whole and drops retiredAt, reviving normally.
  if (record.agent === "codex" && typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) {
    if (typeof record.tuiPid !== "number" || !Number.isFinite(record.tuiPid)) return "delete";
    return isAlive(record.tuiPid) ? "keep" : "delete";
  }
  if (now - record.ts > SESSION_STALE_MS) return "stale"; // abandoned (24 h): POST a terminal end, then delete
  // An `agy` CLI conversation outlives its process: a phone reply resumes it headless
  // (core/antigravity-inbox.ts). Kept as a done row until the idle-done RETIRE net retires it. A row
  // whose agy died mid-turn (a headless auto-deny exits with no Stop) is kept TOO — the idle reap
  // settles it done (antigravityOwnerGone) — never ended: an op:end deletes the record, and with it
  // every message queued for the conversation (sweepStrandedReplies needs the record to resume).
  if (record.agent === "antigravity" && antigravitySurface(record.transcript) === "cli") return "keep";
  // A precision-correlated Codex TUI owns the session. Its app-server pid can live for the lifetime of
  // the app and is no evidence that this particular terminal still exists.
  const ownerPid = record.agent === "codex" && typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid)
    ? record.tuiPid : record.pid;
  return isAlive(ownerPid) ? "keep" : "end";
}

/** Retirement-grade Codex ownership. The general focus locator may use a lone machine-wide TUI or cwd
 * match as a convenience; neither alone is enough to suppress discovery or declare a working row idle.
 * Accept direct pid/sentinel ownership, or the strict cwd + process/session-birth correlation below. */
async function locateCodexOwnedTui(sessionId: string, record: SessionRecord): Promise<number | undefined> {
  // First spend the same exact evidence the LAN parity path persists: direct hook/discovery ownership,
  // a cached correlation, or the strict daemon↔provisional cwd/start join.
  const resolved = resolveCodexTuiOwner(record, await readAllRecords(), pidAlive);
  if (resolved !== undefined) return resolved;
  const locate = adapterFor("codex").locateTuiPid;
  if (!locate) return undefined;
  let reason: LocateTuiReason | undefined;
  const pid = await locate({ sessionId, record }, { note: (value) => { reason = value; } });
  return reason === "record-pid" || reason === "sentinel-pid" ? pid : undefined;
}

/** The session's cached true start (epoch ms) as an envelope fragment, or nothing when unknown — so
 *  every watchdog POST carries `startedAt` exactly like the hook's, and the worker keeps timing the
 *  island from the real session birth. Omitted for a pre-fix record with no cached start. */
function startedAtField(record: SessionRecord): { startedAt?: number } {
  return typeof record.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt)
    ? { startedAt: record.sessionStartedAt } : {};
}

/** The clear `attentionKind` for an envelope that RE-SENDS the record's current op/prio (the heartbeat
 *  and the title-repair/reseal rebuild) — the same discriminator the hook POSTed for this episode and
 *  cached on the record (NOM-223). Without it a re-sent Codex question is an UNMARKED prio:1 update,
 *  which the worker's decision-repost guard drops whenever the session's last approval was answered.
 *  Gated like lanFrameContent: only on a live update/prio:1 frame, so a marker a `...record` spread
 *  carried into a done/working record never rides. `held` withholds it while a remote-approval hold is
 *  live: that hold's card is the truth, and an answer the relay has not settled yet must stay guarded
 *  — a marked frame would bypass the guard and re-present the answered question. */
function attentionKindField(record: SessionRecord, held = false): { attentionKind?: "userInput" } {
  return !held && (record.op ?? "update") === "update" && record.prio === 1 && record.attentionKind === "userInput"
    ? { attentionKind: "userInput" } : {};
}

/** The reap envelope for a dead-pid session: a v2 op:end with NO blob. The worker reuses the last
 *  stored blob for the final frame, so nothing here needs machine/label/title. Carries the record's
 *  cached start when known (`record` omitted at the pure-reap call sites that have no record). The
 *  optional `at` (epoch SECONDS) rides the clear wire envelope for the idle-done RETIRE path, which
 *  passes the FROZEN real-last-event time (record.ts/1000, consistent with 5aa1214's frozen blob `at`)
 *  so the end frame ages by real activity rather than the retirement clock; OMITTED (byte-identical to
 *  before) for the dead-pid / stale / reconcile callers that pass no `at`. */
export function buildEndEnvelope(sessionId: string, now: number, record?: SessionRecord, at?: number): object {
  return {
    v: 2, sessionId, op: "end", prio: 0, ts: now,
    ...(record ? startedAtField(record) : {}),
    ...(typeof at === "number" && Number.isFinite(at) ? { at } : {}),
  };
}

/** The plan a REBUILT blob should restate: the record's parked copy for an agent whose plan is
 *  ambient session state (OpenCode's live todo list), and nothing at all for everyone else.
 *
 *  Per-agent behaviour comes from the adapter, never an inline `agent === …` branch in this daemon —
 *  the same rule `blobAgentFields` follows. Claude's and Codex's `planFull` is a one-shot ExitPlanMode
 *  / update_plan proposal owned by ONE attention episode (only buildNeedsAttentionEnvelope passes a
 *  plan, and it is handed one explicitly), so they keep the `undefined` these builders always passed
 *  and their frames stay byte-identical. */
function ambientPlan(agent: AgentKindWire, record: SessionRecord): string | undefined {
  return adapterFor(agent).ambientPlan ? record.planFull : undefined;
}

/** The interrupt-corrective envelope: a v2 op:done carrying a freshly-encrypted blob with status
 *  "done" and the record's machine/label (coerced to "" if a corrupt record dropped them). title is
 *  the record's cached last non-empty title (the hook stamps it on every emit) — the watchdog has no
 *  fresh transcript to scan, and re-pushing title:"" made the phone regress to the folder-name label;
 *  "" only when no title was ever resolved. `agent`
 *  (defaulted to claude so the existing call sites/tests are byte-identical) restamps the blob's
 *  optional `agent:"codex"` key so a corrective done matches what the hook would have sent. The
 *  record's cached `turnStartedAt` (epoch seconds, stamped by the turn's UserPromptSubmit) is
 *  likewise restamped into the rebuilt blob — omitted when unknown — so the island's frozen
 *  "done in Xm" keeps measuring the TURN, exactly as a hook-built done blob would. */
export async function buildDoneEnvelope(sessionId: string, record: SessionRecord, now: number, e2eKey: Bytes, agent: AgentKindWire = "claude", at?: number, dbg?: string): Promise<object> {
  // The folder's LIVE branch, re-READ (not restamped like the keys above): the paths it reads are
  // pinned on the record, but HEAD is current state — a `git checkout` since the last hook must reach
  // the phone. Omitted when the record predates the pin or the folder is not a repo.
  const branch = sessionBranch(record);
  const base = {
    status: "done",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    // Per-agent blob identity comes from the adapter (no inline `agent === …` branch in the daemon).
    ...adapterFor(agent).blobAgentFields,
    ...(typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {}),
    // The record's cached model id (v0.8.5, cached like title) — restamped so the rebuilt blob keeps
    // the phone's model badge; OMITTED when the record has none (the app then hides the badge).
    ...(typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {}),
    // `at` (epoch SECONDS, the phone's honest sort/age key — see hook.ts buildBlob), appended LAST.
    // Interrupt/idle-provisional correctives pass the OBSERVED now (the done happened just now); the
    // idle-CLAUDE reap passes a FROZEN record.ts so a session idle for hours ages out immediately
    // instead of looking freshly finished. OMITTED when the caller has no honest time.
    ...(typeof at === "number" && Number.isFinite(at) ? { at } : {}),
    // The record's PINNED folder key — the phone's grouping identity for this session (hook.ts
    // buildBlob puts it in exactly this slot). Restamped rather than re-derived: this daemon has no
    // cwd to derive from, and a corrective that dropped the key would move a live row onto a second
    // card for the same folder. OMITTED when the record has none (a pre-key session).
    ...(typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {}),
    ...(branch ? { branch } : {}),
    ...sidField(sessionId),
    ...recordVersionField(record),
    // OpenCode 2.x's append-last keys, kept from the record's own blob (pickCarriedKeys).
    ...(await carriedSessionKeys(record, e2eKey, "done")),
    // Antigravity's append-last `surface` (hook.ts extraFields): without it the phone cannot tell a
    // watchdog-settled idle `agy` CLI row is resumable. Only an Antigravity transcript path yields one.
    ...(antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}),
  };
  const debug = appendCodexBridgeMarker(
    agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "done", classifier: "done", marker: "0", by: "wd" }) : undefined,
    codexBridgeIsDown(),
  );
  // The record's parked plan, restated ONLY for an agent whose plan is ambient session state (see
  // AgentAdapter.ambientPlan — OpenCode's live todo list). Claude/Codex plans are one-shot proposals
  // tied to an attention episode, so their correctives keep passing the `undefined` they always have
  // and stay byte-identical.
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, ambientPlan(agent, record), debug));
  return { v: 2, sessionId, op: "done", prio: 0, ts: now, blob, ...startedAtField(record) };
}

/** The pending-approval corrective envelope: a v2 op:update / prio 1 carrying a freshly-encrypted blob
 *  with status "needsAttention" — the SAME op/prio/status a real PermissionRequest hook would send (see
 *  hook.ts planOp: PermissionRequest → {op:update, prio:1, status:needsAttention}). title is the
 *  record's cached last non-empty title (see buildDoneEnvelope — a rebuilt title:"" regressed the
 *  phone to the folder-name label), machine/
 *  label come from the record (coerced to "" if a corrupt record dropped them), `agent` restamps the
 *  blob's optional agent:"codex" via the adapter seam, and the record's cached `turnStartedAt` is
 *  restamped so the island timer keeps measuring the same turn — exactly as buildDoneEnvelope does.
 *  A recovered Codex request_user_input additionally carries clear `attentionKind:"userInput"`; plain
 *  permission approvals omit it so the server can end an older decision episode without cross-talk. */
export async function buildNeedsAttentionEnvelope(
  sessionId: string, record: SessionRecord, now: number, e2eKey: Bytes,
  agent: AgentKindWire = "claude", at?: number, detail?: string, attentionKind?: "userInput", proposedPlan?: string,
  dbg?: string,
): Promise<object> {
  // Re-read live, exactly as buildDoneEnvelope does (see there).
  const branch = sessionBranch(record);
  const base = {
    status: "needsAttention",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    // A dropped Codex request_user_input hook is recoverable from its persisted function-call
    // arguments; carry the same encrypted first-question preview the direct PreToolUse path sends.
    // Placed AFTER `label` so this producer's key order matches hook.ts buildBlob's byte shape — two
    // producers of the same needsAttention frame must not emit divergent orders.
    ...(typeof detail === "string" && detail.length > 0 ? { detail } : {}),
    // Per-agent blob identity comes from the adapter (no inline `agent === …` branch in the daemon).
    ...adapterFor(agent).blobAgentFields,
    ...(typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {}),
    // The record's cached model id, restamped exactly as buildDoneEnvelope does (omitted when absent).
    ...(typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {}),
    // `at` (epoch SECONDS) remains after model, then the record's pinned `folderKey` — the same slot
    // buildDoneEnvelope/hook.ts buildBlob use, restamped for the same reason (see there). The optional
    // Plan-picker `plan` is appended LAST below, preserving the existing order and omitted for
    // ordinary permissions/questions.
    ...(typeof at === "number" && Number.isFinite(at) ? { at } : {}),
    ...(typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {}),
    ...(branch ? { branch } : {}),
    ...sidField(sessionId),
    ...recordVersionField(record),
    // OpenCode 2.x's append-last keys, kept from the record's own blob (pickCarriedKeys).
    ...(await carriedSessionKeys(record, e2eKey, "needsAttention")),
    // Antigravity's append-last `surface` (hook.ts extraFields): without it the phone cannot tell a
    // watchdog-settled idle `agy` CLI row is resumable. Only an Antigravity transcript path yields one.
    ...(antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}),
  };
  const debug = appendCodexBridgeMarker(
    agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "attention", classifier: "pending", marker: "0", by: "wd" }) : undefined,
    codexBridgeIsDown(),
  );
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, proposedPlan, debug));
  return {
    v: 2, sessionId, op: "update", prio: 1, ts: now,
    // Clear and optional: only a recovered Codex request_user_input gets this discriminator. Ordinary
    // permission correctives (and every Claude event) retain the legacy envelope byte shape.
    ...(agent === "codex" && attentionKind === "userInput" ? { attentionKind } : {}),
    blob,
    ...startedAtField(record),
  };
}

/** A plan-picker answer is real user progress, so its watchdog corrective is a fresh working update
 *  (not a verbatim heartbeat). It intentionally carries no attentionKind: op:update/prio:0 closes the
 *  attention episode and returns the session to its ordinary in-flight state. */
export async function buildWorkingEnvelope(
  sessionId: string, record: SessionRecord, now: number, e2eKey: Bytes, agent: AgentKindWire = "claude", dbg?: string,
): Promise<Record<string, unknown>> {
  // Re-read live, exactly as buildDoneEnvelope does (see there).
  const branch = sessionBranch(record);
  const base = {
    status: "working",
    title: typeof record.title === "string" ? record.title : "",
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...(typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {}),
    ...(typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {}),
    at: Math.floor(now / 1000),
    // The record's pinned folder key, in the same slot as buildDoneEnvelope's (see there).
    ...(typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {}),
    ...(branch ? { branch } : {}),
    ...sidField(sessionId),
    ...recordVersionField(record),
    // OpenCode 2.x's append-last keys, kept from the record's own blob (pickCarriedKeys).
    ...(await carriedSessionKeys(record, e2eKey, "working")),
    // Antigravity's append-last `surface` (hook.ts extraFields): without it the phone cannot tell a
    // watchdog-settled idle `agy` CLI row is resumable. Only an Antigravity transcript path yields one.
    ...(antigravitySurface(record.transcript) ? { surface: antigravitySurface(record.transcript) } : {}),
  };
  const debug = appendCodexBridgeMarker(
    agent === "codex" ? dbg ?? formatPlanPickerDebug({ event: "working", classifier: "resolved", marker: "0", by: "wd" }) : undefined,
    codexBridgeIsDown(),
  );
  // The record's parked plan for an ambient-plan agent only — see buildDoneEnvelope's note.
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, ambientPlan(agent, record), debug));
  return { v: 2, sessionId, op: "update", prio: 0, ts: now, blob, ...startedAtField(record) };
}

/** Side-effect seams for resolving a hookless completed-turn wait. */
export interface PlanPickerResolutionDeps {
  state?: () => Promise<"pending" | "incomplete" | "resolved" | "none" | "exited" | "unknown">;
  threadWaitState?: () => Promise<CodexThreadWaitState>;
  post?: (body: object) => Promise<PostOutcome>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  readRecord?: (path: string) => Promise<SessionRecord | null>;
  now?: () => number;
  trace?: (decision: PlanPickerTraceDecision) => void;
  /** Sweep-only snapshot of real-TTY provisional rows. Unit callers omit it, keeping pure tests away
   *  from the user's live sessions dir. Missing/ambiguous evidence means no stamp and TTL fallback. */
  tuiCandidates?: () => Promise<SessionRecord[]>;
  pidAlive?: (pid: number) => boolean;
}

type PlanPickerCorrection = "corrected" | "pending" | "uncorrected" | "revoked";

function markerAge(record: SessionRecord, now: number): string {
  const since = typeof record.planPickerPendingSince === "number" && Number.isFinite(record.planPickerPendingSince)
    ? record.planPickerPendingSince : record.ts;
  return typeof since === "number" && Number.isFinite(since)
    ? `${Math.max(0, Math.floor((now - since) / 60_000))}m` : "-";
}

function tracePicker(
  sessionId: string,
  deps: { trace?: (decision: PlanPickerTraceDecision) => void },
  decision: PlanPickerTraceDecision,
): void {
  if (deps.trace) {
    deps.trace(decision);
    return;
  }
  // Pure unit calls run inside `bun test` with production HOME still visible; never pollute the user's
  // live trace. Spawned hook/watchdog entry tests have their own argv + isolated HOME and still trace.
  if (process.argv.some((arg) => arg === "test" || arg.endsWith(".test.ts"))) return;
  tracePlanPickerDecision(sessionId, decision);
}

/** Persist the terminal state before posting it. This makes a watchdog replacement between disk and
 *  wire harmless: `donePending` retries a missed POST, while a delivered POST can never leave the
 *  local record frozen at the older working/attention state. */
async function settlePendingPlanPickerDone(
  config: Config, path: string, sessionId: string, snapshot: SessionRecord, now: number,
  deps: Pick<PlanPickerResolutionDeps, "post" | "writeRecord" | "readRecord" | "trace">,
  cause: "settle" | "exit" = "settle",
): Promise<PlanPickerCorrection> {
  const readCurrent = deps.readRecord ?? readRecordAt;
  const writeRecord = deps.writeRecord
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const fresh = await readCurrent(path);
  if (!fresh || recordMovedSince(snapshot, fresh) || fresh.turnId !== snapshot.turnId ||
      fresh.pendingPlanPicker !== snapshot.pendingPlanPicker ||
      fresh.planPickerVerificationPending !== snapshot.planPickerVerificationPending) {
    tracePicker(sessionId, deps, {
      source: "watchdog", classifier: "settle-stale", marker: "kept", settle: "blocked",
    });
    return "uncorrected";
  }
  const at = typeof snapshot.ts === "number" && Number.isFinite(snapshot.ts)
    ? Math.floor(snapshot.ts / 1000) : undefined;
  const ttlFired = planPickerPendingExpired(snapshot, now);
  const dbg = formatPlanPickerDebug({
    event: cause === "exit" ? "exit" : ttlFired ? "ttl" : "settle", classifier: "done", marker: "s",
    ttl: ttlFired ? "fire" : markerAge(snapshot, now), by: "wd",
  });
  const envelope = await buildDoneEnvelope(sessionId, snapshot, now, config.e2eKey, "codex", at, dbg) as Record<string, unknown>;
  const next: SessionRecord = {
    ...fresh,
    // TWO CLOCKS, DELIBERATELY SPLIT.
    //  - DISPLAY clock: the blob's `at` above is FROZEN at snapshot.ts (the original event time) and is
    //    computed BEFORE this write, so the phone keeps showing the honest activity age of the turn that
    //    actually ended — the re-stamp below can never reach it.
    //  - RETENTION clock: record.ts is what isRetireEligible ages, so it must restart HERE. Before this,
    //    a picker settled by the hard TTL (PLAN_PICKER_PENDING_MAX_MS, 1 h) inherited a ts that was already
    //    1 h old, and RETIRE_AFTER_MS was the SAME 1 h — so the settled done was BORN retire-eligible and
    //    the very next sweep (~47 s later in the field incident) posted a blob-less op:end that hard-deleted
    //    the row worker-side. The done lived seconds instead of its intended hour.
    ts: now,
    lastEvent: "done",
    sentDone: true,
    donePending: true,
    op: "done",
    prio: 0,
    blob: envelope.blob as string,
    pairingId: config.pairingId,
    pendingPlanPicker: undefined,
    planPickerVerificationPending: undefined,
    planPickerPendingSince: undefined,
    planPickerSettled: true,
    doneAttempts: undefined,
    dbg,
  };
  await writeRecord(path, next);
  let outcome: PostOutcome;
  try {
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    outcome = await postWatchdogDone(
      config, sessionId, snapshot, envelope, deps.post ?? ((body: object, detail?: PostDetail) => postEvent(config, body, { detail })),
    );
  } catch {
    tracePicker(sessionId, deps, {
      source: "watchdog", classifier: cause === "exit" ? "tui-exit" : "done", marker: "settled", ttlFired,
      settle: "done", correctionPosted: false, doneBy: "watchdog",
    });
    return "pending"; // disk already owns this terminal transition; donePending retries it
  }
  tracePicker(sessionId, deps, {
    source: "watchdog", classifier: cause === "exit" ? "tui-exit" : "done", marker: "settled", ttlFired,
    settle: "done", correctionPosted: outcome === "delivered", doneBy: "watchdog",
  });
  if (outcome === "revoked") return "revoked";
  if (outcome !== "delivered") return "pending";
  // Clear only our own delivery debt. A prompt that raced the POST owns its newer record.
  try {
    const after = await readCurrent(path);
    if (after?.donePending === true && after.blob === next.blob && after.op === "done") {
      await writeRecord(path, { ...after, donePending: undefined });
    }
  } catch { /* a redundant next-sweep POST is safe */ }
  return "corrected";
}

/** Maximum permitted distance between the real-TTY process birth and rollout/session birth. The
 * pair normally lands within seconds. A resume, an old idle TUI, missing ps data, or two nearby TUIs
 * deliberately fails correlation and leaves the hard TTL as the only terminal backstop. */
export const CODEX_TUI_SESSION_START_SKEW_MS = 30_000;
const CODEX_TUI_SESSION_START_FUTURE_SLOP_MS = 2_000;

/** Precision-biased daemon-session → real-TTY correlation. All evidence is mandatory: this must be a
 * standalone-daemon hook record, both sides need an exact cwd and finite birth time, the birth times
 * must be close, the candidate must still be alive, and exactly ONE candidate may qualify. */
export function correlateCodexTuiPid(
  record: SessionRecord, candidates: SessionRecord[], alive: (pid: number) => boolean = pidAlive,
): number | undefined {
  if (record.agent !== "codex" || record.provisional === true) return undefined;
  const cwd = record.origin?.cwd;
  const owner = record.origin?.ppid_command;
  const startedAt = record.sessionStartedAt;
  if (typeof cwd !== "string" || cwd.length === 0 ||
      typeof owner !== "string" || !owner.includes("/standalone/") || !/(?:^|\/)codex app-server(?:\s|$)/.test(owner) ||
      typeof startedAt !== "number" || !Number.isFinite(startedAt)) return undefined;
  const matches = candidates.filter((candidate) =>
    candidate.provisional === true && candidate.agent === "codex" &&
    candidate.tuiCwd === cwd &&
    typeof candidate.pid === "number" && Number.isFinite(candidate.pid) &&
    typeof candidate.tuiStartedAt === "number" && Number.isFinite(candidate.tuiStartedAt) &&
    startedAt - candidate.tuiStartedAt >= -CODEX_TUI_SESSION_START_FUTURE_SLOP_MS &&
    startedAt - candidate.tuiStartedAt <= CODEX_TUI_SESSION_START_SKEW_MS &&
    alive(candidate.pid));
  return matches.length === 1 ? matches[0].pid : undefined;
}

/** Resolve only retirement-grade Codex ownership. Cached precision correlation wins; provisional rows
 * and direct CLI hook parents own themselves. Daemon-fronted records must pass the strict cwd + process/
 * session-birth join above, so a headless app-server job cannot borrow an unrelated lone TUI. */
export function resolveCodexTuiOwner(
  record: SessionRecord, candidates: SessionRecord[], alive: (pid: number) => boolean = pidAlive,
): number | undefined {
  if (record.agent !== "codex") return undefined;
  if (typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid) && alive(record.tuiPid)) {
    return record.tuiPid;
  }
  if (record.provisional === true && typeof record.pid === "number" && Number.isFinite(record.pid) && alive(record.pid)) {
    return record.pid;
  }
  const command = record.origin?.ppid_command;
  if (typeof command === "string") {
    const tokens = command.trim().split(/\s+/);
    if (basename(tokens[0] ?? "") === "codex" && tokens[1] !== "app-server" &&
        !tokens.slice(1).includes("exec") && typeof record.pid === "number" && alive(record.pid)) {
      return record.pid;
    }
  }
  return correlateCodexTuiPid(record, candidates, alive);
}

/** Clear ONLY a needsAttention episode that the Stop/notify path explicitly marked as a Plan picker,
 * and ONLY after the adapter sees later task_started/user_message evidence in the rollout. Unknown /
 * unreadable state leaves the row pending; a confidently stamped TUI death settles it immediately,
 * while an unstamped daemon-fronted row retains the hard-TTL backstop. */
export async function correctResolvedPlanPicker(
  config: Config, path: string, sessionId: string, record: SessionRecord, deps: PlanPickerResolutionDeps = {},
): Promise<PlanPickerCorrection> {
  try {
    if (record.pendingPlanPicker !== true) return "uncorrected";
    const now = (deps.now ?? Date.now)();
    // The absolute cap wins before every classifier/query path, including an exact pending signature
    // and an unavailable daemon. No marker can be kept alive by a perpetually-valid rollout.
    if (planPickerPendingExpired(record, now)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
    }
    let snapshot = record;
    let tuiPid = typeof snapshot.tuiPid === "number" && Number.isFinite(snapshot.tuiPid)
      ? snapshot.tuiPid : undefined;
    if (tuiPid === undefined && deps.tuiCandidates) {
      const correlated = correlateCodexTuiPid(snapshot, await deps.tuiCandidates(), deps.pidAlive ?? pidAlive);
      if (correlated !== undefined) {
        const readCurrent = deps.readRecord ?? readRecordAt;
        const fresh = await readCurrent(path);
        if (fresh && !recordMovedSince(snapshot, fresh) && fresh.turnId === snapshot.turnId &&
            fresh.pendingPlanPicker === true) {
          snapshot = { ...fresh, tuiPid: correlated };
          await (deps.writeRecord
            ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600)))(path, snapshot);
          tuiPid = correlated;
        }
      }
    }
    // This PID is trusted only because the correlation above was unique and evidence-complete. Its
    // continued life always wins (never dismiss a live picker); its death resolves in this sweep.
    if (tuiPid !== undefined && !(deps.pidAlive ?? pidAlive)(tuiPid)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, snapshot, now, deps, "exit");
    }
    const agent: AgentKindWire = recordAgent(snapshot);
    const adapter = adapterFor(agent);
    if (!adapter.completedTurnWaitState) return "uncorrected";
    const state = await (deps.state ?? (() => adapter.completedTurnWaitState!({
      pid: snapshot.pid,
      transcriptPath: typeof snapshot.transcript === "string" ? snapshot.transcript : undefined,
    })))();
    if (state === "pending") {
      const threadState = deps.threadWaitState ? await deps.threadWaitState() : "unavailable";
      // The picker is pure client-side TUI state: thread/read reports daemon idle both while it is
      // visibly open and after ESC. Therefore only waiting=true is useful confirmation; idle and
      // unavailable are ignored. ESC may remain stuck until the one-hour hard TTL, an accepted cost
      // of restoring the durable rollout-signature semantics without false dismissal.
      const daemonIdle = threadState === "notWaitingOnUserInput";
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: "kept",
        daemonQuery: threadState,
        daemonIgnored: threadState !== "waitingOnUserInput",
        settle: daemonIdle ? "blocked" : "none",
      });
      return "uncorrected";
    }
    if (state !== "resolved") {
      tracePicker(sessionId, deps, { source: "watchdog", classifier: state, marker: "kept" });
      return "uncorrected";
    }
    const dbg = formatPlanPickerDebug({
      event: "resolve", classifier: state, marker: "0", ttl: markerAge(record, now), by: "wd",
    });
    const envelope = await buildWorkingEnvelope(sessionId, snapshot, now, config.e2eKey, agent, dbg);
    const next: SessionRecord = {
      ...snapshot,
      ts: now,
      lastEvent: "working",
      sentDone: false,
      op: "update",
      prio: 0,
      blob: envelope.blob as string,
      pairingId: config.pairingId,
      pendingPlanPicker: undefined,
      planPickerPendingSince: undefined,
      planPickerSettled: undefined,
      dbg,
    };
    // Persist first so a process replacement cannot reproduce the phone/local divergence from F12.
    await (deps.writeRecord ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600)))(path, next);
    let outcome: PostOutcome;
    try {
      outcome = await (deps.post ?? ((body: object) => postEvent(config, body)))(envelope);
    } catch {
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: "cleared", correctionPosted: false,
      });
      return "pending"; // the durable working correction owns this sweep
    }
    tracePicker(sessionId, deps, {
      source: "watchdog", classifier: state, marker: "cleared", correctionPosted: outcome === "delivered",
    });
    if (outcome === "revoked") return "revoked";
    if (outcome !== "delivered") return "pending";
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Plan-picker completion verification ------------------------------------------------------
//
// Codex persists the exact final <proposed_plan> wrapper before task_complete, with an observed flush
// gap that is not bounded tightly enough for a short-lived Stop hook. Stop/notify therefore leave a
// local verification marker and keep the wire state working. This long-lived daemon owns the eventual
// decision. A short recent-done backstop also repairs records written by older builds / killed hooks.

/** A marker must not defer a genuinely ambiguous completion forever. Five sweeps gives rollout I/O
 *  ample time to settle; past this, anything short of the complete picker proof fails closed to done. */
export const PLAN_PICKER_VERIFY_MAX_MS = 30_000;
/** Absolute safety bound for either durable Plan-picker marker. A fully confirmed rollout signature
 *  can otherwise remain valid forever after ESC because dismissal is intentionally absent from JSONL.
 *  One hour preserves long deliberation while guaranteeing that no pending marker is immortal. */
export const PLAN_PICKER_PENDING_MAX_MS = 60 * 60_000;
/** Migration/self-heal window for a plain done a killed hook left behind. Exact full picker proof +
 *  live pid + no later progress is still required. Bounded so old done rows are never reconsidered
 *  indefinitely. */
export const PLAN_PICKER_RECENT_DONE_MS = 30 * 60_000;

/** Pure gate for marked completions and the narrowly bounded old-build done backstop. */
export function shouldPlanPickerVerificationCheck(record: SessionRecord, now: number): boolean {
  if (record.agent !== "codex" || record.provisional === true) return false;
  if (typeof record.transcript !== "string" || record.transcript.length === 0) return false;
  if (record.planPickerVerificationPending === true) return true;
  // CONVERGENCE LATCH. `planPickerSettled` is written by exactly one place — settlePendingPlanPickerDone
  // — and therefore means "this watchdog has already adjudicated this picker episode as terminal",
  // with the whole picture (TTL fired, or a correlated TUI proven dead). The backstop below re-opens a
  // done from *rollout evidence alone*, and the rollout signature is durable forever: Codex never
  // writes picker dismissal to JSONL. So without this gate the two correctives are exact inverses and
  // neither ever wins — measured 2026-08-02 as 738 posted corrections over 48min (~7.3s per flip),
  // every one of them a prio-1 ⇄ done Live Activity push against the ~40/6min ActivityKit budget.
  // The latch is released only by genuine NEW evidence: correctResolvedPlanPicker clears it when the
  // rollout shows real progress, and every hook write rebuilds the record without it, so a later turn
  // opening a real picker is unaffected.
  if (record.planPickerSettled === true) return false;
  if (record.op !== "done" || record.lastEvent !== "done" || record.sentDone !== true) return false;
  if (typeof record.ts !== "number" || !Number.isFinite(record.ts)) return false;
  const age = now - record.ts;
  return age >= 0 && age <= PLAN_PICKER_RECENT_DONE_MS;
}

/** Hard marker TTL, anchored explicitly when available and falling back to `ts` for v1.4.7 records. */
export function planPickerPendingExpired(record: SessionRecord, now: number): boolean {
  if (record.planPickerVerificationPending !== true && record.pendingPlanPicker !== true) return false;
  const since = typeof record.planPickerPendingSince === "number" && Number.isFinite(record.planPickerPendingSince)
    ? record.planPickerPendingSince
    : typeof record.ts === "number" && Number.isFinite(record.ts)
      ? record.ts
      : -Infinity;
  return now - since >= PLAN_PICKER_PENDING_MAX_MS;
}

export interface PlanPickerVerificationDeps {
  state?: () => Promise<"pending" | "incomplete" | "resolved" | "none" | "exited" | "unknown">;
  evidence?: () => Promise<CodexPlanPickerEvidence>;
  post?: (body: object) => Promise<PostOutcome>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  readRecord?: (path: string) => Promise<SessionRecord | null>;
  threadWaitState?: () => Promise<CodexThreadWaitState>;
  pidAlive?: (pid: number) => boolean;
  now?: () => number;
  trace?: (decision: PlanPickerTraceDecision) => void;
}

/** Watchdog-owned settlement for a possibly completed Plan turn.
 *   pending    → exact wrapper + task_complete + live pid: post needsAttention and pin picker marker.
 *   resolved  → later task_started/user_message: clear only a provisional verification marker.
 *   incomplete/none/unknown → keep a fresh marker; after the cap, confirm done.
 *   exited     → leave it to the normal dead-pid op:end path.
 * A recent done (including a v1.4.8 settled record) is correction-only: anything except exact pending
 * with a live pid is left untouched. */
export async function correctPlanPickerVerification(
  config: Config, path: string, sessionId: string, record: SessionRecord,
  deps: PlanPickerVerificationDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  try {
    const now = (deps.now ?? Date.now)();
    if (!shouldPlanPickerVerificationCheck(record, now)) return "uncorrected";
    const recentDoneBackstop = record.planPickerVerificationPending !== true;
    // Re-opening a done demands proof the session can still be showing a picker. For a daemon-fronted
    // Codex row `record.pid` is the app-server — alive for every session on the machine, so it proves
    // nothing. When the precision-biased correlation has stamped a real TTY, that is the process that
    // owns the picker; correctResolvedPlanPicker already treats its death as decisive enough to settle,
    // so it must also be decisive enough to refuse a resurrection.
    const ownerPid = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid)
      ? record.tuiPid : record.pid;
    if (recentDoneBackstop && !(deps.pidAlive ?? pidAlive)(ownerPid)) {
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: "dead-pid", marker: record.planPickerSettled === true ? "settled" : "none",
      });
      return "uncorrected";
    }
    const readCurrent = deps.readRecord ?? readRecordAt;
    const writeRecord = deps.writeRecord
      ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
    const post = deps.post ?? ((body: object) => postEvent(config, body));
    const freshUnchanged = async (): Promise<SessionRecord | null> => {
      const fresh = await readCurrent(path);
      if (!fresh || recordMovedSince(record, fresh)) return null;
      if (fresh.turnId !== record.turnId) return null;
      if (fresh.planPickerVerificationPending !== record.planPickerVerificationPending) return null;
      if (fresh.planPickerSettled !== record.planPickerSettled) return null;
      return fresh;
    };

    // This check deliberately precedes rollout evidence and daemon IO. Even a permanently exact
    // pending signature or a wedged query cannot keep the durable marker beyond the sanity TTL.
    if (record.planPickerVerificationPending === true && planPickerPendingExpired(record, now)) {
      return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
    }

    const evidence = deps.evidence
      ? await deps.evidence()
      : deps.state
        ? { state: await deps.state() }
        : await codexAdapter.completedTurnWaitEvidence!({
          pid: record.pid,
          transcriptPath: record.transcript,
        });
    const state = evidence.state;

    if (state === "exited") {
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: record.planPickerSettled === true ? "settled" : "kept",
      });
      return "uncorrected";
    }
    if (state === "resolved") {
      if (record.planPickerVerificationPending !== true) {
        tracePicker(sessionId, deps, {
          source: "watchdog", classifier: state, marker: record.planPickerSettled === true ? "settled" : "none",
        });
        return "uncorrected";
      }
      const fresh = await freshUnchanged();
      if (!fresh) {
        tracePicker(sessionId, deps, {
          source: "watchdog", classifier: "resolved-stale", marker: "kept", settle: "blocked",
        });
        return "uncorrected";
      }
      await writeRecord(path, {
        ...fresh,
        planPickerVerificationPending: undefined,
        planPickerPendingSince: undefined,
      });
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: "cleared",
      });
      return "pending"; // locally settled; own this sweep so its stale snapshot is not heartbeated
    }

    if (state === "pending") {
      const threadState = deps.threadWaitState ? await deps.threadWaitState() : "unavailable";
      // Only explicit waiting confirms the picker; daemon idle is structurally ambiguous for the TUI
      // and is ignored exactly like unavailable. The durable rollout proof + hard TTL own the state.
      const daemonIgnored = threadState !== "waitingOnUserInput";
      // Re-read BEFORE posting: a user prompt/Stop could have replaced the sweep snapshot while the
      // rollout probe ran. Never send stale attention for a record that has already moved on.
      const fresh = await freshUnchanged();
      if (!fresh) {
        tracePicker(sessionId, deps, {
          source: "watchdog", classifier: "pending-stale", marker: "kept",
          daemonQuery: threadState, daemonIgnored, settle: "blocked",
        });
        return "uncorrected";
      }
      const dbg = formatPlanPickerDebug({
        event: recentDoneBackstop ? "recorrect" : "verify",
        classifier: state,
        marker: "p",
        daemon: threadState === "waitingOnUserInput" ? "wait" : threadState === "notWaitingOnUserInput" ? "idle" : "na",
        daemonDisposition: daemonIgnored ? "ign" : "keep",
        ttl: markerAge(record, now),
        by: "wd",
      });
      const envelope = await buildNeedsAttentionEnvelope(
        sessionId, record, now, config.e2eKey, "codex", Math.floor(now / 1000), undefined, "userInput", evidence.plan, dbg,
      ) as Record<string, unknown>;
      // Durable first: if the watchdog is replaced after the POST, the successor sees the same prio-1
      // picker state instead of the old prio-0 verification marker.
      await writeRecord(path, {
        ...fresh,
        ts: now,
        lastEvent: "needsAttention",
        sentDone: false,
        op: "update",
        prio: 1,
        blob: envelope.blob as string,
        pairingId: config.pairingId,
        pendingPlanPicker: true,
        planPickerVerificationPending: undefined,
        planPickerPendingSince: now,
        planPickerSettled: undefined,
        donePending: undefined,
        doneAttempts: undefined,
        dbg,
      });
      let outcome: PostOutcome;
      try {
        outcome = await post(envelope);
      } catch {
        tracePicker(sessionId, deps, {
          source: "watchdog", classifier: state, marker: "set-pending",
          daemonQuery: threadState, daemonIgnored, settle: threadState === "notWaitingOnUserInput" ? "blocked" : "none",
          correctionPosted: false,
        });
        return "pending"; // the durable prio-1 state owns this sweep and is retryable
      }
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: "set-pending",
        daemonQuery: threadState, daemonIgnored, settle: threadState === "notWaitingOnUserInput" ? "blocked" : "none",
        correctionPosted: outcome === "delivered",
      });
      if (outcome === "revoked") return "revoked";
      if (outcome !== "delivered") return "pending";
      return "corrected";
    }

    // An old-build plain done is correction-only. No complete proof means no resurrection.
    if (record.planPickerVerificationPending !== true) {
      tracePicker(sessionId, deps, {
        source: "watchdog", classifier: state, marker: record.planPickerSettled === true ? "settled" : "none",
      });
      return "uncorrected";
    }
    const age = typeof record.ts === "number" && Number.isFinite(record.ts) ? now - record.ts : Infinity;
    if (age < PLAN_PICKER_VERIFY_MAX_MS) {
      tracePicker(sessionId, deps, { source: "watchdog", classifier: state, marker: "kept" });
      return "pending";
    }

    // The marked candidate never became a full picker signature within the cap. Fail closed to done,
    // preserving the original event time in the blob so this delayed confirmation does not look fresh.
    return await settlePendingPlanPickerDone(config, path, sessionId, record, now, deps);
  } catch {
    return "uncorrected";
  }
}

/** The staleness-heartbeat envelope: re-send the record's stored blob verbatim under its stored
 *  op/prio with a fresh ts, so the worker re-pushes the SAME content-state and re-arms its stale-date
 *  without any state change. Null when the record carries no blob (a pre-v2 record) — nothing to
 *  re-send, so the session simply isn't heartbeated. The clear `attentionKind` the hook POSTed rides
 *  along too (attentionKindField, NOM-223) — every clear field of the hook's envelope is restated.
 *
 *  KEY-ROTATION GUARD: the stored blob is sealed under the E2E key of the pairing that was live when
 *  the hook wrote the record. A re-pair rotates pairing + key but leaves session records on disk, and
 *  a verbatim re-send would then push frames the phone can NEVER decrypt ("Encrypted session ·
 *  Running" forever — observed 2026-07-10 after a re-pair). When `currentPairingId` is given, the
 *  record must carry the SAME pairingId to be heartbeated; a mismatch or a pre-fix record with no
 *  stamp yields null (the next real hook re-seals + restamps, restoring heartbeats). */
export function buildHeartbeatEnvelope(
  sessionId: string, record: SessionRecord, now: number, currentPairingId?: string, held = false,
): object | null {
  if (typeof record.blob !== "string" || record.blob.length === 0) return null;
  if (currentPairingId !== undefined && record.pairingId !== currentPairingId) return null;
  return {
    v: 2, sessionId, op: record.op ?? "update", prio: record.prio ?? 0, ts: now, blob: record.blob,
    ...startedAtField(record), ...attentionKindField(record, held),
  };
}

/** The outcome of one POST to /cc/event, from the watchdog's point of view:
 *  - delivered → a 2xx: the event landed; the caller may delete/rewrite the session file.
 *  - revoked   → a 404 or 410: the pairing record is GONE server-side for THIS POST. requirePCAuth
 *                returns 404 {error:"not found"} for an unknown pairing, and handlePairRevoke deletes
 *                the record (see server/src/pairing.ts); a 410 is the dormant-GC "gone once" signal the
 *                worker sends before it 404s. A SINGLE gone response can still be a transient/racing
 *                delete (worker redeploy, KV eventual-consistency), so the run() loop does NOT tear the
 *                config down on the first one — it counts it against the shared gone-strike streak
 *                (recordGoneStrike) and only tears down at GONE_STRIKE_LIMIT, exactly like the hook.
 *  - failed    → anything else — a 401 (ambiguous: a missing header or a mismatched secret, NOT the
 *                documented revoke result), a 429/5xx, or a network error / timeout. All transient;
 *                the caller must NOT delete a healthy config on these, only retry next sweep. */
export type PostOutcome = "delivered" | "revoked" | "failed";

/** Map an HTTP status to a PostOutcome. Pure, so the 404-vs-everything-else keying that decides
 *  whether we tear down the local pairing is unit-testable without a socket. 2xx → delivered, the
 *  server's revoked/unknown-pairing 404 → revoked, every other status → failed (transient). */
export function postOutcomeForStatus(status: number): PostOutcome {
  if (status >= 200 && status < 300) return "delivered";
  if (status === 404 || status === 410) return "revoked"; // pairing gone server-side (404 deleted / 410 dormant-GC'd)
  return "failed";
}

/** The header set for a WATCHDOG /cc/event POST. Pure (the approvals value is passed in), so the
 *  one header that differs from every other POSTer's is unit-testable without touching fetch.
 *
 *  `x-cc-role: "watchdog"` is what gates piggybacked command delivery (see the command-intake
 *  section): the worker attaches `commands` ONLY to requests carrying it, and consumes each command
 *  as it answers. It must therefore be sent by the one caller that READS the response body — this
 *  one. hook.ts, codex-notify.ts, reset.ts and shared.ts's pending-pairing flush all POST the same
 *  route and all discard the body, so if they claimed this role they would consume-and-drop the
 *  user's queued command. DO NOT add this header anywhere else. Literal-matched by the worker, same
 *  posture as x-cc-approvals's "on"/"off". */
export function watchdogEventHeaders(config: Config, approvals: string): Record<string, string> {
  return {
    "content-type": "application/json",
    "x-cc-pairing": config.pairingId,
    "x-cc-auth": config.pcSecret,
    "x-cc-version": PLUGIN_VERSION,
    // This computer's local remote-approvals pause (`/nomo-cc:approvals off`) — same plaintext
    // report every /cc/event POSTer sends; the worker literal-matches "on"/"off".
    "x-cc-approvals": approvals,
    // Only this POSTer drains the command queue (see the doc comment above).
    "x-cc-role": "watchdog",
  };
}

// --- LAN listener handle (NOM-44 phase 1) ------------------------------------------------------
//
// The listener is a same-network fast path for phone→Mac commands; the worker channel below stays
// canonical and completely unchanged. Two module-level handles because two very different call sites
// need it: postEvent (to piggyback the sealed host hint) and the signal handlers (to stop the socket).

/** The running loop's listener, published so postEvent can read its address and the SIGTERM/SIGINT
 *  handler can close the socket. Undefined outside a live run(). */
let activeLanListener: LanListener | undefined;

/** Publishes the sealed LAN host hint on the POSTs the daemon already makes (see lan-listener). It is
 *  a module singleton for the same reason the buffers above are: postEvent has no place to hang state. */
const lanHintPublisher = createLanHintPublisher({ address: () => activeLanListener?.address() ?? null });

/** The config the LAN listener is keyed with this tick: null (keyed off) while unpaired or while any
 *  free-mode marker exists. Unlike event sending, an EXPIRED marker still blocks (2026-11-14 audit M1):
 *  LAN never touches the server, so "the worker went quiet" must not hand a free pairing its LAN feed
 *  back. Only a server "pro" answer (presence, or a 2xx session route) clears the marker. */
export function lanConfigFor(config: Config | null, freeModePath?: string): Config | null {
  return config && !lanBlockedByFreeMode(freeModePath) ? config : null;
}

/** Default budget for every watchdog POST — the same 2 s the hooks use, because the sweep awaits its
 *  POSTs one after another and an unreachable relay must not stretch a tick by more than this per send. */
const POST_TIMEOUT_MS = 2000;

/** WHY a POST ended the way it did, filled in by postEvent when the caller hands one over. PostOutcome
 *  folds a timeout, a network error and a 5xx into one "failed"; this keeps them apart for the trace.
 *  Status code, error class and elapsed time ONLY — never a header, body or blob. */
export interface PostDetail {
  status?: number;
  error?: "timeout" | "network";
  ms?: number;
  /** The 2xx body was `{dropped:"watchdog-restatement"}` (D78): the worker has NO row for the session, so
   *  it threw away this watchdog `op:"done"` rather than create one from bookkeeping. */
  restated?: boolean;
}

/** The worker's `dropped` reason for a watchdog `op:"done"` on a session it has no row for (server
 *  `driveCCEnvelopeCore`, "NO RESURRECTION FROM BOOKKEEPING"). */
export const RESTATEMENT_DROP = "watchdog-restatement";

/** EVERY net's watchdog `op:"done"` goes through here (the undelivered-done net, the idle reap and with it
 *  the Antigravity settle tick, the interrupt net), so all of them share one rule (D78).
 *
 *  The worker drops a watchdog done for a session it has NO row for (`{dropped:"watchdog-restatement"}`:
 *  no resurrection from bookkeeping). The row is missing when the session's start never reached it (the
 *  start failed, and the done record wiped its `updatePending` debt; an Antigravity turn is often just a
 *  start and a done) or when it was dismissed or evicted before this turn. Every done a net sends reports
 *  something that really happened on this computer, so it is not left there: the session is introduced the
 *  way the hook would have, all `x-cc-role: watchdog`. First an `op:"start"` with a fresh working blob (a
 *  watchdog start for an unknown id is discovery, which the worker accepts), then the SAME done again with
 *  a ts strictly above the start's. That done is a working → done transition, the frame a Claude done
 *  re-send is, so the phone's "Task finished" behaves the same. Each net's owner checks (D38, D77) ran
 *  before it built the done; nothing here sends unless the net already decided to.
 *
 *  Returns the LAST POST's outcome, its detail copied into `detail` (the start's when it did not land); the
 *  caller settles or retries on it exactly as for a plain send. */
export async function postWatchdogDone(
  config: Config, sessionId: string, record: SessionRecord, envelope: object,
  post: (body: object, detail: PostDetail) => Promise<PostOutcome>, detail: PostDetail = {},
  deps: { trace?: (event: object) => void; now?: () => number } = {},
): Promise<PostOutcome> {
  const clock = deps.now ?? Date.now;
  let outcome = await post(envelope, detail);
  if (outcome !== "delivered" || !detail.restated) return outcome;
  const startTs = clock();
  // Same key, same place: the working envelope with only its op changed.
  const start = { ...(await buildWorkingEnvelope(sessionId, record, startTs, config.e2eKey, recordAgent(record))), op: "start" };
  let last: PostDetail = {};
  outcome = await post(start, last);
  if (outcome === "delivered") {
    last = {};
    // Strictly above the start's ts: a session's ts only ever rises (and a done older than the row it
    // closes would be dropped as stale).
    outcome = await post({ ...envelope, ts: Math.max(clock(), startTs + 1) }, last);
  }
  for (const k of Object.keys(detail) as (keyof PostDetail)[]) delete detail[k];
  Object.assign(detail, last);
  traceFocus(deps, {
    event: "reintroduce", sessionId, outcome, delivered: outcome === "delivered",
    status: last.status, error: last.error, ms: last.ms,
  });
  return outcome;
}

/** POST a v2 envelope to the Worker with the per-pairing auth headers. `delivered` ONLY on a 2xx:
 *  a 401/500 is a FAILURE, not success — otherwise a bad secret or a Worker error would count as
 *  delivered and the caller would delete/rewrite the session file, losing the session. A 404 is
 *  `revoked` (the definitive pairing-is-gone signal, keyed on the server's own not-found response).
 *  Any network error / timeout is a transient `failed`. Best-effort: never throws across its boundary. */
export async function postEvent(
  config: Config, body: object, opts: { timeoutMs?: number; detail?: PostDetail; freeModePath?: string } = {},
): Promise<PostOutcome> {
  // Free pairing (2.5.0): every sweep path's /cc/event comes through here, so this is the one gate. Nothing
  // is owed to a relay that refuses session events, so the caller's bookkeeping proceeds as if delivered
  // (records retire, debts clear) and no request leaves the computer.
  if (await isFreeMode(Date.now(), opts.freeModePath)) return "delivered";
  const started = Date.now();
  const detail = opts.detail;
  // The LAN listener's sealed host hint rides along on the POSTs this daemon already makes — no new
  // request is ever issued for discovery, and `take` returns undefined unless the hint actually
  // changed or its 5-minute refresh came due (so the overwhelming majority of POSTs are untouched).
  // Hoisted out of the try so the catch below can settle it: a hint on a POST that threw is NOT
  // published, and must be re-attached to the next one.
  // LAN-gated: no hint while any free-mode marker exists, even an expired one that lets this POST out.
  const lanHint = await lanHintPublisher.take(lanConfigFor(config, opts.freeModePath));
  try {
    const payload = lanHint ? { ...body, lanHint } : body;
    const res = await fetch(`${config.url}/v1/cc/event`, {
      method: "POST",
      headers: watchdogEventHeaders(config, await localApprovalsState()),
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(opts.timeoutMs ?? POST_TIMEOUT_MS),
    });
    if (detail) { detail.status = res.status; detail.ms = Date.now() - started; }
    const outcome = postOutcomeForStatus(res.status);
    // 2xx clears free mode (and re-opens the LAN gate); a not-Pro 403 marks it and is never a gone strike.
    await applyTierFromResponse(res, opts.freeModePath);
    // Tell the hint publisher what became of the hint this POST carried. A hint handed to a POST that
    // failed must NOT count as published — see LanHintPublisher.settle. `revoked` settles as undelivered
    // too: the pairing is gone, so nothing was advertised to anyone.
    if (lanHint) lanHintPublisher.settle(outcome === "delivered");
    // A 2xx MAY piggyback queued phone→Mac commands (see the command-intake section below). The
    // worker consumes them as it answers, so this response is the ONLY time we will ever see them —
    // buffer them here and let the sweep loop execute them off the POST path. Best-effort: a
    // non-JSON body (captive portal, edge interposition, truncated read) must degrade to a plain
    // delivered, never throw out of a POST that already succeeded.
    if (outcome === "delivered") {
      try {
        const reply: unknown = await res.json();
        if (detail && typeof reply === "object" && reply !== null && (reply as { dropped?: unknown }).dropped === RESTATEMENT_DROP) {
          detail.restated = true;
        }
        bufferCommands(extractCommands(reply));
      } catch { /* not JSON → no commands */ }
    }
    return outcome;
  } catch (e) {
    // fetch threw (timeout, DNS, offline) — the hint never reached the wire.
    if (detail) {
      detail.error = (e as { name?: string } | null)?.name === "TimeoutError" ? "timeout" : "network";
      detail.ms = Date.now() - started;
    }
    if (lanHint) lanHintPublisher.settle(false);
    return "failed";
  }
}

// --- Command intake (phone → Mac, piggybacked on the /cc/event response) -----------------------
//
// The phone can ask this computer to DO something — today only "focus the terminal this session is
// running in". There is no inbound channel to a laptop behind NAT, and adding a poll would cost a
// request every few seconds forever, so commands ride back on the response to the POSTs the watchdog
// already makes — and ONLY to those, gated on the x-cc-role header (see watchdogEventHeaders):
//
//   {"ok":true, …, "commands":[{"id":"<opaque>","blob":"<sealed>"}]}
//
// The key is OMITTED when nothing is queued, and the worker CONSUMES each command as it delivers it,
// so every command is seen exactly once and there is nothing to re-request.
//
// E2E-SEALED, same invariant as every other phone→Mac payload (decision answers are an opaque
// answerBlob the hold decrypts with config.e2eKey; see permission.ts). The worker relays an OPAQUE id
// and blob: no kind, no sessionId, no timestamp in the clear. `blob` is the SAME envelope as every
// other blob in this codebase — standard padded base64 of AES-256-GCM iv(12) + ct + tag(16), sealed
// by the phone under the pairing e2eKey — so decryptBlob is exactly the right reader and GCM's tag
// check is what makes a forged or tampered command unexecutable. Sealed plaintext:
//
//   {"kind":"focus-terminal","sessionId":"<id>","ts":<epoch ms>,"nonce":"<random>"}
//
// Because the relay is BLIND, three responsibilities that would normally sit server-side moved here:
// the kind allow-list, freshness, and de-duplication (both replay across batches and collapsing two
// rapid taps within one batch). postEvent buffers what it parses (its PostOutcome signature is
// depended on by a dozen injected `post:` deps and stays exactly as it was); the sweep loop drains
// the buffer once per tick, so neither decryption nor a slow osascript ever sits on the POST path.

/** One command exactly as it arrives on the wire: an opaque id plus the sealed payload. Nothing here
 *  is trustworthy until the blob decrypts. */
export interface SealedCommand {
  id: string;
  blob: string;
}

/** The authenticated command, after decryption. Every field is phone-authored and tag-protected. */
export interface CommandPayload {
  kind: string;
  sessionId: string;
  /** Epoch-ms the PHONE sealed it — authenticated, unlike any server-supplied time. */
  ts: number;
  /** Per-command random string; the replay bound (a compromised worker can re-deliver an old blob
   *  under a fresh id, so the id set alone cannot stop replay). */
  nonce: string;
  /** send-message / cancel-message only: the phone's message id. Validated by handleReplyCommand. */
  mid?: unknown;
  /** send-message only: the message. Validated by handleReplyCommand. */
  text?: unknown;
}

/** The kinds this plugin will act on. The allow-list lives HERE, not on the worker, because the
 *  plugin is now the ONLY party that can read the blob — a blind relay cannot filter what it can't
 *  see. Anything else decrypts fine and is then rejected as bad-kind. */
const INTERRUPT_COMMAND_KIND = "interrupt-session";
/** Phone replies to an Antigravity or OpenCode 2.x session (core/antigravity-inbox.ts): `mid` + `text`
 *  ride sealed too. */
const REPLY_COMMAND_KINDS = new Set(["send-message", "cancel-message"]);
const COMMAND_KINDS_ALLOWED = new Set(["focus-terminal", INTERRUPT_COMMAND_KIND, ...REPLY_COMMAND_KINDS]);

/** Cap on commands accepted from ONE response. A compromised/buggy worker must not be able to hand
 *  this daemon an unbounded work list; 8 is far above the real ceiling (a user taps one row). */
const COMMANDS_PER_RESPONSE_MAX = 8;
/** Cap on the pending buffer, in case several POSTs in one tick each carry commands. */
const COMMAND_BUFFER_MAX = 32;
/** How many executed command ids to remember, so a duplicate DELIVERY can't re-focus a window under
 *  the user's hands. Bounded: this is a long-lived process. */
const EXECUTED_COMMAND_IDS_MAX = 64;
/** How many seen nonces to remember. The nonce is the real replay bound (ids are worker-chosen and
 *  therefore forgeable), and it only works if a nonce cannot be EVICTED while its blob is still fresh
 *  enough to re-execute — otherwise a flood of junk commands would push the real one out and reopen
 *  the replay window. So this is sized against the maximum intake inside one TTL: at most
 *  COMMANDS_PER_RESPONSE_MAX (8) per POST and at most a POST every POLL_MS (5 s) plus the sweep's own
 *  correctives, i.e. well under 250 commands per 120 s. 512 leaves a 2x margin over that ceiling. */
const SEEN_NONCES_MAX = 512;
/** How old a SEALED ts may be before the command is refused — the worker's queue TTL. A command the
 *  user tapped two minutes ago is stale intent: they have moved on, and executing it would yank a
 *  window unexpectedly. This is also what bounds replay together with the nonce set. */
export const COMMAND_TTL_MS = 120_000;
/** How far into the future a SEALED ts may sit before it is refused. Phone, worker and Mac clocks
 *  drift independently (NTP skew, a laptop waking from sleep with a stale clock), and 30 s is
 *  comfortably above real-world skew while staying well inside the 120 s TTL — so the accept window
 *  is never wider than the TTL it is meant to enforce. */
export const COMMAND_FUTURE_SKEW_MS = 30_000;

/** Commands buffered out of POST responses, awaiting the next drain (still sealed). */
const commandBuffer: SealedCommand[] = [];
/** Command ids already handled by THIS daemon (insertion-ordered, evicted oldest-first). */
const executedCommandIds = new Set<string>();
/** Sealed nonces already seen by THIS daemon — the cross-batch replay bound. */
const seenCommandNonces = new Set<string>();

/** Parse the OPTIONAL `commands` key of a /cc/event response body. The wire entries are now OPAQUE,
 *  so this is a pure shape check: a non-empty string `id` and a non-empty string `blob`. Everything
 *  semantic (kind, session, freshness) is unknowable until the blob is decrypted and is validated in
 *  drainCommands. Tolerates a missing / non-array key, caps the result, and NEVER throws — a
 *  malformed body must degrade to "no commands", exactly like an unparseable one. Pure. */
export function extractCommands(body: unknown): SealedCommand[] {
  try {
    if (typeof body !== "object" || body === null) return [];
    const raw = (body as Record<string, unknown>).commands;
    if (!Array.isArray(raw)) return []; // absent (the normal case) or the wrong shape
    const out: SealedCommand[] = [];
    for (const entry of raw) {
      if (out.length >= COMMANDS_PER_RESPONSE_MAX) break;
      if (typeof entry !== "object" || entry === null) continue;
      const e = entry as Record<string, unknown>;
      if (typeof e.id !== "string" || e.id.length === 0) continue;
      if (typeof e.blob !== "string" || e.blob.length === 0) continue;
      out.push({ id: e.id, blob: e.blob });
    }
    return out;
  } catch {
    return [];
  }
}

/** Shape-check a DECRYPTED command payload. Only a phone bug can produce a malformed one (the worker
 *  cannot forge a valid tag), so this is a distinct outcome from a decrypt failure. Pure. */
export function parseCommandPayload(plain: unknown): CommandPayload | undefined {
  if (typeof plain !== "object" || plain === null) return undefined;
  const p = plain as Record<string, unknown>;
  if (typeof p.kind !== "string" || p.kind.length === 0) return undefined;
  if (typeof p.sessionId !== "string" || p.sessionId.length === 0) return undefined;
  if (typeof p.ts !== "number" || !Number.isFinite(p.ts)) return undefined;
  if (typeof p.nonce !== "string" || p.nonce.length === 0) return undefined;
  return {
    kind: p.kind, sessionId: p.sessionId, ts: p.ts, nonce: p.nonce,
    ...(p.mid !== undefined ? { mid: p.mid } : {}), ...(p.text !== undefined ? { text: p.text } : {}),
  };
}

/** Is this authenticated command still live? False when the tap is older than the queue TTL (stale
 *  intent — the user has moved on) or sits implausibly far in the future (clock skew beyond the
 *  margin). Keyed on the SEALED ts only; a server-supplied time is not authenticated. Pure. */
export function commandIsFresh(ts: number, now: number): boolean {
  if (ts > now + COMMAND_FUTURE_SKEW_MS) return false;
  return now - ts <= COMMAND_TTL_MS;
}

/** Queue parsed commands for the next drain (bounded). Best-effort, never throws. */
function bufferCommands(commands: SealedCommand[]): void {
  for (const c of commands) {
    if (commandBuffer.length >= COMMAND_BUFFER_MAX) return;
    commandBuffer.push(c);
  }
}

/** Test-only reset of the module-global command state (what a fresh daemon starts with). */
export function resetCommandState(): void {
  commandBuffer.length = 0;
  executedCommandIds.clear();
  seenCommandNonces.clear();
}

/** What a command ended up doing — the ONLY debugging channel a user has for this feature, so every
 *  command produces exactly one line whatever happens. The first six are REJECTIONS that happen
 *  before anything is executed (see drainCommands' validation order); the rest describe the focus
 *  attempt itself. */
export type FocusTraceResult =
  | "decrypt-failed"    // the blob did not decrypt/authenticate under this pairing's key
  | "malformed"         // it decrypted, but the sealed JSON isn't a command (a phone bug)
  | "bad-kind"          // authentic, but not a kind this plugin acts on
  | "stale"             // the sealed tap is older than the queue TTL, or implausibly future-dated
  | "replay"            // this sealed nonce has already been seen by this daemon
  | "duplicate"         // repeated command id, or a second tap for the same target in one batch
  | "unknown-session"   // the sealed sessionId names no session on this machine
  | "focused"           // a window (or at least the owning app) came forward
  | "no-candidate"      // no live TUI process could be identified for it
  | "ambiguous"         // several equally-plausible TUIs — deliberately no guess
  | "osascript-failed"  // AppleScript refused (TCC denial / timeout / app error)
  | "unsupported"       // not macOS, unknown terminal app, or an agent with no locate / interrupt seam
  | "not-running"        // interrupt-session: the record already reads done — there is no turn to stop
  | "interrupt-flagged"  // interrupt-session: the hook flag was stamped (Claude stops at its next tool call)
  | "interrupt-sent"     // interrupt-session: the Codex app-server confirmed the turn aborted
  | "interrupt-failed"   // interrupt-session: the app-server refused (stale turn id) or timed out — after
                         // a timeout the interrupt may still land. Also what a thread NOT hosted by the
                         // shared daemon returns when the daemon is up (the server refuses an unknown thread)
  | "bridge-unavailable" // interrupt-session: no ready Codex bridge (daemon down, bridge parked or stopping)
  | "no-turn"            // interrupt-session: the Codex record carries no active turn id
  | ReplyCommandResult;  // send-message / cancel-message (see core/antigravity-inbox.ts)

/** The module's generic best-effort trace, with the same argv guard tracePicker uses: pure unit calls run
 *  inside `bun test` with the production HOME visible and must never pollute the user's live trace. Named
 *  for its first caller; also carries the "lan", "retire", "pending-done", "interrupt" and "hold-prune"
 *  breadcrumbs. */
function traceFocus(deps: { trace?: (event: object) => void }, event: object): void {
  if (deps.trace) {
    try { deps.trace(event); } catch { /* diagnostics only */ }
    return;
  }
  if (process.argv.some((arg) => arg === "test" || arg.endsWith(".test.ts"))) return;
  traceSession(event);
}

/** Injectable seams for the drain, so the whole path is testable with no filesystem and no osascript.
 *  Decryption is deliberately NOT a seam: tests seal real blobs with the repo's own crypto helpers,
 *  so they prove interop with the phone's envelope rather than a mock's. */
export interface DrainCommandsDeps {
  /** Take (and clear) the pending sealed commands. Defaults to draining the module buffer. */
  take?: () => SealedCommand[];
  /** Every session record on disk, id + record. Defaults to the sweep's own reader. */
  readRecords?: () => Promise<RecordEntry[]>;
  /** Raise the window for a located pid. The record context lets terminal-focus correlate a herdr
   *  daemon-owned pty to its pane. Defaults to the real macOS focus path. */
  focus?: (pid: number, context: FocusContext) => Promise<FocusResult>;
  /** The adapter registry the per-session locate dispatches through (same seam
   *  discoverLiveSessions / reconcileProvisionalsSweep expose), so a test can supply a locator
   *  without spawning a real `ps`. Defaults to the real registry. */
  adapters?: AgentAdapter[];
  /** Exact live-hold seam behind Open on Mac's TUI-picker release. Test defaults never read the
   *  developer's real session directory. */
  readDecisionHoldFn?: (sessionId: string) => Promise<DecisionHold | null>;
  holdPidAliveFn?: (pid: number) => boolean;
  answerStore?: LanAnswerStore;
  resolveDecisionFn?: typeof resolveOnRelay;
  /** Stamp a hook-flag agent's interrupt flag. Test defaults never write the developer's real
   *  session directory. */
  writeInterruptFlagFn?: (sessionId: string, now: number) => Promise<void>;
  /** Send turn/interrupt for an app-server agent. Defaults to the running loop's bridge supervisor. */
  interruptCodexTurnFn?: (threadId: string, turnId: string) => Promise<CodexTurnInterruptResult>;
  /** Where Antigravity reply queues/receipts live. Test defaults never touch the real sessions dir. */
  replySessionsDir?: string;
  /** Overrides for the reply handler (tests: pid liveness, the resume spawn). */
  replyDeps?: Partial<ReplyCommandDeps>;
  /** Tell the phone about a session's new reply receipts. Defaults to resealing + posting its blob. */
  publishRepliesFn?: (sessionId: string, dir: string) => Promise<void>;
  now?: () => number;
  trace?: (event: object) => void;
}

/** After a successful focus, release ONLY the specialized TUI request_user_input PreToolUse hold.
 *
 * A local Codex TUI has no app-server connection on which the watchdog can submit Op::UserInputAnswer,
 * so the phone must never be shown answer choices it cannot deliver. The special hold is identified by
 * its encrypted release-only card (Codex + request_user_input + NO permissionQuestions), and it must
 * still satisfy the same owner-pid and 10-minute TTL gate as the LAN state feed. The synthetic allow is
 * handed to the existing answer store; the hook emits updatedInput and Codex then opens its native picker.
 * The relay resolve is merely the split-brain cleanup/fail-open backstop and never gates local delivery. */
async function releaseFocusedTuiUserInputHold(
  config: Config, sessionId: string, now: number, deps: DrainCommandsDeps,
): Promise<boolean> {
  const readHold = deps.readDecisionHoldFn ?? (
    lanRunningUnderTest() ? async () => null : (id: string) => readDecisionHoldAt(SESSIONS_DIR, id)
  );
  const hold = await readHold(sessionId);
  const alive = hold && typeof hold.pid === "number"
    ? (deps.holdPidAliveFn ?? pidAlive)(hold.pid)
    : false;
  if (!stateHoldLive(hold, alive, now)) return false;

  let card: Record<string, unknown>;
  try {
    const plain = await decryptBlob(config.e2eKey, hold!.blob);
    if (typeof plain !== "object" || plain === null) return false;
    card = plain as Record<string, unknown>;
  } catch {
    return false;
  }
  const requestId = card.permissionRequestId;
  if (
    card.status !== "decisionPending"
    || card.agent !== "codex"
    || card.permissionToolName !== "request_user_input"
    || typeof requestId !== "string" || requestId.length === 0
    || Object.prototype.hasOwnProperty.call(card, "permissionQuestions")
  ) return false;

  const answerBlob = await encryptBlob(config.e2eKey, {
    requestId, decision: "allow", ts: Math.floor(now / 1000),
  });
  const stored = (deps.answerStore ?? lanAnswerStore).put(requestId, answerBlob, now);
  if (stored !== "stored") return false;
  try {
    void Promise.resolve((deps.resolveDecisionFn ?? resolveOnRelay)(config, requestId)).catch(() => {});
  } catch { /* local delivery already succeeded; relay cleanup is best-effort */ }
  return true;
}

/** Execute a validated interrupt-session command. The adapter says HOW this agent's turn is stopped;
 *  an agent without the seam is a deliberate no-op. Never throws. */
async function interruptSession(
  adapter: AgentAdapter, sessionId: string, record: SessionRecord, now: number, deps: DrainCommandsDeps,
): Promise<FocusTraceResult> {
  // The turn is already over: a flag stamped now would sit until the NEXT turn and stop that instead.
  if (isDoneState(record)) return "not-running";
  if (adapter.interrupt === "hook-flag") {
    const write = deps.writeInterruptFlagFn ?? (
      lanRunningUnderTest() ? async () => {} : (id: string, at: number) => writeInterruptFlagAt(SESSIONS_DIR, id, at, adapter.interruptFlagSuffix)
    );
    await write(sessionId, now);
    return "interrupt-flagged";
  }
  if (adapter.interrupt === "app-server") {
    // The Nomo session id IS the Codex thread id, and the hook stamps the active turn id on the record.
    const turnId = typeof record.turnId === "string" ? record.turnId : "";
    if (turnId.length === 0) return "no-turn";
    const interrupt = deps.interruptCodexTurnFn ?? activeCodexInterrupt;
    if (!interrupt) return "bridge-unavailable";
    // ponytail: no re-read + retry on a stale turn id (-32600). The hook stamps turnId only when the
    // event carries `turn_id` and the record drops the field otherwise, so a turn-id-less Codex event
    // mid-turn yields `no-turn` until the next tool event; a mismatch is a turn that just ended. Add
    // thread/read includeTurns if traces show it.
    const result = await interrupt(sessionId, turnId).catch(() => "failed" as const);
    return result === "sent" ? "interrupt-sent" : result === "unavailable" ? "bridge-unavailable" : "interrupt-failed";
  }
  return "unsupported";
}

/** Reseal a session's stored blob with its current reply receipts (the append-last `replies` key the
 *  phone's reply bubbles read), store it on the record (so heartbeats and the LAN feed carry it too) and
 *  post it. Best-effort: the next hook frame carries the receipts anyway. A hook that rewrote the record
 *  meanwhile wins: its frame already carries the receipts, and this must not clobber it with an older
 *  blob. (Not a lock — the window left is the one write call; the next hook frame repairs it.)
 *
 *  WHILE A PHONE APPROVAL IS HELD (NOM-96 field bug, session db13d6f8): both LAN feeds serve the `.hold`
 *  marker's decisionPending card VERBATIM, not the record's blob, so receipts written only to the record
 *  never reached the phone (bubble stuck on "Sending…"). The card itself is resealed with `replies`
 *  instead — status stays decisionPending. And NOTHING is posted to the worker: the record's frame is a
 *  prio:0 `working` one, which the worker treats as "left the decision" and serves over the held card,
 *  i.e. it would cost the purple hand. A worker-only phone sees the receipts at the hold's next frame. */
export async function publishReplyReceipts(
  config: Config, sessionId: string, dir: string,
  deps: { post?: typeof postEvent; receipts?: typeof readReceipts; now?: () => number } = {},
): Promise<void> {
  const path = `${dir}/${sessionId}.json`;
  const record = await readRecordAt(path);
  const replies = await (deps.receipts ?? readReceipts)(dir, sessionId);
  const hold = await readDecisionHoldAt(dir, sessionId);
  const held = !!hold && stateHoldLive(hold, typeof hold.pid === "number" && pidAlive(hold.pid), (deps.now ?? Date.now)());
  if (held) {
    try {
      const card = await decryptBlob(config.e2eKey, hold!.blob) as Record<string, unknown>;
      const blob = await encryptBlob(config.e2eKey, { ...card, replies });
      // The holder may have released (or re-stamped) the marker meanwhile — never resurrect or clobber it.
      const latest = await readDecisionHoldAt(dir, sessionId);
      if (latest && latest.blob === hold!.blob && latest.at === hold!.at && latest.pid === hold!.pid) {
        await atomicWrite(`${dir}/${decisionHoldFileName(sessionId)}`, JSON.stringify({ ...latest, blob }), 0o600);
      }
    } catch { /* best-effort: the hold's next frame carries the receipts */ }
  }
  if (!record || typeof record.blob !== "string" || record.blob.length === 0) return;
  const plain = await decryptBlob(config.e2eKey, record.blob) as Record<string, unknown>;
  const blob = await encryptBlob(config.e2eKey, { ...plain, replies });
  const latest = await readRecordAt(path);
  if (!latest || latest.ts !== record.ts || latest.blob !== record.blob) return;
  const next = { ...record, blob };
  await atomicWrite(path, JSON.stringify(next), 0o600);
  if (held) return;
  const envelope = buildHeartbeatEnvelope(sessionId, next, Date.now(), config.pairingId);
  if (envelope) await (deps.post ?? postEvent)(config, envelope);
}

/** Decrypt, VALIDATE, then execute every buffered command; returns how many actually focused
 *  something. Nothing is acted on until the blob authenticates, because the relay is blind and a
 *  compromised worker must not be able to author a control message this daemon obeys.
 *
 *  Validation order (cheapest / most-decisive first, and NOTHING runs before the tag check):
 *    1. repeated command id            -> duplicate       (free; a re-delivery of the same envelope)
 *    2. decryptBlob(config.e2eKey)     -> decrypt-failed  (GCM's tag catches forgery AND tampering)
 *    3. sealed JSON shape              -> malformed       (only a phone bug can reach this)
 *    4. kind in the plugin allow-list  -> bad-kind
 *    5. freshness of the SEALED ts     -> stale           (authenticated time; never the server's)
 *    6. nonce not seen before          -> replay          (then recorded, so the next copy is caught)
 *    7. sessionId is tracked locally   -> unknown-session
 *    8. first (kind, sessionId) in this batch -> duplicate (two rapid taps raise the window once)
 *  and only then the agent's locate seam + the focus itself.
 *
 *  The id set alone cannot stop replay — ids are worker-chosen, so an old blob can be re-delivered
 *  under a fresh one; the sealed nonce plus the 120 s freshness window are what bound it together.
 *  Batch collapsing lives here for the same reason the allow-list does: a blind relay cannot dedupe
 *  what it cannot read.
 *
 *  For an executable focus-terminal command: find the session record, pick its adapter via the same
 *  recordAgent/adapterFor dispatch every other net uses, and ask the adapter's optional locate seam
 *  WHICH live process is that session's interactive TUI. Undefined — no candidate, or several equally
 *  plausible ones — is a deliberate NO-OP: focusing the wrong window is worse than doing nothing.
 *  An interrupt-session command passes the same eight gates and is then handed to interruptSession
 *  instead of the locate + focus path.
 *  Every outcome is traced. The whole drain is wrapped: a command must never derail the sweep. */
export async function drainCommands(config: Config, deps: DrainCommandsDeps = {}): Promise<number> {
  try {
    const pending = (deps.take ?? (() => commandBuffer.splice(0, commandBuffer.length)))();
    if (pending.length === 0) return 0;
    const readRecords = deps.readRecords ?? readAllRecordEntries;
    const focus = deps.focus ?? ((pid: number, context: FocusContext) => focusTerminalForPid(pid, { context }));
    const now = (deps.now ?? Date.now)();
    let entries: RecordEntry[] | null = null;
    let focused = 0;
    /** (kind, sessionId) pairs already acted on IN THIS BATCH — the worker can no longer collapse
     *  two rapid taps for us, because it cannot see what they target. */
    const batchTargets = new Set<string>();
    for (const cmd of pending) {
      const base: Record<string, unknown> = { event: "focus-terminal", id: cmd.id };
      try {
        // 1. Same envelope delivered twice.
        if (executedCommandIds.has(cmd.id)) {
          traceFocus(deps, { ...base, result: "duplicate" as FocusTraceResult, why: "id" });
          continue;
        }
        // BEFORE the work: a throw mid-focus must not re-run this command on the next tick.
        rememberBounded(executedCommandIds, cmd.id, EXECUTED_COMMAND_IDS_MAX);

        // 2. The tag check. A worker that forges or edits a blob cannot produce a valid one.
        let plain: unknown;
        try {
          plain = await decryptBlob(config.e2eKey, cmd.blob);
        } catch {
          traceFocus(deps, { ...base, result: "decrypt-failed" as FocusTraceResult });
          continue;
        }
        // 3. Authentic, but is it a command?
        const payload = parseCommandPayload(plain);
        if (!payload) {
          traceFocus(deps, { ...base, result: "malformed" as FocusTraceResult });
          continue;
        }
        base.sessionId = payload.sessionId;
        base.kind = payload.kind;
        // 4. The plugin-side allow-list (the blind relay cannot filter what it cannot read).
        if (!COMMAND_KINDS_ALLOWED.has(payload.kind)) {
          traceFocus(deps, { ...base, result: "bad-kind" as FocusTraceResult });
          continue;
        }
        // 5. Stale intent, on the AUTHENTICATED clock.
        if (!commandIsFresh(payload.ts, now)) {
          traceFocus(deps, { ...base, result: "stale" as FocusTraceResult, age: now - payload.ts });
          continue;
        }
        // 6. Replay of an older sealed command under a fresh id.
        if (seenCommandNonces.has(payload.nonce)) {
          traceFocus(deps, { ...base, result: "replay" as FocusTraceResult });
          continue;
        }
        rememberBounded(seenCommandNonces, payload.nonce, SEEN_NONCES_MAX);
        // 7. A command may only ever name a session THIS machine tracks. The phone seals
        // CCSessionBrief.sessionId verbatim, and BOTH halves of the id-form question check out
        // (verified 2026-07-31, belt and braces):
        //   (a) a PROVISIONAL Codex discovery row is persisted under the very sentinel id the phone
        //       received — discoverLiveSessions writes buildProvisionalRecord to
        //       <SESSIONS_DIR>/<d.sessionId>.json, where d.sessionId is codexSentinelSessionId(pid),
        //       i.e. "codex-pid-<n>" — so a command naming the sentinel resolves here, it does not
        //       fall through to unknown-session;
        //   (b) for focus-terminal (offered on waiting states), a provisional row can never be in the
        //       state the phone's button is offered for anyway:
        //       buildProvisionalRecord only ever writes lastEvent sessionStart/done (op start/done,
        //       prio 0), and no net can flip one to needsAttention — correctPendingApproval requires a
        //       non-empty `transcript` (a provisional has none), shouldPlanPickerVerificationCheck
        //       excludes `provisional === true` outright, and correctResolvedPlanPicker needs a
        //       pendingPlanPicker marker a provisional never carries.
        //       An interrupt-session (offered on working) naming a provisional row is refused later as
        //       `no-turn` (it has no turn id), and the phone does not offer the button for `codex-pid-` rows.
        // So the sentinel is accepted if it ever arrives, and it realistically never will.
        if (entries === null) entries = await readRecords(); // one dir read per drain, not per command
        const entry = entries.find((e) => e.sessionId === payload.sessionId);
        if (!entry) {
          traceFocus(deps, { ...base, result: "unknown-session" as FocusTraceResult });
          continue;
        }
        // 8. Two taps for the same target in one batch raise the window once. (Two different MESSAGES
        // to one session are two targets.)
        const target = `${payload.kind}|${payload.sessionId}${REPLY_COMMAND_KINDS.has(payload.kind) ? `|${String(payload.mid)}` : ""}`;
        if (batchTargets.has(target)) {
          traceFocus(deps, { ...base, result: "duplicate" as FocusTraceResult, why: "batch" });
          continue;
        }
        batchTargets.add(target);

        const agent = recordAgent(entry.rec);
        const adapter = deps.adapters
          ? deps.adapters.find((a) => a.kind === agent) ?? adapterFor(agent)
          : adapterFor(agent);
        if (payload.kind === INTERRUPT_COMMAND_KIND) {
          const result = await interruptSession(adapter, payload.sessionId, entry.rec, now, deps);
          traceFocus(deps, { ...base, agent, result });
          continue;
        }
        if (REPLY_COMMAND_KINDS.has(payload.kind)) {
          const dir = deps.replySessionsDir ?? (lanRunningUnderTest() ? undefined : SESSIONS_DIR);
          // Antigravity's hooks or OpenCode 2.x's resident plugin take the queue (replyRoute).
          if ((agent !== "antigravity" && agent !== "opencode") || !dir) {
            // An honest refusal, not silence: the phone re-sends a message until it sees a receipt, so
            // without one its bubble says "Sending…" forever. `x` for a message this daemon can never
            // deliver (a receipt already there — a re-send — is left as it is).
            const mid = replyMessageId(payload.mid);
            if (dir && mid && payload.kind === "send-message" && !await receiptOf(dir, payload.sessionId, mid)) {
              await writeReceipt(dir, payload.sessionId, mid, "x");
              await (deps.publishRepliesFn ?? ((id: string, d: string) => publishReplyReceipts(config, id, d)))(payload.sessionId, dir).catch(() => {});
            }
            traceFocus(deps, { ...base, agent, result: "unsupported" as FocusTraceResult });
            continue;
          }
          const result = await handleReplyCommand(
            payload.kind as "send-message" | "cancel-message", payload.sessionId, entry.rec,
            payload, { sessionsDir: dir, now, ...deps.replyDeps },
          );
          // Every outcome but a malformed one changed (or re-confirms) a receipt the phone waits on.
          if (result !== "malformed") {
            await (deps.publishRepliesFn ?? ((id: string, d: string) => publishReplyReceipts(config, id, d)))(payload.sessionId, dir).catch(() => {});
          }
          traceFocus(deps, { ...base, agent, result, mid: payload.mid });
          continue;
        }
        if (!adapter.locateTuiPid) {
          traceFocus(deps, { ...base, agent, result: "unsupported" as FocusTraceResult });
          continue;
        }
        let reason: LocateTuiReason | undefined;
        const pid = await adapter.locateTuiPid(
          { sessionId: payload.sessionId, record: entry.rec },
          { note: (r) => { reason = r; } },
        );
        if (typeof pid !== "number" || !Number.isFinite(pid)) {
          const result: FocusTraceResult = reason === "ambiguous" ? "ambiguous" : "no-candidate";
          traceFocus(deps, { ...base, agent, result, reason: reason ?? "no-candidate" });
          continue;
        }
        const outcome = await focus(pid, { agent, record: entry.rec, sessionId: payload.sessionId });
        if (outcome.ok) {
          focused += 1;
          const releasedTuiInput = await releaseFocusedTuiUserInputHold(
            config, payload.sessionId, now, deps,
          ).catch(() => false);
          traceFocus(deps, {
            ...base, agent, pid, result: "focused" as FocusTraceResult, via: outcome.via,
            reason: outcome.reason ?? reason, ...(releasedTuiInput ? { releasedTuiInput: true } : {}),
          });
          continue;
        }
        const result: FocusTraceResult = outcome.reason === "herdr-ambiguous"
          ? "ambiguous"
          : outcome.reason === "osascript-failed"
          ? "osascript-failed"
          : outcome.reason === "unsupported" ? "unsupported" : "no-candidate";
        const focusReason = outcome.reason === "herdr-cli-failed" || outcome.reason === "herdr-ambiguous"
          ? outcome.reason
          : reason;
        traceFocus(deps, { ...base, agent, pid, result, why: outcome.reason, reason: focusReason });
      } catch {
        traceFocus(deps, { ...base, result: "no-candidate" as FocusTraceResult, why: "error" });
      }
    }
    return focused;
  } catch {
    return 0; // a command must never derail the sweep
  }
}

// --- LAN command intake (phone → Mac, direct, same network) ------------------------------------
//
// The SECOND delivery channel for the exact same sealed commands. The phone dispatches both legs in
// parallel with the SAME ciphertext, so whichever arrives first wins and the loser is dropped by the
// inner-nonce replay check in drainCommands (step 6) — which is why nothing here re-validates the blob:
// a second dedupe on command content would only be a second thing to get wrong.
//
// CONCURRENCY (verified against drainCommands above, 2026-08-01): the drain is already interleave-safe.
// It takes its work with a synchronous `commandBuffer.splice(...)`, so two drains can never be handed
// the same entry; and BOTH of its check-then-remember pairs (`executedCommandIds.has` → rememberBounded,
// `seenCommandNonces.has` → rememberBounded) are synchronous with no await between the test and the
// insert, so even two copies of one command racing through separate drains resolve to exactly one
// executor and one "replay". The latch below therefore is not a correctness patch — it is a simplicity
// guarantee: with the immediate LAN drain added there are now TWO callers, and serializing them keeps
// the (already fine) reasoning about focus side effects trivially true rather than subtle.

/** Serializes every drainCommands call — the sweep's once-per-tick one and the LAN listener's
 *  immediate one — onto a single chain. Always resolves (drainCommands swallows everything). */
let drainChain: Promise<unknown> = Promise.resolve();

/** Queue a drain behind any in-flight one. Returns the number of commands that focused something. */
export function enqueueDrainCommands(config: Config, deps: DrainCommandsDeps = {}): Promise<number> {
  const run = (): Promise<number> => drainCommands(config, deps);
  const next = drainChain.then(run, run);
  drainChain = next.catch(() => {});
  return next;
}

/** Prefix stamped on the command id of a LAN-delivered command, so the trace line says which channel
 *  delivered it. The id is only ever used for the delivered-twice check (`executedCommandIds`); the
 *  REPLAY bound is the sealed inner nonce, which is identical on both legs — that is precisely what
 *  makes racing the two channels a no-op instead of a double focus. */
export const LAN_COMMAND_ID_PREFIX = "lan:";

/** The listener's command sink. Buffers the still-sealed blob exactly like extractCommands does for the
 *  worker leg, then kicks an IMMEDIATE drain — that one call is the whole latency win (a command no
 *  longer waits for the next 5 s sweep, let alone the next worker round trip).
 *
 *  The returned promise is for TESTS ONLY. The listener wires this in as `onCommand` (a void-returning
 *  sink) and deliberately does NOT await it: the HTTP response must go back the instant the blob is
 *  queued, never after an osascript window raise. It resolves rather than rejects in every case. */
export function acceptLanCommand(command: LanCommand, deps: DrainCommandsDeps = {}): Promise<number> {
  try {
    if (commandBuffer.length >= COMMAND_BUFFER_MAX) return Promise.resolve(0); // the worker leg's bound
    commandBuffer.push({ id: `${LAN_COMMAND_ID_PREFIX}${command.nonce}`, blob: command.blob });
    return enqueueDrainCommands(command.config, deps).catch(() => 0);
  } catch {
    return Promise.resolve(0); // a malformed sink call must never surface anywhere
  }
}

// --- LAN answer intake (phone → Mac, direct, same network) -------------------------------------
//
// The listener has ALREADY stored the sealed answer by the time this runs (the store is what the Claude
// hook's loopback poll and the in-process Codex relay read), so this sink has exactly one job: the
// SPLIT-BRAIN BACKSTOP. The phone dispatches its answer down both legs in parallel; if its worker leg
// failed while its LAN leg succeeded, the worker still holds a `pending` decision record and the island
// keeps showing live Allow/Deny buttons for a prompt that is already answered. Echoing the existing
// blob-free /v1/cc/decision/resolve retires it.
//
// THREE properties this must keep, all of them non-negotiable:
//  - OFF THE REQUEST PATH: the listener calls this and returns immediately; the phone's sealed {"ok":true}
//    never waits for a worker round trip (resolveOnRelay's own ceiling is 15 s).
//  - NEVER THROWS: it runs from an HTTP handler's stack. resolveOnRelay swallows everything; the extra
//    try/catch here covers a synchronous throw before the promise even exists.
//  - NEVER A GONE STRIKE: a 404/410 here means "that record is already gone", which is the NORMAL case
//    when the phone's own worker leg won the race. The gone-strike ladder is a /cc/event (worker
//    AUTHORITY) signal only — structurally so, since this path never calls recordGoneStrike.
//
// The echo can only ever retire a record that is STILL PENDING (the worker gives a phone answer
// precedence over this transition and returns its terminal state untouched), so it cannot destroy an
// answer a hold is mid-poll for. The one degraded case the design accepts: the phone's worker leg AND
// the hold's loopback poll both fail while this echo succeeds — the prompt then falls open to the
// terminal dialog, which is the fail-open outcome, never a misapplied decision.
//
//  - AND IT MUST LOSE THE RACE IT WAS NEVER MEANT TO ENTER (fixed 2026-08-05). The echo above was
//    written as if the phone's worker leg might win; on a real LAN it never does — this machine is one
//    hop away and Cloudflare is a round trip — so the echo landed FIRST on essentially every answer and
//    /v1/cc/decision/resolve stamped the record `superseded` before the phone's own answer could make it
//    `answered`. Two user-visible lies followed, both reported from the field: the phone's worker leg
//    came back 409, and the row's worker-authored `decisionState` (which outranks this phone's local
//    answered-set) rendered "Replaced by a newer request" for the user's OWN successful tap. Waiting
//    LAN_ANSWER_ECHO_DELAY_MS first costs nothing — the worker's answer route is authoritative and a
//    resolve on an already-`answered` record is a documented no-op — and makes this what its name always
//    claimed: a backstop for the failure case, not the first writer in the normal one.

/** How long the echo waits for the phone's own worker leg to settle the record honestly before it steps
 *  in. Comfortably past a normal answer POST plus its first bounded retry, and far inside the worker's
 *  ~30 s poll-liveness sweep (the backstop's own backstop, for a watchdog that dies mid-wait). */
export const LAN_ANSWER_ECHO_DELAY_MS = scaled(5_000, timeScale()); // NOMO_TIME_SCALE: test seam

/** The listener's answer sink. Fire-and-forget: the returned promise is for TESTS ONLY (the listener
 *  wires this in as a void-returning `onAnswer`) and always resolves. */
export function acceptLanAnswer(
  answer: LanAnswerDelivery,
  deps: {
    resolveFn?: (config: Config, requestId: string) => Promise<void>;
    trace?: (event: object) => void;
    /** The backstop's head start for the phone's own worker leg. Tests pass 0. */
    delayMs?: number;
    sleep?: (ms: number) => Promise<void>;
  } = {},
): Promise<void> {
  try {
    const resolve = deps.resolveFn ?? ((config: Config, requestId: string) => resolveOnRelay(config, requestId, fetch));
    const delayMs = deps.delayMs ?? LAN_ANSWER_ECHO_DELAY_MS;
    const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((done) => {
      const timer = setTimeout(done, ms);
      timer.unref?.(); // a pending backstop must never hold the watchdog process open
    }));
    return (delayMs > 0 ? sleep(delayMs) : Promise.resolve())
      .then(() => resolve(answer.config, answer.requestId))
      .catch(() => {
        // Best-effort by design: if this echo ALSO fails, the worker's own ~30 s poll-liveness sweep
        // expires the record. Traced, never surfaced — the daemon's contract is silence.
        traceFocus(deps, { event: "lan", result: "echo-failed", requestId: answer.requestId });
      });
  } catch {
    return Promise.resolve(); // a malformed sink call must never surface anywhere
  }
}

// --- Live session discovery (surfacing a session before its first hook) -----------------------
//
// Codex fires no hook at session OPEN (openai/codex#15269), so the daemon asks every adapter to
// discover live TUIs the hooks can't see yet (adapter.discoverLive; Claude implements none) and POSTs
// a PROVISIONAL row for each — an op:start mirroring the blob a real SessionStart would send when a
// turn is in flight, an op:done "idle" row otherwise (see buildProvisionalBlob/Envelope) — plus a
// provisional session record so the reap/reconcile machinery can retire it. Claude's discoverLive is
// absent, so this whole step no-ops for Claude.

/** The friendly machine name for a POST (config override, else the OS hostname), matching the hook. */
function machineName(config: Config): string {
  return config.machineName ?? hostname().replace(/\.local$/, "");
}

/** A session record plus its id (the filename stem). */
export interface RecordEntry { sessionId: string; rec: SessionRecord }

/** Every session record currently on disk, id + record (provisional and real). Feeds discovery's
 *  known-pid exclusion and the reconcile backstop. Corrupt/half-written files are skipped. */
async function readAllRecordEntries(): Promise<RecordEntry[]> {
  try {
    const files = await readdir(SESSIONS_DIR);
    const out: RecordEntry[] = [];
    for (const f of files) {
      if (!f.endsWith(".json")) continue;
      try { out.push({ sessionId: basename(f, ".json"), rec: JSON.parse(await readFile(`${SESSIONS_DIR}/${f}`, "utf8")) as SessionRecord }); } catch { /* skip */ }
    }
    return out;
  } catch {
    return []; // no sessions dir yet
  }
}

/** Just the records, for discovery's known-pid exclusion. */
async function readAllRecords(): Promise<SessionRecord[]> {
  return (await readAllRecordEntries()).map((e) => e.rec);
}

/** The provisional blob for a discovered session — byte-shaped exactly like buildBlob's output for a
 *  SessionStart (title/machine/label, the adapter's `agent` field; no detail, no turnStartedAt — and
 *  no `model`: unknown at process-scan discovery, and the first real hook's blob self-corrects it —
 *  because a freshly-opened TUI has neither a tool nor a prompt yet). status mirrors the TUI's REAL turn state:
 *  "working" only when a turn is genuinely open, "done" for an idle REPL sitting at its prompt — an
 *  idle TUI advertised as working stuck "Running" on the phone forever (the v0.8.4 idle-TUI fix; see
 *  codexTurnActiveFromTail in adapter.ts). */
export async function buildProvisionalBlob(
  d: DiscoveredSession, machine: string, blobAgentFields: { agent?: AgentKindWire }, e2eKey: Bytes, at?: number,
): Promise<string> {
  // The discovered cwd's LIVE branch. Resolved from `d.cwd` (the discovery has no cached git dir yet —
  // buildProvisionalRecord pins one for every later frame), so a discovered row shows its branch from
  // the very first frame and the real hook that reconciles it away carries the same value.
  const branch = sessionBranch({ cwd: d.cwd });
  // `at` (epoch SECONDS) appended LAST — the OBSERVED discovery time (a process-scan can't know the
  // TUI's real last-activity, so "now" is the honest value). OMITTED when the caller has none.
  const base = {
    status: d.idle === true ? "done" : "working", title: d.title ?? "", machine, label: d.label, ...blobAgentFields,
    ...(typeof at === "number" && Number.isFinite(at) ? { at } : {}),
    // The discovered cwd's folder key, derived alongside `d.label` from the SAME path (adapter.ts's
    // discoverLive), in the slot every other producer uses. The provisional therefore lands on the
    // right folder card immediately, and the real hook that reconciles it away carries the identical
    // key — so the row never jumps cards on reconcile. Omitted when the cwd could not be read.
    ...(typeof d.folderKey === "string" && d.folderKey.length > 0 ? { folderKey: d.folderKey } : {}),
    ...(branch ? { branch } : {}),
    ...sidField(d.sessionId),
  };
  const dbg = appendCodexBridgeMarker(blobAgentFields.agent === "codex" ? formatPlanPickerDebug({
    event: "discover", classifier: d.idle === true ? "done" : "work", marker: "0", by: "wd",
  }) : undefined, codexBridgeIsDown());
  return encryptBlob(e2eKey, appendFittedPlanAndDebug(base, undefined, dbg));
}

/** The provisional envelope. An in-flight TUI mirrors a real SessionStart (op:start); an IDLE one is
 *  advertised as an already-finished row (op:done — the same op/prio a real Stop posts, so the worker's
 *  done-is-terminal semantics apply and the row never re-arms the island). Both carry the blob. */
export function buildProvisionalEnvelope(sessionId: string, blob: string, now: number, idle: boolean): object {
  return { v: 2, sessionId, op: idle ? "done" : "start", prio: 0, ts: now, blob };
}

/** The provisional op:start envelope — the same v2 shape the hook POSTs for a real SessionStart.
 *  (The in-flight arm of buildProvisionalEnvelope; kept for existing callers/tests.) */
export function buildStartEnvelope(sessionId: string, blob: string, now: number): object {
  return buildProvisionalEnvelope(sessionId, blob, now, false);
}

/** The provisional session record the discovery step persists (0600) so the daemon can reap it on pid
 *  death and the hook (or the sweep backstop) can reconcile it away. `provisional:true` is what marks
 *  it; `pid` is the discovered TUI process; agent rides via the adapter's blobAgentFields (omitted for
 *  claude), keeping this free of an inline `agent === …` branch. For an in-flight TUI, lastEvent/op
 *  mirror trackSession's fresh-start bookkeeping so a heartbeat/reap treats it like any other start;
 *  for an IDLE one they mirror a posted done (op:"done" + sentDone) so the interrupt/heartbeat/idle
 *  nets all treat it as finished — exactly what was advertised. The discovery title (cwd basename) is
 *  cached like trackSession's, so a later corrective done never regresses to title:"" (v0.8.3 rule). */
export function buildProvisionalRecord(
  d: DiscoveredSession, machine: string, blob: string, blobAgentFields: { agent?: AgentKindWire }, now: number,
  pairingId?: string, idle = false,
): SessionRecord {
  // The git dir of the discovered cwd, resolved ONCE here and pinned like the folder key: every later
  // corrective this daemon rebuilds from the record then re-reads HEAD directly instead of walking the
  // tree again. Undefined when the cwd is unknown or outside a repo — the key is then omitted.
  const gitDir = resolveGitDir(d.cwd);
  return {
    pid: d.pid,
    machine,
    label: d.label,
    // Pinned on the provisional exactly as trackSession pins it on a real record, so the sweep's own
    // correctives (which rebuild from the record) keep the folder card the provisional advertised.
    ...(typeof d.folderKey === "string" && d.folderKey.length > 0 ? { folderKey: d.folderKey } : {}),
    // The same pin for the branch's source paths (LOCAL ONLY — neither ever enters a blob). `cwd` is
    // deliberately its own field rather than a re-read of `tuiCwd` below: that one is TUI-correlation
    // evidence with its own lifecycle, while this is the folder identity every blob producer resolves
    // the live branch from, and the two must not become each other's implicit contract.
    ...(typeof d.cwd === "string" && d.cwd.length > 0 ? { cwd: d.cwd } : {}),
    ...(gitDir ? { gitDir } : {}),
    ts: now,
    lastEvent: idle ? "done" : "sessionStart",
    op: idle ? "done" : "start",
    ...(idle ? { sentDone: true } : {}),
    prio: 0,
    blob,
    provisional: true,
    ...(typeof d.cwd === "string" && d.cwd.length > 0 ? { tuiCwd: d.cwd } : {}),
    ...(typeof d.startedAt === "number" && Number.isFinite(d.startedAt) ? { tuiStartedAt: d.startedAt } : {}),
    ...(typeof d.title === "string" && d.title.length > 0 ? { title: d.title } : {}),
    ...blobAgentFields,
    ...(blobAgentFields.agent === "codex" ? { dbg: appendCodexBridgeMarker(formatPlanPickerDebug({
      event: "discover", classifier: idle ? "done" : "work", marker: "0", by: "wd",
    }), codexBridgeIsDown()) } : {}),
    // Stamp the pairing this blob was sealed under so the heartbeat's key-rotation guard can prove
    // the blob is still decryptable (see buildHeartbeatEnvelope). Omitted only when unknown.
    ...(typeof pairingId === "string" && pairingId.length > 0 ? { pairingId } : {}),
  };
}

/** Injectable side-effect seams for the discovery step, so it's testable without real fs/network. */
export interface DiscoverDeps {
  adapters?: AgentAdapter[];
  post?: (body: object, detail?: PostDetail) => Promise<PostOutcome>;
  readRecords?: () => Promise<SessionRecord[]>;
  writeRecord?: (sessionId: string, rec: SessionRecord) => Promise<void>;
  now?: () => number;
  trace?: (event: object) => void;
}

/** One discovery pass: for every adapter that implements discoverLive, surface the live TUIs the hooks
 *  can't see yet as PROVISIONAL sessions. Each new one is POSTed per its turn state — op:start
 *  ("working") for an in-flight turn, op:done ("done") for an idle REPL (see buildProvisionalEnvelope);
 *  the provisional record is persisted on every outcome except `revoked` (see the NOM-173 note at the
 *  write). Best-effort throughout: a discoverLive throw or a POST failure never derails the sweep. No-ops entirely when no adapter implements discoverLive (Claude) or no TUI
 *  is found. */
export async function discoverLiveSessions(config: Config, deps: DiscoverDeps = {}): Promise<void> {
  const adapters = deps.adapters ?? allAdapters;
  const post = deps.post ?? ((body: object, detail?: PostDetail) => postEvent(config, body, { detail }));
  const readRecords = deps.readRecords ?? readAllRecords;
  const writeRecord = deps.writeRecord
    ?? ((sessionId: string, rec: SessionRecord) => atomicWrite(`${SESSIONS_DIR}/${sessionId}.json`, JSON.stringify(rec), 0o600));
  const now = deps.now ?? Date.now;
  const machine = machineName(config);
  const known = await readRecords();
  for (const adapter of adapters) {
    if (!adapter.discoverLive) continue;
    let discovered: DiscoveredSession[];
    try {
      discovered = await adapter.discoverLive(known);
    } catch {
      continue; // a scan failure must never derail the sweep
    }
    for (const d of discovered) {
      const ts = now();
      const idle = d.idle === true;
      const blob = await buildProvisionalBlob(d, machine, adapter.blobAgentFields, config.e2eKey, Math.floor(ts / 1000));
      const detail: PostDetail = {};
      const outcome = await post(buildProvisionalEnvelope(d.sessionId, blob, ts, idle), detail);
      traceFocus(deps, {
        event: "provisional-create", sessionId: d.sessionId, op: idle ? "done" : "start", outcome,
        status: detail.status, error: detail.error, ms: detail.ms,
      });
      // NOM-173: a non-2xx is NOT proof the start missed the worker. On a slow link the POST is abandoned
      // at the 2 s budget after the worker already stored the "working" row (measured from mainland China:
      // 5 of 6 discovery starts timed out yet landed). This record is the ONLY handle the hook reconcile,
      // the sweep backstop and the pid-death reap use to send that row its end. Skip it and the real hook
      // makes the pid "known", discovery never retries, and the row stays up until the worker's 1 h sweep.
      // So persist on every outcome but `revoked` (pairing gone). If the start truly never landed, the
      // later end is a harmless 200 no-op, and a working record's heartbeat restates the start.
      // ponytail: assumes an abandoned start is stored before its end (sent ≥ one POST later) reaches the
      // worker; a worker-side tombstone would close that gap if a trace ever shows it.
      if (outcome === "revoked") continue;
      await writeRecord(d.sessionId, buildProvisionalRecord(d, machine, blob, adapter.blobAgentFields, ts, config.pairingId, idle));
    }
  }
}

/** The agent a record belongs to — agentKindOf, the same rule adapterFor applies (missing or empty →
 *  claude). WIRE-wide: a record this daemon rebuilds may have been written by a NEWER peer install whose
 *  agent kinds this build does not know, and that literal must reach adapterFor intact. */
function recordAgent(record: SessionRecord): AgentKindWire {
  return agentKindOf(record.agent);
}

/** The sentinel ids of PROVISIONAL records whose pid is now also held by a REAL (non-provisional) record
 *  of a DISCOVERY-CAPABLE agent — i.e. the real hook fired but the hook's own reconcile didn't run
 *  (unpaired at hook time, or a race). Equality on pid: a real record's pid and its provisional's pid are
 *  the same TUI process.
 *
 *  "Discovery-capable" is read off the adapter registry (adapter.discoverLive present) rather than
 *  hardcoding `agent === "codex"` — provisionals only EXIST for agents that implement discoverLive, so
 *  keying on the same seam means a future discovery-capable agent reconciles for free and the daemon keeps
 *  its no-inline-agent-branch discipline. Today only codex implements it, so the set is identical. Pure;
 *  the registry is injectable for tests. */
export function provisionalsCoveredByReal(entries: RecordEntry[], adapters: AgentAdapter[] = allAdapters): string[] {
  const discoveryCapable = new Set(adapters.filter((a) => typeof a.discoverLive === "function").map((a) => a.kind));
  const realPids = new Set(
    entries
      .filter((e) => e.rec.provisional !== true && discoveryCapable.has(recordAgent(e.rec)) && typeof e.rec.pid === "number")
      .map((e) => e.rec.pid),
  );
  return entries
    .filter((e) => e.rec.provisional === true && typeof e.rec.pid === "number" && realPids.has(e.rec.pid))
    .map((e) => e.sessionId);
}

/** Injectable seams for the sweep-side provisional reconcile, so it's testable without fs/network. */
export interface SweepReconcileDeps {
  post?: (body: object, detail?: PostDetail) => Promise<PostOutcome>;
  trace?: (event: object) => void;
  readEntries?: () => Promise<RecordEntry[]>;
  deleteRecord?: (sessionId: string) => Promise<void>;
  /** The adapter registry that decides which agents are discovery-capable (see provisionalsCoveredByReal). */
  adapters?: AgentAdapter[];
  now?: () => number;
}

/** BACKSTOP for the hook's own reconcile: end + delete any provisional whose codex TUI now has a real
 *  session record. Covers the case where the hook couldn't reconcile (it was unpaired when it fired, or
 *  raced the discovery write). POSTs an op:end (worker reuses the last blob) and deletes the provisional
 *  only on a delivered POST — a failed POST leaves it for the next sweep. Best-effort. */
export async function reconcileProvisionalsSweep(config: Config, deps: SweepReconcileDeps = {}): Promise<void> {
  const post = deps.post ?? ((body: object, detail?: PostDetail) => postEvent(config, body, { detail }));
  const readEntries = deps.readEntries ?? readAllRecordEntries;
  const deleteRecord = deps.deleteRecord ?? ((sessionId: string) => unlink(`${SESSIONS_DIR}/${sessionId}.json`).catch(() => {}));
  const now = deps.now ?? Date.now;
  const entries = await readEntries();
  for (const sessionId of provisionalsCoveredByReal(entries, deps.adapters ?? allAdapters)) {
    const detail: PostDetail = {};
    const outcome = await post(buildEndEnvelope(sessionId, now()), detail);
    traceFocus(deps, { event: "provisional-end", sessionId, by: "sweep", outcome, status: detail.status, error: detail.error, ms: detail.ms });
    if (outcome === "delivered") await deleteRecord(sessionId);
  }
}

// --- The live-decision-hold gate shared by every corrective that POSTs an op:"done" -------------
//
// WHY. A blocking permission hook holds the terminal dialog open and polls for the phone's Allow/Deny;
// while it does, the sealed `decisionPending` card it POSTed is the session's true state. The worker
// stores that card, and the `permissionRequestId` the phone answers with rides INSIDE the sealed blob —
// so any op:"done" frame delivered mid-hold overwrites the card, the phone recomputes the row as a plain
// needsAttention, and the approval becomes unanswerable from the app (the yellow hand only NOTIFIES;
// only the violet card offers Allow/Deny). Field report 2026-08-09: a corrective done landed 12.0 s into
// a hold that was still polling, and the prompt could then only be answered at the Mac.
//
// WHY THE CORRECTIVES CANNOT SEE IT. Every net in this file reads the session RECORD, and a record
// mid-hold is byte-for-byte indistinguishable from an abandoned needsAttention: the permission hook never
// writes the record, and CC's own `Notification` hook stamps the same prio:1/needsAttention it would
// stamp for a prompt nobody is watching. The `.hold` marker beside the record is the missing fact.
//
// ONE PREDICATE, NOT A SECOND NOTION OF LIVENESS. `stateHoldLive` is how the LAN state feed already
// decides this exact question (marker present with a blob, HOLDER pid alive, inside
// STATE_HOLD_MAX_AGE_MS), so the gate is that predicate and nothing else — a divergent local rule would
// be a second bug waiting to disagree with the frame the phone is rendering.
//
// A STALE MARKER SUPPRESSES NOTHING. `clearDecisionHold` runs from the hook's `finally`, which a SIGKILL
// (or the SIGTERM a closed terminal sends) never reaches, so killed hooks leak markers — three were
// found on the reporter's disk, one four days old (see pruneStaleDecisionHolds). Because liveness
// requires the holder pid to still exist, a leaked marker gates nothing and a genuinely interrupted
// session still settles. That is the property that keeps this fix from trading a P0 for a stuck row.
//
// SUPPRESSION IS A DEFERRAL, NOT A DECISION. Nothing is written when the gate closes — no record
// rewrite, no `doneAttempts` bump — so the corrective is simply re-derived from disk next sweep. The
// moment the hold clears, the same net reaches the same conclusion and delivers it.

/** The two probes the hold gate needs, injectable so each corrective's tests can drive it with no real
 *  marker and no real process (the same seam pair DrainCommandsDeps exposes for Open-on-Mac's release). */
export interface DecisionHoldGateDeps {
  /** Read the `.hold` marker beside this session's record. */
  readDecisionHoldFn?: (sessionId: string) => Promise<DecisionHold | null>;
  /** Is the HOLDING hook's pid still alive? */
  holdPidAliveFn?: (pid: number) => boolean;
}

/** Is a remote-approval prompt for this session LIVE right now — i.e. is there a phone-answerable card
 *  that an op:"done" would overwrite?
 *
 *  FAILS OPEN (false) on any error, deliberately: failing open restores the pre-gate behavior, whereas
 *  failing closed on an unreadable directory would suppress every corrective on the machine. */
export async function decisionHoldIsLive(
  sessionId: string, now: number, deps: DecisionHoldGateDeps = {},
): Promise<boolean> {
  try {
    const readHold = deps.readDecisionHoldFn ?? (
      // Under `bun test` the default must never read the DEVELOPER's real session directory — the same
      // guard releaseFocusedTuiUserInputHold's seam uses. Tests inject the reader.
      lanRunningUnderTest() ? async () => null : (id: string) => readDecisionHoldAt(SESSIONS_DIR, id)
    );
    const hold = await readHold(sessionId);
    const alive = hold && typeof hold.pid === "number"
      ? (deps.holdPidAliveFn ?? pidAlive)(hold.pid)
      : false;
    return stateHoldLive(hold, alive, now);
  } catch {
    return false;
  }
}

// --- Transcript interrupt recovery net -------------------------------------------------------
//
// An Esc-interrupt or a denied permission fires NO hook (on either agent), so the phone sticks on
// "needs you"/"working" with no corrective event ever POSTed. This watchdog tails the session
// transcript and asks the session's adapter (record.agent, absent → claude) whether its last turn
// was aborted; if so it POSTs a corrective op:done (the worker's done-is-terminal semantics finish
// the session and drop repeats). The two agents' detections are structurally different and live in
// the adapters (adapter.detectInterrupt) — see adapter.ts.

/** How much of the transcript tail to read. The interrupt marker rides the last turn line, so the
 *  final few KB always suffice; a byte-sliced first line just fails JSON.parse and is skipped. */
const INTERRUPT_TAIL_BYTES = 8 * 1024;
/** A `working` session refreshes its ts via hooks every ≤15 s; silence past this means either a
 *  long tool run or an interrupt — the transcript check disambiguates. */
const WORKING_STALE_MS = 20_000;
/** Bound on the interrupt net's corrective-done RETRIES. Once the interrupt is confirmed, a delivered
 *  done settles the session; a failed done bumps record.doneAttempts and retries next sweep. After this
 *  many consecutive FAILED deliveries the pairing is unreachable for this event, so the net stops the
 *  every-5-s re-POST loop and pins the record done LOCALLY (the worker's own one-hour eviction resolves
 *  the phone). 5 sweeps ≈ 25 s of retry covers a normal transient blip without looping forever — the
 *  same "cap retries so a permanently-failing POST can't spin" discipline as the 24 h staleness rule. */
const INTERRUPT_DONE_MAX_ATTEMPTS = 5;

/** Whether the transcript tail shows the last turn was interrupted, for the given agent — a thin
 *  wrapper over the session adapter's detectInterrupt (the two agents' detections differ; see
 *  adapter.ts). Kept exported so the per-agent detection stays unit-testable through "./cc-watchdog".
 *
 *  WIRE-typed on purpose (see AgentKindWire): the only caller reads the agent off a session record a
 *  NEWER peer install may have stamped. An unrecognised kind gets adapterFor's passthrough adapter,
 *  whose detectInterrupt is `false` — we have no transcript format for an agent we do not implement,
 *  so the honest answer is "no interrupt seen", and this net simply declines to correct that session
 *  (its dead-pid reap and staleness eviction are unaffected). Coercing to claude here would run
 *  CLAUDE's marker detection over a foreign transcript and could fire a `done` at a LIVE turn. */
export function tailShowsInterrupt(tail: string, agent: AgentKindWire): boolean {
  return adapterFor(agent).detectInterrupt(tail);
}

/** Gate: should this sweep even open the transcript for a still-ALIVE session? Only when the last
 *  POSTed status was `needsAttention` (checked every sweep — a pending question can be abandoned at
 *  any moment) or `working` gone silent past WORKING_STALE_MS. done/sessionStart are quiet states the
 *  net must not touch, and an empty/absent transcript path is unreadable so it's skipped. */
export function shouldInterruptCheck(record: SessionRecord, now: number): boolean {
  if (typeof record.transcript !== "string" || record.transcript.length === 0) return false;
  if (record.lastEvent === "needsAttention") return true;
  if (record.lastEvent === "working") {
    return typeof record.ts === "number" && now - record.ts > WORKING_STALE_MS;
  }
  return false;
}

/** Injectable side-effect seams for the interrupt net, so its settle/retry logic is testable without
 *  real fs/network. `now` clocks the corrective done's envelope ts + the record rewrite. The hold-gate
 *  seams come from DecisionHoldGateDeps (see decisionHoldIsLive). */
export interface InterruptDeps extends DecisionHoldGateDeps {
  post?: (body: object) => Promise<PostOutcome>;
  readTail?: (path: string, bytes: number) => Promise<string>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  now?: () => number;
  /** Diagnostics seam, mirroring PendingDoneDeps'. Defaults to the session trace (argv-guarded). This
   *  net emitted NOTHING for its whole life, which is why attributing the 2026-08-09 P0 to it needed
   *  inference from the record's shape rather than a log line. */
  trace?: (event: object) => void;
  /** See devinTurnRejected (tests). */
  devinRejectedAt?: (sessionId: string) => number | undefined;
  devinDbMtimeMs?: () => number;
}

/** sessions.db's last write (epoch ms, the db or its WAL, whichever is newer); 0 when unreadable. */
function devinDbMtimeMs(): number {
  const db = devinSessionsDb();
  let m = 0;
  for (const p of [db, `${db}-wal`]) { try { m = Math.max(m, statSync(p).mtimeMs); } catch { /* absent */ } }
  return m;
}

/** How long (whole seconds — Devin's created_at) a rejection must stay the chain head before it counts:
 *  room for a model that did carry on to write its reply (one came 1.1 s after a hook block, verified). */
export const DEVIN_REJECT_SETTLE_S = 3;

/** Did this Devin turn end on a tool the user rejected at Devin's own prompt (devinRejectedAt)? Devin
 *  fires NO Stop after that — the deny-without-Stop case the transcript net covers for Claude. No
 *  quiet window (WORKING_STALE_MS is a transcript heuristic): the chain head is definitive, so the next
 *  sweep settles it once the rejection is DEVIN_REJECT_SETTLE_S old. Gated to needsAttention/working and
 *  to a sessions.db written since the row's last event: an idle Devin writes nothing, so a long-open
 *  prompt costs a stat per sweep, not a query. The rejection must postdate that event (whole seconds) —
 *  an older one belongs to a previous turn, and a new prompt's hook always postdates it. */
export function devinTurnRejected(
  sessionId: string, record: SessionRecord, now: number,
  rejectedAt: (sessionId: string) => number | undefined = devinRejectedAt,
  dbMtimeMs: () => number = devinDbMtimeMs,
): boolean {
  if (record.lastEvent !== "needsAttention" && record.lastEvent !== "working") return false;
  if (typeof record.ts !== "number" || dbMtimeMs() < record.ts) return false;
  const at = rejectedAt(sessionId);
  return at !== undefined && at >= Math.floor(record.ts / 1000) && Math.floor(now / 1000) - at >= DEVIN_REJECT_SETTLE_S;
}

/** The record the interrupt net pins when its corrective done is settled (delivered, or capped locally).
 *
 *  `prio: 0` IS THE FIX FOR A SECOND, LATENT DEFECT. This pin is reached from a `needsAttention` record —
 *  op:"update"/prio:1 — and the old spread `{ ...record, op: "done" }` carried that prio:1 onto a TERMINAL
 *  record, which is self-contradictory: buildDoneEnvelope hard-codes prio:0, so the frame the worker was
 *  handed and the record left on disk disagreed about the same event. Two readers of `record.prio` then
 *  read the stale attention marker off a finished row: lanFrameContent (core/lan-frames.ts) shipped a
 *  contradictory op:"done"/prio:1 LAN frame, and — because it gates `attentionKind` on exactly that
 *  prio — re-attached the finished episode's question discriminator to it. Stamping prio:0 makes the
 *  record say what the wire says. It cannot resurrect anything: nothing anywhere keys "show the card" on
 *  prio:0, and every guard that keys on prio:1 (settleDecisionHoldRecordAt, isWaitingSession,
 *  computeSessionState's needsAttention rung) already short-circuits on the terminal `done` this pin sets. */
function doneSettledRecord(record: SessionRecord): SessionRecord {
  return { ...record, lastEvent: "done", sentDone: true, op: "done", prio: 0, doneAttempts: undefined };
}

/** The interrupt recovery net for one still-alive session. Gated by shouldInterruptCheck, then it tails
 *  the transcript and, if the last real turn line reads "interrupted by user", the session is DECIDED
 *  done — the only remaining question is delivery. It POSTs a corrective op:done and settles the record
 *  so the net can neither re-fire forever nor let the heartbeat re-raise the stale needsAttention blob:
 *   - delivered → pin lastEvent:"done" + sentDone (and CLEAR doneAttempts) so the gate skips it, the
 *                 heartbeat gates off (op:"done"), and the next hook re-arms from a done.
 *   - failed    → BOUNDED retry: bump record.doneAttempts and keep the record for next sweep. While
 *                 doneAttempts > 0 the heartbeat holds off (shouldHeartbeat), so the interrupt net owns
 *                 the session's fate instead of fighting a heartbeat that re-sends needsAttention. Past
 *                 INTERRUPT_DONE_MAX_ATTEMPTS consecutive failures the pairing is unreachable for this
 *                 event, so it stops POSTing and pins the record done LOCALLY (worker eviction resolves
 *                 the phone) — ending the every-sweep flap.
 *  Returns:
 *   - "corrected"   → it delivered a done this sweep → a 2xx landed; the caller counts it delivered and
 *                     must NOT also heartbeat the session.
 *   - "pending"     → the interrupt is confirmed but the done did NOT deliver (retrying, or the retry cap
 *                     was hit and the record was settled locally): NOT delivered, but the caller must
 *                     still skip the heartbeat (the interrupt net owns this session).
 *   - "uncorrected" → nothing to do (gate closed, no interrupt, or the transcript is unreadable).
 *   - "revoked"     → the POST 404'd: the pairing is gone server-side → the caller tears down. */
export async function correctInterrupt(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: InterruptDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object, detail?: PostDetail) => postEvent(config, body, { detail }));
  const readTail = deps.readTail ?? ((p: string, bytes: number) => readSuffix(p, bytes));
  const writeRecord = deps.writeRecord
    // Owner-only (0600), same as the hook's trackSession — the record holds hostname, cwd basename, the
    // session pid, and the absolute transcript path; a rewrite must not widen its permissions.
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const clock = deps.now ?? Date.now;
  try {
    const agent: AgentKindWire = recordAgent(record);
    if (agent === "devin") {
      // Devin keeps no transcript: its sessions.db says whether the turn ended on a rejected tool.
      if (!devinTurnRejected(sessionId, record, now, deps.devinRejectedAt, deps.devinDbMtimeMs)) return "uncorrected";
    } else {
      if (!shouldInterruptCheck(record, now)) return "uncorrected";
      let tail: string;
      try {
        tail = await readTail(record.transcript as string, INTERRUPT_TAIL_BYTES);
      } catch {
        // Transcript missing / unreadable → nothing to check. For codex this also covers a cold rollout
        // that was compressed to `.jsonl.zst` (the plain path is deleted): readSuffix's stat() ENOENTs,
        // we land here, and the session is simply left for its dead-pid reap / staleness eviction.
        return "uncorrected";
      }
      if (!tailShowsInterrupt(tail, agent)) return "uncorrected"; // live turn or no interrupt → leave it
    }
    // THE LIVE-HOLD GATE (see decisionHoldIsLive). A remote approval is open on THIS session, so the
    // interrupt marker in the tail describes an earlier abort, not the prompt the user is looking at —
    // and a done now would overwrite the only frame that carries Allow/Deny. Read here rather than at the
    // gate above so the marker costs one file read per CONFIRMED interrupt instead of one per sweep per
    // parked session. Verdict "uncorrected", not "pending": while the card is up this session is an
    // ordinary parked row, and the waiting heartbeat should keep it fresh exactly as it does any other.
    if (await decisionHoldIsLive(sessionId, now, deps)) {
      traceFocus(deps, { event: "interrupt", sessionId, outcome: "held", delivered: false, held: true });
      return "uncorrected";
    }
    // The interrupt is CONFIRMED from here — the session is decided done regardless of this POST's fate.
    // Bounded against disk AND this process's memory, so a record rewrite that keeps failing (full disk /
    // read-only home) can't reset the counter to zero every sweep and re-POST a doomed done forever.
    const attempts = effectiveDoneAttempts(record, sessionId);
    // Retry exhausted: stop the every-sweep re-POST and pin done LOCALLY so the gate closes and the
    // heartbeat can never re-raise needsAttention. We can't deliver, so the worker's own eviction is the
    // backstop. "pending": interrupt handled (caller skips the heartbeat), not delivered.
    if (attempts >= INTERRUPT_DONE_MAX_ATTEMPTS) {
      try {
        await writeRecord(path, doneSettledRecord(record));
        clearDoneAttempts(sessionId); // pinned done ON DISK → the gate closes; the bound has done its job
      } catch {
        // The pin didn't land, so the gate stays OPEN and this net will be asked again next sweep. KEEP
        // the in-memory count: clearing it here would restart the whole retry cycle every cap, which is
        // exactly the unbounded re-POST spin the memory mirror exists to stop.
      }
      traceFocus(deps, { event: "interrupt", sessionId, outcome: "capped", attempts, delivered: false, held: false });
      return "pending";
    }
    // The interrupt was just detected, so the corrective done's `at` is the OBSERVED now (epoch seconds).
    const doneNow = clock();
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    const outcome = await postWatchdogDone(
      config, sessionId, record, await buildDoneEnvelope(sessionId, record, doneNow, config.e2eKey, agent, Math.floor(doneNow / 1000)),
      post, {}, deps,
    );
    // One line per attempt, whatever happens — the same discipline correctPendingDone follows. Until now
    // this net was completely silent, so "which producer overwrote the decision card?" had to be inferred
    // from the record it left behind (the 2026-08-09 P0). `held` names the gate above either way.
    traceFocus(deps, {
      event: "interrupt", sessionId, outcome, attempts, delivered: outcome === "delivered", held: false,
    });
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    if (outcome === "delivered") {
      // 2xx: pin the session done and CLEAR the retry counter so the gate skips it and the next hook re-arms.
      try { await writeRecord(path, doneSettledRecord(record)); } catch {
        // Rewrite failed — worst case the net re-POSTs a done next sweep, which the worker drops.
      }
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    // Transient failure: persist the incremented attempt counter so the retry is BOUNDED and — because
    // doneAttempts > 0 — the heartbeat holds off (shouldHeartbeat) instead of re-raising needsAttention.
    noteDoneAttempt(sessionId, attempts + 1); // memory-backed bound: holds even if the write below fails
    try { await writeRecord(path, { ...record, doneAttempts: attempts + 1 }); } catch {
      // Counter write failed — next sweep re-detects the interrupt and retries from the same attempt.
    }
    return "pending";
  } catch {
    return "uncorrected";
  }
}

// --- Pending-user-action recovery net (dropped Codex blocking-hook backstop) ------------------
//
// On Codex, needsAttention comes from PermissionRequest for approvals and PreToolUse for the
// request_user_input choice UI. Codex has no upstream Notification event and is known to silently drop
// lifecycle hooks (openai/codex#16430); when either hook drops, the phone never learns the session is
// blocked. This net asks the session's adapter whether the rollout tail shows pending user action and,
// if so, POSTs the same needsAttention envelope as the direct hook path. See adapter.ts
// codexTailPendingApproval for the classifier and its rollout-persistence caveat.

/** Gate: should this sweep open the transcript to look for a pending approval on a still-ALIVE session?
 *  Only when the session's adapter offers the classifier (codex and claude; the other agents have none), the transcript
 *  is readable, and the session is NOT already in a state where a pending approval is meaningless or
 *  already-surfaced: skip when lastEvent is already `needsAttention` (dedup — fire ONCE per pending
 *  episode; the flip below closes the gate) and when the session is `done` (a finished session isn't
 *  awaiting approval). A fresh `sessionStart` or `working` session CAN block on its first/next tool, so
 *  those stay checkable. Pure so the whole matrix is unit-testable. */
export function shouldPendingApprovalCheck(record: SessionRecord, adapter: AgentAdapter): boolean {
  if (!adapter.tailShowsPendingApproval) return false; // agent has no classifier (cursor, antigravity, devin, opencode) → never
  if (typeof record.transcript !== "string" || record.transcript.length === 0) return false;
  if (record.lastEvent === "needsAttention") return false; // already surfaced → dedup
  if (record.lastEvent === "done" || record.op === "done") return false; // finished → not awaiting approval
  return true;
}

/** Injectable side-effect seams for the pending-approval net, so its POST/restamp discipline is testable
 *  without real fs/network — mirrors InterruptDeps / IdleReapDeps. `now` clocks the corrective
 *  needsAttention envelope's ts + its `at`. */
export interface PendingApprovalDeps {
  post?: (body: object) => Promise<PostOutcome>;
  readTail?: (path: string, bytes: number) => Promise<string>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  now?: () => number;
}

/** The pending-approval recovery net for one still-alive session. Gated by shouldPendingApprovalCheck,
 *  then it tails the rollout and, if the tail shows a pending approval, POSTs a corrective op:update /
 *  needsAttention (the same envelope a real PermissionRequest hook produces). On a 2xx it rewrites the
 *  session file with lastEvent:"needsAttention" so this net fires ONCE per pending episode (the gate now
 *  skips it) and the interrupt-recovery net picks the session up (shouldInterruptCheck keys on
 *  needsAttention, so an Esc/deny that follows still gets a corrective done). A non-2xx / network
 *  failure leaves the file untouched for the next sweep. SCOPE: this net only OPENS the blocked state —
 *  it deliberately does NOT synthesize a `working` update when the pending approval later resolves; the
 *  next real hook (or the notify `done` backstop) is what clears needsAttention. Returns:
 *   - "corrected"   → it POSTed a needsAttention this sweep → the caller must NOT also heartbeat it.
 *   - "uncorrected" → nothing to do (gate closed, no pending approval, or a transient failed POST).
 *   - "revoked"     → the POST 404'd: the pairing is gone server-side → the caller tears down. */
export async function correctPendingApproval(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: PendingApprovalDeps = {},
): Promise<"corrected" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object) => postEvent(config, body));
  const readTail = deps.readTail ?? ((p: string, bytes: number) => readSuffix(p, bytes));
  const writeRecord = deps.writeRecord
    // Owner-only (0600), like the hook's trackSession / the interrupt net's rewrite — the record holds
    // hostname, cwd basename, the session pid, and the absolute transcript path.
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const clock = deps.now ?? Date.now;
  try {
    const agent: AgentKindWire = recordAgent(record);
    const adapter = adapterFor(agent);
    if (!shouldPendingApprovalCheck(record, adapter)) return "uncorrected";
    let tail: string;
    try {
      tail = await readTail(record.transcript as string, INTERRUPT_TAIL_BYTES);
    } catch {
      return "uncorrected"; // transcript missing / cold-compressed → nothing to check
    }
    if (!adapter.tailShowsPendingApproval!(tail)) return "uncorrected"; // no pending approval → leave it
    const detail = adapter.tailPendingAttentionDetail?.(tail);
    const attentionKind = adapter.tailPendingAttentionKind?.(tail);
    // Just-detected block → `at` is the OBSERVED now (epoch seconds).
    const attnNow = clock();
    const envelope = await buildNeedsAttentionEnvelope(
      sessionId, record, attnNow, config.e2eKey, agent, Math.floor(attnNow / 1000), detail, attentionKind,
    ) as Record<string, unknown>;
    const outcome = await post(envelope);
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    if (outcome !== "delivered") return "uncorrected"; // failed POST → keep the file, retry next sweep
    // 2xx: pin the session needsAttention so this net fires once per episode and the interrupt-net
    // watches it. sentDone:false so a later re-arm behaves like a live session, not a re-armed done.
    try {
      const next: SessionRecord = {
        ...record,
        lastEvent: "needsAttention",
        op: "update",
        prio: 1,
        sentDone: false,
        // Heartbeats must repeat the corrective attention frame, not the stale pre-question working blob.
        ...(typeof envelope.blob === "string" ? { blob: envelope.blob } : {}),
        // Write the clear discriminator THROUGH to the record (append-last field, NOM-44 phase 3) so the
        // LAN frames feed labels this recovered episode exactly as the POSTed envelope does. Written
        // unconditionally — `undefined` DROPS the key on stringify (the doneAttempts-clear idiom), which
        // is what keeps a plain approval from inheriting a previous question's marker through the spread.
        attentionKind,
      };
      await writeRecord(path, next);
    } catch {
      // Rewrite failed — worst case the net re-POSTs a needsAttention next sweep, which the worker drops.
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Idle-provisional corrective (a discovery "working" row whose TUI went idle) --------------
//
// A provisional row is hook-less by definition — no Stop will EVER arrive for it — so one advertised
// as "working" while its TUI sits idle at the prompt stays "Running" on the phone indefinitely
// (user-confirmed live repro: an idle `codex` TUI open since 2 AM, its real session stolen by a
// ChatGPT-desktop resume, stuck Running all night as `codex-pid-91986`). Discovery now classifies at
// surface time (see buildProvisionalBlob), and THIS net keeps the verdict honest on later sweeps: a
// provisional still marked working whose TUI no longer has a turn in flight gets ONE corrective
// op:done (cached title — never title:"", the v0.8.3 rule) and its record pinned done so the net
// can't re-fire. Deliberately ONE-WAY (working → done, never back): when the idle TUI later gets a
// real prompt, the REAL hooks fire with the real session id and the reconcile machinery retires the
// provisional — a done→working flip here would race those hooks and resurrect the ghost.

/** Gate: should this sweep probe a still-ALIVE session's TUI for idleness? Only PROVISIONAL records
 *  (hook-fed sessions own their lifecycle — the interrupt/notify nets cover them) of an agent whose
 *  adapter offers the turn-state probe (codex; claude never), not already done (fire ONCE per
 *  provisional — the corrective's rewrite closes the gate), with a probeable pid. Pure. */
export function shouldIdleProvisionalCheck(record: SessionRecord, adapter: AgentAdapter): boolean {
  if (!adapter.pidTurnActive) return false; // agent has no turn-state probe (claude) → never
  if (record.provisional !== true) return false; // real sessions are the hooks'/other nets' business
  if (record.op === "done" || record.lastEvent === "done") return false; // already advertised idle
  if (typeof record.pid !== "number" || !Number.isFinite(record.pid)) return false;
  return true;
}

/** The idle-provisional corrective for one still-alive session. Gated by shouldIdleProvisionalCheck,
 *  then it probes the TUI's rollout tail (adapter.pidTurnActive): a turn genuinely in flight leaves the
 *  working row alone; an idle TUI gets a corrective op:done rebuilt from the record's cached
 *  title/machine/label (buildDoneEnvelope — same envelope the interrupt net posts). On a 2xx the record
 *  is pinned done (lastEvent/op done + sentDone) so this fires once and the heartbeat/interrupt nets
 *  treat it as finished. A transient failure leaves the file untouched for the next sweep. Returns the
 *  same verdict triple as the other nets ("corrected" → the caller must not also heartbeat it). */
async function correctIdleProvisional(config: Config, path: string, sessionId: string, record: SessionRecord): Promise<"corrected" | "uncorrected" | "revoked"> {
  try {
    const agent: AgentKindWire = recordAgent(record);
    const adapter = adapterFor(agent);
    if (!shouldIdleProvisionalCheck(record, adapter)) return "uncorrected";
    let active = false;
    try { active = await adapter.pidTurnActive!(record.pid); } catch { /* idle-biased, like discovery */ }
    if (active) return "uncorrected"; // a turn is open → the working row is honest → leave it
    // TUI just went idle → the done's `at` is the OBSERVED now (epoch seconds).
    const idleNow = Date.now();
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    const outcome = await postWatchdogDone(
      config, sessionId, record, await buildDoneEnvelope(sessionId, record, idleNow, config.e2eKey, agent, Math.floor(idleNow / 1000)),
      (body: object, detail?: PostDetail) => postEvent(config, body, { detail }),
    );
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    if (outcome !== "delivered") return "uncorrected"; // failed POST → keep the file, retry next sweep
    // 2xx: pin the provisional done so the gate closes and the heartbeat can never re-arm "working".
    try {
      const next: SessionRecord = { ...record, lastEvent: "done", sentDone: true, op: "done" };
      // Owner-only (0600), same as every other record rewrite in this file.
      await atomicWrite(path, JSON.stringify(next), 0o600);
    } catch {
      // Rewrite failed — worst case the net re-POSTs a done next sweep, which the worker drops.
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Idle-session reap (a resumed session left alive-but-silent, no Stop ever coming) ----------
//
// Claude Desktop resumes an old session with `claude --resume <id> --replay-user-messages` and keeps the
// process RESIDENT while idle: its SessionStart fires (re-arming the session to "working"), no turn
// follows, and NO Stop ever comes. The dead-pid reaper can't help — the pid is alive — and the PID-gated
// heartbeat below deliberately defeats the worker's one-hour eviction, so the phone would show that session
// "working" FOREVER. This net closes the gap from the one side that knows the turn is over: event-silence.
// When a tracked CLAUDE session has gone event-idle past a generous grace with its pid still alive, it
// gets ONE corrective op:done (the SAME envelope the interrupt net posts) and its record is pinned done —
// re-arming on the session's next real hook exactly like the interrupt net's done.
//
// This covers the resumed-but-never-prompted case verbatim: `claude --resume` (Claude Desktop, or a
// cmux/tmux resume) fires SessionStart — record.lastEvent:"sessionStart" — then zero turns, so record.ts is
// pinned at the resume and nothing ever advances it (heartbeats never rewrite ts). isClaudeIdleReapEligible
// keys on BOTH "working" and "sessionStart", so 30 min after the resume this net reaps it. CRITICALLY the
// reap's done blob freezes `at` at record.ts (the real resume time, hours old) rather than "now", so the
// phone ages the row out instead of showing a freshly-finished session forever (live repro 2026-07-19: a
// cmux-resumed session sat "working/fresh" 7+ h — the worker's lastEventAt only ever saw heartbeat POSTs,
// never a real event, so without a frozen blob `at` the row could never age). IDLE-biased, like the
// codex-side defaults documented in adapter.ts: reaping a session that turns out still-live merely costs
// one frame — its next real hook re-arms it to working — whereas never reaping sticks forever.
//
// v2.3.3 (a dev build number; first released in 2.2.2): a record the hook marked `awaitingPrompt` (a SessionStart with no hook since) does not wait out
// those 30 min — it is the one case where "no turn is running" is KNOWN rather than inferred from
// silence, so the same predicate holds it to CLAUDE_AWAITING_PROMPT_REAP_MS (20 s) instead. The 30-min clock
// remains the backstop for everything else (a dropped Stop, a record from a plugin predating the marker).

/** How long a CLAUDE session may sit event-idle (no REAL hook since record.ts — a heartbeat never rewrites
 *  it) while its pid is alive before the watchdog reaps it with a corrective done. 30 min sits FAR above
 *  any legitimate mid-turn hook gap: tool hooks fire constantly during real work and even a single long
 *  Bash maxes ~10 min, so a 30-min silence means the turn is genuinely over (a resumed-but-idle session,
 *  or a long-finished one whose Stop was dropped). Deliberately ≫ HEARTBEAT_AFTER_MS (5 min): the 5–30 min
 *  window is still heartbeated "working" (a legitimate long tool run / subagent / permission wait), and
 *  only past 30 min does the reap take over. */
const CLAUDE_IDLE_REAP_MS = 1_800_000; // 30 min

/** The same clock for a CLAUDE session that was OPENED but never PROMPTED (record.awaitingPrompt — a
 *  SessionStart with no hook after it; see SessionRecord). There the 30-min grace protects nothing: it
 *  exists to cover a long hook-quiet tool run, and a session that has not taken a prompt has no turn to
 *  be in the middle of. Live repro 2026-10-06: `claude --resume` left at the empty prompt sat "Running"
 *  12+ min (lastEvent "sessionStart", origin.source "resume", pid alive).
 *
 *  CROSS-REPO COUPLING — the value is bounded from ABOVE by the worker, not by taste. The worker
 *  (api-status `server/src/cc.ts`, DONE_ALERT_MIN_TURN_MS = 60_000) stamps turnStartedAtMs = envelope.ts
 *  on the SessionStart's op:start (or an update over a done row) and buzzes "Task finished" + expands
 *  the island for any done whose envelope ts is ≥ 60 s past it. This reap's done is exactly such a done,
 *  so at 60 s EVERY opened-and-left session buzzed. The latest a done can still be DELIVERED is the
 *  last bounded retry: the first eligible sweep starts < threshold + POLL_MS after the open, and
 *  CLAUDE_IDLE_REAP_MAX_ATTEMPTS POSTs go out on consecutive sweeps, so the 5th leaves at
 *  20 + 5 + 4×5 = 45 s (the unit test pins the looser threshold + POLL_MS + MAX_ATTEMPTS × POLL_MS =
 *  50 s < 60 s, so editing any of the three fails loudly). NOT covered by arithmetic: a sweep is POLL_MS
 *  of sleep PLUS its own work, and a failing POST can hold it for its 2 s timeout — one such per sweep
 *  still lands at ~55 s, but several sessions all timing out can push a last-retry delivery past 60 s
 *  and buzz once. Retries only happen while the worker is failing, so that is the accepted residue.
 *
 *  From BELOW: a prompt passed on the command line fires UserPromptSubmit only after every plugin's
 *  SessionStart hooks have returned — normally well under a second, but a slow one elsewhere can eat
 *  seconds. 20 s still clears that in practice, and a wrong guess is cheap and SILENT (under the alert
 *  threshold): one done frame, then the first real hook drops the marker and re-arms the row. */
export const CLAUDE_AWAITING_PROMPT_REAP_MS = 20_000;

/** Bound on the idle-reap's corrective-done RETRIES — the SAME discipline the interrupt net enforces
 *  (INTERRUPT_DONE_MAX_ATTEMPTS). Once a session is reap-DECIDED (idle past the grace) the only question is
 *  delivery: a delivered done settles it; a FAILED done bumps record.doneAttempts and retries next sweep.
 *  After this many consecutive FAILED deliveries the pairing is unreachable for this event, so the reap
 *  stops the every-5-s re-POST loop and pins the record done LOCALLY — advancing it to the terminal state
 *  the RETIRE net keys on (isRetireEligible needs op/lastEvent "done"), so a resumed-idle session whose reap
 *  can't reach the worker still frees its cap slot + retires (record deleted, even OFFLINE) instead of
 *  re-POSTing a doomed done forever with the record frozen at "sessionStart" and RETIRE never firing. 5
 *  sweeps ≈ 25 s absorbs a transient blip without looping — same bound/rationale as INTERRUPT_DONE_MAX_ATTEMPTS. */
export const CLAUDE_IDLE_REAP_MAX_ATTEMPTS = 5;

/** Whether a KEPT (alive) session is an idle CLAUDE session past the reap threshold — the shared predicate
 *  the reap net and the heartbeat guard BOTH key on, so the two always agree (a session the reaper wants to
 *  finish is never simultaneously heartbeated back to "working"). True iff: it's a Claude session, not a
 *  provisional discovery row, its last REAL event was a plain `working` update or a bare `sessionStart` (a
 *  resumed session that fired SessionStart then nothing — never `needsAttention`, which can legitimately sit
 *  >30 min awaiting a permission answer, nor `done`, already finished), and record.ts is older than
 *  CLAUDE_IDLE_REAP_MS — or than CLAUDE_AWAITING_PROMPT_REAP_MS when the hook marked the session
 *  `awaitingPrompt`. The short clock is chosen HERE, inside the one shared predicate and behind the
 *  Claude-only gate, so the reap, all three heartbeats and the transcript veto move to it together and
 *  no other agent can reach it. Pure so the whole matrix is unit-testable.
 *
 *  THE AGENT GATE IS "claude ONLY", never "not codex": this 30-min clock is a HEURISTIC, and every other
 *  agent is excluded because it owns an authoritative end signal instead (codex: discovery /
 *  idle-provisional + the notify backstop; opencode: the plugin's `session.idle` event). Guessing "done"
 *  over one of those is a lie, not a backstop — a quiet-but-live session would be marked finished. */
/** Default transcript-mtime reader for the reap guard: epoch-ms mtime, undefined on any error. */
function transcriptMtimeMsDefault(path: string): number | undefined {
  try { return statSync(path).mtimeMs; } catch { return undefined; }
}

export function isClaudeIdleReapEligible(
  record: SessionRecord, now: number,
  transcriptMtimeMs: (path: string) => number | undefined = transcriptMtimeMsDefault,
): boolean {
  // Cursor joins Claude here, and ONLY here: like Claude its hooks are its sole signal (no discovery,
  // no notify, no resident plugin), so a dropped `stop` — or a row whose owner pid could not be found
  // (CURSOR_UNKNOWN_OWNER_PID) — has nothing else to finish it. It never sets `awaitingPrompt`, so it
  // only ever gets the 30-min clock. Antigravity joins for the same reason, and because its turns can
  // end with NO event (PostInvocation/Stop are skipped on a user interrupt): this clock, with the
  // transcript-mtime veto below, is what settles such a row. Devin joins too: its hooks are its only
  // signal, and a `devin -p` run that rejects a tool ends with SessionEnd and NO Stop.
  const agent = recordAgent(record);
  if (agent !== "claude" && agent !== "cursor" && agent !== "antigravity" && agent !== "devin") return false;
  if (record.provisional === true) return false;
  return idleReapAgeEligible(record, now, transcriptMtimeMs,
    record.awaitingPrompt === true ? CLAUDE_AWAITING_PROMPT_REAP_MS : CLAUDE_IDLE_REAP_MS);
}

/** How long a working Antigravity row must be hook-quiet before its database status may settle it —
 *  room for the turn's own Stop (which Antigravity writes alongside the IDLE status) to land first. */
export const ANTIGRAVITY_SETTLE_GRACE_MS = 10_000;

/** Has an Antigravity turn ended WITHOUT an event? A user interrupt / app Stop skips PostInvocation and
 *  Stop, and a headless auto-deny exits with neither (verified 2026-10, agy 1.4.8) — but Antigravity still
 *  records the conversation as CASCADE_RUN_STATUS_IDLE. True iff ALL of:
 *   - a working antigravity row, hook-quiet for ANTIGRAVITY_SETTLE_GRACE_MS;
 *   - the database says IDLE and NOT `not_fully_idle` — while Antigravity waits on its OWN permission
 *     prompt it says RUNNING + not_fully_idle=1 (verified on real agy 1.4.9, NOM-96), so that wait never
 *     reads as idle;
 *   - the database state was confirmed current AFTER the row's last event (`readAt` > record.ts): a copy
 *     taken before a newer hook can never settle that hook's state;
 *   - the IDLE is THIS turn's: `last_user_input_time` (when known) is this turn's prompt, and either
 *     `last_modified_time` is at/after the row's last event or that prompt is (a Stop flips the status
 *     WITHOUT bumping last_modified_time, which stays ~0.6 s BEFORE the PreInvocation stamp — field case
 *     01e48c30). A previous turn's IDLE never counts; an unparseable time never counts (the 30-min reap
 *     remains). A dead `agy` CLI OWNER is antigravityOwnerGone's case. */
export function antigravityRunSettled(
  sessionId: string, record: SessionRecord, now: number,
  probe: (sessionId: string, transcriptPath?: string) => AntigravityRunState | undefined = antigravityRunStatus,
): boolean {
  if (recordAgent(record) !== "antigravity") return false;
  if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart") return false;
  if (typeof record.ts !== "number" || now - record.ts < ANTIGRAVITY_SETTLE_GRACE_MS) return false;
  const run = probe(sessionId, typeof record.transcript === "string" && record.transcript ? record.transcript : undefined);
  if (run?.status !== "CASCADE_RUN_STATUS_IDLE" || run.notFullyIdle === true) return false;
  if (!(run.readAt > record.ts)) return false;
  const thisTurnInput = typeof run.lastUserInputMs === "number" && typeof record.turnStartedAt === "number" &&
    run.lastUserInputMs >= record.turnStartedAt * 1000 - ANTIGRAVITY_TURN_INPUT_SLACK_MS;
  if (typeof run.lastUserInputMs === "number" && typeof record.turnStartedAt === "number" && !thisTurnInput) return false;
  return (typeof run.lastModifiedMs === "number" && run.lastModifiedMs >= record.ts) || thisTurnInput;
}

/** How far before the turn's (whole-second) `turnStartedAt` its prompt's `last_user_input_time` may sit. */
const ANTIGRAVITY_TURN_INPUT_SLACK_MS = 5_000;

/** Is something about to continue this Antigravity turn, so a DB IDLE must not settle it? A phone Stop
 *  flag is pending (the hook's interrupt path owns that settle — never double-post), a Stop hook just
 *  answered `continue` for a queued reply (the next invocation is starting), or a resumed run has not
 *  reached its first step yet (`w` receipts). Never reads the developer's real dir under `bun test`. */
export async function antigravityTurnContinuing(sessionId: string, now: number, dir: string = SESSIONS_DIR): Promise<boolean> {
  if (dir === SESSIONS_DIR && lanRunningUnderTest()) return false;
  try {
    if (await antigravityStopRequested(dir, sessionId, now)) return true;
    if (await nudgedRecently(dir, sessionId, now)) return true;
    return Object.values(await readReceipts(dir, sessionId)).includes("w");
  } catch { return true; } // unreadable → not provably idle
}

/** How often working Antigravity rows get their DB-IDLE settle check between sweeps. A sweep that POSTs
 *  for several sessions can take a minute (each POST ~2 s), so an app Stop otherwise waited that long. */
export const ANTIGRAVITY_SETTLE_TICK_MS = scaled(10_000, timeScale()); // NOMO_TIME_SCALE: test seam

/** One settle tick: every working Antigravity row runs the SAME idle reap the sweep runs (every guard
 *  included). No working row → one readdir and nothing else; the run-status read behind it is one stat
 *  pair per data dir, plus a temp copy only when the database changed. Returns the active row count. */
export async function antigravitySettleTick(
  config: Config, deps: { dir?: string; now?: () => number; reap?: typeof correctIdleClaude } = {},
): Promise<number> {
  const dir = deps.dir ?? SESSIONS_DIR;
  let files: string[] = [];
  try { files = await readdir(dir); } catch { return 0; }
  let active = 0;
  for (const file of files) {
    if (!file.endsWith(".json")) continue;
    const path = `${dir}/${file}`;
    const record = await readRecordAt(path);
    if (!record || recordAgent(record) !== "antigravity" || isDoneState(record)) continue;
    if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart") continue;
    active++;
    await (deps.reap ?? correctIdleClaude)(config, path, basename(file, ".json"), record, (deps.now ?? Date.now)()).catch(() => "uncorrected");
  }
  return active;
}

/** Has a non-done `agy` CLI row lost its owner? classifySession keeps such a row (see there), so the
 *  idle reap settles it done at once — the same done a Stop would have left. */
export function antigravityOwnerGone(record: SessionRecord, alive: (pid: number) => boolean = pidAlive): boolean {
  return recordAgent(record) === "antigravity" && !isDoneState(record) &&
    antigravitySurface(record.transcript) === "cli" && typeof record.pid === "number" && !alive(record.pid);
}

/** Shared clock/transcript half of idle reaping. Agent ownership stays outside: Claude's process is
 * authoritative directly; Codex must first correlate a real TUI and prove the exact rollout idle.
 * `idleMs` is the silence both clocks are held to; only the Claude gate above ever shortens it. */
function idleReapAgeEligible(
  record: SessionRecord, now: number,
  transcriptMtimeMs: (path: string) => number | undefined = transcriptMtimeMsDefault,
  idleMs: number = CLAUDE_IDLE_REAP_MS,
): boolean {
  if (record.lastEvent !== "working" && record.lastEvent !== "sessionStart") return false;
  if (typeof record.ts !== "number") return false;
  if (now - record.ts < idleMs) return false;
  // Transcript-liveness veto: record.ts only advances on real hooks, but CC streams the turn into the
  // session JSONL continuously — a transcript written within the reap window means the turn is alive
  // (long tool run / subagent fan-out), so reaping it "done" would be a lie. Any stat failure falls
  // back to the pre-guard behavior (eligible): the guard can only reduce false reaps, never add them.
  if (typeof record.transcript === "string" && record.transcript.length > 0) {
    try {
      const m = transcriptMtimeMs(record.transcript);
      if (typeof m === "number" && Number.isFinite(m) && now - m < idleMs) return false;
    } catch { /* eligible — same as before the guard */ }
  }
  return true;
}

/** Injectable side-effect seams for the idle-session reap, so its settle/retry logic is testable without
 *  real fs/network — mirrors InterruptDeps (including its hold-gate seams). Codex's extra seams enforce
 *  its TUI + exact-rollout proof. */
export interface IdleReapDeps extends DecisionHoldGateDeps {
  post?: (body: object) => Promise<PostOutcome>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  locateTuiPid?: (sessionId: string, record: SessionRecord) => Promise<number | undefined>;
  pidAlive?: (pid: number) => boolean;
  codexTurnActive?: (pid: number, transcriptPath: string) => Promise<boolean>;
  /** Antigravity's recorded run state for a conversation (see antigravityRunSettled). */
  antigravityRunStatus?: (sessionId: string, transcriptPath?: string) => AntigravityRunState | undefined;
  /** See antigravityTurnContinuing (tests). */
  antigravityTurnContinuing?: (sessionId: string, now: number) => Promise<boolean>;
  /** Re-reads the record from disk immediately before the POST and before every write (see the
   *  stale-snapshot guard at the top of this file). Defaults to a real read. */
  readRecord?: (path: string) => Promise<SessionRecord | null>;
  now?: () => number;
}

/** The idle reap for one still-alive session. Claude retains isClaudeIdleReapEligible's historical
 *  event/transcript clock. Codex additionally requires a correlated live TUI and a readable exact rollout
 *  proving the turn is idle. Once gated — exactly like the interrupt net (correctInterrupt) — the session
 *  is DECIDED done and the only remaining question is
 *  delivery. It POSTs a corrective op:done (buildDoneEnvelope, the SAME envelope the interrupt net posts,
 *  with `at` FROZEN at record.ts so an hours-idle resumed session ages out rather than looking freshly
 *  finished) and settles the record so the reap can neither re-fire forever nor let the heartbeat re-raise
 *  "working":
 *   - delivered → pin lastEvent:"done" + sentDone + op:"done" (and CLEAR doneAttempts) so the gate closes,
 *                 the heartbeat gates off, and the next hook re-arms from a done.
 *   - failed    → BOUNDED retry: bump record.doneAttempts and keep the record for next sweep (doneAttempts>0
 *                 also holds the heartbeat off — shouldHeartbeat). Past CLAUDE_IDLE_REAP_MAX_ATTEMPTS the
 *                 pairing is unreachable for THIS event, so it stops POSTing and pins the record done
 *                 LOCALLY — advancing it to the terminal state RETIRE keys on (isRetireEligible), so the
 *                 slot frees + the row retires even OFFLINE instead of re-POSTing a doomed done forever with
 *                 the record stuck at "sessionStart" (the live-observed failure mode). The worker's own
 *                 eviction resolves the phone. A resumed-but-idle session (SessionStart then silence) whose
 *                 reap can't reach the worker now falls all the way through reap → retire on its own.
 *  On the next real hook the pinned sentDone re-arms the session to working, just like the interrupt
 *  net's done. Returns:
 *   - "corrected"   → it delivered a done this sweep (2xx) → the caller counts it delivered and must NOT
 *                     also heartbeat the session.
 *   - "pending"     → reap-decided but the done did NOT deliver (bounded-retrying, or the cap was hit and the
 *                     record was pinned done locally): NOT delivered, but the caller must still skip the
 *                     heartbeat (the reap owns this session this sweep).
 *   - "uncorrected" → not eligible.
 *   - "revoked"     → the POST 404'd: the pairing is gone server-side → the caller tears down. */
export async function correctIdleClaude(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: IdleReapDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  // The sweep and the Antigravity settle tick can reach the same session at once: one reap at a time,
  // so a done is never POSTed twice.
  if (idleReapInFlight.has(sessionId)) return "uncorrected";
  idleReapInFlight.add(sessionId);
  try {
    return await correctIdleOnce(config, path, sessionId, record, now, deps);
  } finally {
    idleReapInFlight.delete(sessionId);
  }
}
const idleReapInFlight = new Set<string>();

async function correctIdleOnce(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: IdleReapDeps,
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object, detail?: PostDetail) => postEvent(config, body, { detail }));
  const writeRecord = deps.writeRecord
    // Owner-only (0600), same as the hook's trackSession / the interrupt net's rewrite.
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const clock = deps.now ?? Date.now;
  // THE STALE-SNAPSHOT GUARD (both agents). `record` is the snapshot the sweep read at its top, and
  // every step below sits behind awaits — the hold gate, Codex's proofs, a POST of up to 2 s. With the
  // awaiting-prompt reap firing seconds after a session opens, the user's FIRST prompt lands in exactly
  // that window, and a blind `{...record, done}` would stamp a turn that just started as finished (and
  // gate every self-heal net off on it). So: re-read before the POST and before each write, and stand
  // down if the record moved. A record that is GONE counts as moved — a SessionEnd deleted it, and
  // writing would resurrect the row. Stricter than pendingDoneSettleWrite's null fallback on purpose:
  // that net is repaying a done a real Stop produced; this one is acting on a guess.
  const reread = deps.readRecord ?? readRecordAt;
  const snapshot = record;
  const unmoved = async (): Promise<boolean> => {
    try {
      const fresh = await reread(path);
      return fresh !== null && !recordMovedSince(snapshot, fresh);
    } catch { return false; }
  };
  try {
    const agent: AgentKindWire = recordAgent(record);
    if (agent === "codex") {
      // Sound Codex equivalent: clock silence alone is insufficient because record.pid may be the
      // immortal app-server and a legitimate long turn can be hook-quiet. Require all three pieces:
      // age + stale rollout mtime, an exact rollout path, and a conservatively correlated LIVE TUI
      // whose exact rollout says no turn is active. Any missing/throwing evidence fails open to tracking.
      if (record.provisional === true || !idleReapAgeEligible(record, now) ||
          typeof record.transcript !== "string" || record.transcript.length === 0) return "uncorrected";
      let tuiPid = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid)
        ? record.tuiPid : undefined;
      if (tuiPid === undefined) {
        const locate = deps.locateTuiPid ?? locateCodexOwnedTui;
        try { tuiPid = await locate(sessionId, record); } catch { return "uncorrected"; }
      }
      if (typeof tuiPid !== "number" || !Number.isFinite(tuiPid) || !(deps.pidAlive ?? pidAlive)(tuiPid)) {
        return "uncorrected";
      }
      const transcript = record.transcript;
      const active = deps.codexTurnActive
        ?? (async (_pid: number, path: string) => {
          // Stricter than discovery's deliberately idle-biased probe: retirement may not translate an
          // unreadable rollout into "idle". Read the exact hook-owned path here and let either IO/stat
          // failure throw into the fail-open catch below.
          const tail = await readSuffix(path, 8 * 1024);
          return codexTurnActiveFromTail(tail, Date.now() - statSync(path).mtimeMs);
        });
      try {
        if (await active(tuiPid, transcript)) return "uncorrected";
      } catch {
        return "uncorrected";
      }
      record = { ...record, tuiPid };
    } else if (agent === "antigravity") {
      // The 30-min clock stays the last resort; Antigravity's own IDLE run status settles it sooner.
      if (!isClaudeIdleReapEligible(record, now) && !antigravityOwnerGone(record, deps.pidAlive)) {
        if (!antigravityRunSettled(sessionId, record, now, deps.antigravityRunStatus)) return "uncorrected";
        if (await (deps.antigravityTurnContinuing ?? antigravityTurnContinuing)(sessionId, now)) return "uncorrected";
      }
    } else if (!isClaudeIdleReapEligible(record, now)) {
      return "uncorrected";
    }
    // THE LIVE-HOLD GATE — the same rule the interrupt net applies (see decisionHoldIsLive): a session
    // with an open Allow/Deny card is not idle, whatever its clocks say. Reachable when the record still
    // reads a long-silent `working`/`sessionStart` mid-hold, i.e. CC's permission `Notification` (which
    // would have written needsAttention, a state this reap already excludes) was dropped. Deferral, never
    // a write: the reap re-derives the same verdict on any later sweep once the hold is gone.
    if (await decisionHoldIsLive(sessionId, now, deps)) return "uncorrected";
    // Bounded against disk AND memory (see effectiveDoneAttempts) — a persistently-failing record write
    // must not reset the reap's retry budget to zero on every sweep.
    const attempts = effectiveDoneAttempts(record, sessionId);
    // Retry exhausted: stop the every-sweep re-POST and pin done LOCALLY so the record reaches the terminal
    // state RETIRE keys on — the resumed-idle session then retires (record deleted, slot freed) even with the
    // worker unreachable, instead of spinning a doomed done forever. "pending": reap handled, not delivered.
    if (attempts >= CLAUDE_IDLE_REAP_MAX_ATTEMPTS) {
      if (!(await unmoved())) return "uncorrected";
      try {
        await writeRecord(path, { ...record, lastEvent: "done", sentDone: true, op: "done", doneAttempts: undefined, awaitingPrompt: undefined });
        clearDoneAttempts(sessionId); // pinned done ON DISK → the gate closes; the bound has done its job
      } catch {
        // Pin didn't land → keep the in-memory count, or the cap would restart the retry cycle forever
        // (see the identical note in correctInterrupt).
      }
      return "pending";
    }
    // The corrective carries the record's agent shape. Codex reaches here only after the stricter
    // TUI+rollout proof above; Claude keeps its historical clock/transcript behavior.
    // The done blob's `at` is FROZEN at the record's last REAL event (record.ts, epoch seconds) — NOT
    // now: this session has been idle for hours (a resumed-but-never-prompted TUI, or a long-finished
    // one whose Stop dropped), so stamping "now" would make the phone show a freshly-finished row that
    // never ages out — the very "eternally fresh" bug this reap exists to kill. record.ts is guaranteed
    // a finite number by isClaudeIdleReapEligible. (envelope `ts` stays now so the worker accepts the frame.)
    if (!(await unmoved())) return "uncorrected"; // a hook landed since the sweep read it → not ours to finish
    const doneNow = clock();
    const envelope = await buildDoneEnvelope(sessionId, record, doneNow, config.e2eKey, agent, Math.floor(record.ts / 1000)) as { blob: string };
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    const outcome = await postWatchdogDone(config, sessionId, record, envelope, post, {}, deps);
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    // A hook landed DURING the POST: write nothing over it. If the done was delivered the worker may
    // briefly show it, and the session's very next hook re-raises working — the hook's record is the truth.
    if (!(await unmoved())) { clearDoneAttempts(sessionId); return "uncorrected"; }
    if (outcome === "delivered") {
      // 2xx: pin the session done and CLEAR the retry counter so the gate closes, the heartbeat can never
      // re-arm "working", and the next real hook re-arms from a done exactly as the interrupt net's rewrite does.
      // `awaitingPrompt` is spent with the reap it triggered (here and in the capped pin above): a done row
      // must not keep claiming a prompt is owed. A later SessionStart sets it afresh.
      // An Antigravity row keeps the done blob: publishReplyReceipts re-sends the record's blob, and the
      // old one still says working.
      const blob = agent === "antigravity" ? { blob: envelope.blob } : {};
      try { await writeRecord(path, { ...record, ...blob, lastEvent: "done", sentDone: true, op: "done", doneAttempts: undefined, awaitingPrompt: undefined }); } catch {
        // Rewrite failed — worst case the net re-POSTs a done next sweep, which the worker drops.
      }
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    // Transient failure: persist the incremented attempt counter so the retry is BOUNDED and — because
    // doneAttempts > 0 — the heartbeat holds off (shouldHeartbeat), exactly like the interrupt net.
    noteDoneAttempt(sessionId, attempts + 1); // memory-backed bound: holds even if the write below fails
    try { await writeRecord(path, { ...record, doneAttempts: attempts + 1 }); } catch {
      // Counter write failed — next sweep re-detects idle and retries from the same attempt.
    }
    return "pending";
  } catch {
    return "uncorrected";
  }
}

// --- Undelivered-done reconcile (the Stop landed on disk but never on the worker) --------------
//
// The hook writes the session record BEFORE it POSTs (a force-killed terminal must still leave a
// reapable file), and the whole hook body is wrapped in a blanket catch — so a Stop whose POST came
// back non-2xx, hit the 2 s AbortSignal timeout, or threw left `sentDone:true` on disk while the worker
// still held the previous op:"update". Nothing repaired that, and it is uniquely un-self-healing:
// EVERY other net in this file gates itself OFF on a done record (shouldPendingApprovalCheck,
// shouldIdleProvisionalCheck, isClaudeIdleReapEligible, shouldHeartbeat), so the local "done" belief
// silenced the very machinery that would have noticed. Live incident 2026-07-26: a session's local
// record read sentDone/op "done" at 05:59:13 while the worker's KV row still read op:"update" from
// 05:58:36 — the phone showed it running for ~13 h, and a hand-replayed done envelope cleared it
// instantly. The hook now stamps `donePending` pessimistically and clears it only on a confirmed 2xx
// (see hook.ts markDoneDelivered), leaving this net one job: settle whatever debt is still on disk.
//
// SCOPE — done ONLY. An op:"end" DELETES the record (trackSession), so a failed end has no local retry
// handle at all; the dead-pid reap, the 24 h stale path, and the worker's own eviction remain its
// backstops. Agent-agnostic: the debt is created identically by the Claude hook, the Codex hook, and
// the codex-notify backstop, and buildDoneEnvelope restamps the record's agent either way.

/** The undelivered-done re-POSTs made every sweep, counted in `doneAttempts`, the counter
 *  INTERRUPT_DONE_MAX_ATTEMPTS / CLAUDE_IDLE_REAP_MAX_ATTEMPTS share (the three nets can never own the same
 *  record at once: this one requires a done state, the other two exclude it). 5 sweeps ≈ 25 s absorbs a
 *  transient blip.
 *
 *  D79: past them the debt is NOT dropped. Until NOM-246 the net gave up here and pinned the record
 *  settled, so a relay outage of 30 s right after a Stop left the phone showing "working" until the
 *  75-minute retire, for every agent. Now each later attempt waits for the shared resend back-off (the
 *  update-debt net's clock: 5 s doubling to 60 s, pairing-wide, fed by every slow send), so a dead pairing
 *  costs at most one done per minute, and the 24 h stale path is the final bound. */
export const PENDING_DONE_FAST_ATTEMPTS = 5;

/** Age grace: the hook writes the record BEFORE its own 2 s done POST, so a debt younger than this may
 *  simply be that send still in flight — re-POSTing then only duplicates it (and burns an attempt). */
export const PENDING_DONE_GRACE_MS = 4000;

/** Budget for the corrective re-POST. A background daemon, not a hook an agent waits on, so it can
 *  afford more than the hook's 2 s — which a ~1.8 s relay round trip was missing by a hair, five times. */
export const PENDING_DONE_POST_TIMEOUT_MS = 5000;

/** Gate: does this record owe the worker a done? Only the pessimistic marker matters — the record is
 *  already in its terminal done state, so there is no status to re-derive and nothing to disambiguate
 *  from a transcript. Provisional discovery rows are excluded: their op:done is POSTed by discovery
 *  BEFORE the record is written (delivered gates the write), so they never carry the marker, and
 *  re-POSTing for one would fight the reconcile machinery. Pure. */
export function shouldPendingDoneCheck(record: SessionRecord): boolean {
  if (record.donePending !== true) return false;
  if (record.provisional === true) return false;
  return true;
}

// --- Hook outbox courier handle --------------------------------------------------------------
//
// The courier (core/courier.ts) uploads the frames hooks leave in the outbox. It lives in this process,
// so the two debt nets below can ask it, in memory, whether it still has a frame of a session waiting or
// on its way — and stand down while it does, so a net never double-sends what the courier is delivering
// (and correctPendingDone keeps owning the session, which keeps the idle-retire net off it).

/** The running loop's courier. Undefined outside a live run(). */
let activeCourier: Courier | undefined;

/** Does the live courier still have a frame of this session waiting or on its way? */
export function courierOwns(sessionId: string): boolean {
  return activeCourier?.owns(sessionId) ?? false;
}

/** Does the courier still OWN this session RIGHT NOW (D38, D77; 2.5.5 line, architect-approved, owner
 *  reviews)? Either the live courier has a frame of it waiting or on its way, or another courier held its
 *  lock at the last scan (`courierOwns`), OR `outbox/` holds a frame file of it right now, plain or held
 *  (`sessionFrameFiles`): a hook may have queued one after the courier's pre-sweep scan. The ONE owner
 *  check for the helper's own sends that would race a hook's frame — the one-time greet beat (D38) and the
 *  undelivered-done net (D77): sent ahead of the hook's frame, either carries a NEWER ts and the relay
 *  drops the hook's own frame as stale. */
export async function courierOwnsNow(sessionId: string): Promise<boolean> {
  return courierOwns(sessionId) || (await sessionFrameFiles(sessionId)).length > 0;
}

/** D38, refined (NOM-246): has this session's record file been written within the hook's own send window?
 *  A hook writes its record FIRST and its frame after (plan 3.5 step 8: the record before anything is
 *  sent), so a greet sweep landing in that gap sees the record but no frame yet: the owner check passes and
 *  the greet, sent with a NEWER ts, gets the hook's own frame dropped as stale. The window is
 *  PENDING_DONE_GRACE_MS (room for the hook's own 2 s send, the direct-POST fallback included), so the
 *  helper waits out a hook's send by one rule for both of its sends whose role decides what the phone
 *  shows. The LIVE file is asked (not the sweep's snapshot), so a hook that rewrote the record after the
 *  sweep listed it is seen too. A greet is only ever delayed to a later sweep, never lost; a record that
 *  cannot be stat'ed is gone and takes no greet. An mtime far in the future (a clock set back) does not
 *  hold the greet off. */
export async function recordWrittenRecently(path: string): Promise<boolean> {
  let mtimeMs: number;
  try { mtimeMs = (await lstat(path)).mtimeMs; } catch { return true; }
  return Math.abs(Date.now() - mtimeMs) < PENDING_DONE_GRACE_MS;
}

/** The longest an exit waits for the courier's last stats line before it goes anyway. */
export const COURIER_STOP_CAP_MS = 1000;

/** Stop the courier and wait for its final outbox-stats line (and the fallback log it reads and deletes),
 *  at most COURIER_STOP_CAP_MS. EVERY exit path awaits this before process.exit: run()'s `finally`
 *  (normal, idle, unpaired, teardown, ownership loss) and the SIGTERM/SIGINT handler. An unawaited stop()
 *  lost that line and leaked `outbox-fallbacks.<pid>.reading` on every exit (NOM-233). */
export async function shutdownCourier(courier: Courier | undefined = activeCourier): Promise<void> {
  if (!courier) return;
  let cap: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([courier.stop(), new Promise<void>((r) => { cap = setTimeout(r, COURIER_STOP_CAP_MS); })]);
  clearTimeout(cap);
}

/** Injectable seams for the undelivered-done net, mirroring IdleReapDeps. `now` clocks the re-POSTed
 *  envelope's ts (its blob `at` stays FROZEN at the record's real done time — see below). */
export interface PendingDoneDeps extends DecisionHoldGateDeps {
  /** `detail` is an out-param the poster may fill with why the send ended as it did (see PostDetail). */
  post?: (body: object, detail: PostDetail) => Promise<PostOutcome>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  /** Re-reads the record from disk immediately before a write, so a hook that landed DURING the POST is
   *  never clobbered back to the pre-POST snapshot (see pendingDoneSettleWrite). Defaults to a real read;
   *  null (absent/unreadable) falls back to the pre-guard snapshot write. */
  readRecord?: (path: string) => Promise<SessionRecord | null>;
  now?: () => number;
  /** Diagnostics seam. Defaults to the session trace (argv-guarded), so "did this done ever reach the
   *  worker?" is answerable from the log instead of inferred from the row's disappearance. */
  trace?: (event: object) => void;
  /** Does the hook-outbox courier still own this session (a frame waiting or on its way)? Defaults to
   *  the live courier (courierOwns). */
  courierOwns?: (sessionId: string) => boolean;
}

/** The undelivered-done reconcile for one tracked session. Gated by shouldPendingDoneCheck; the session
 *  is already DECIDED done (a real Stop hook produced it), so the only question — as in correctInterrupt
 *  and correctIdleClaude — is delivery:
 *   - delivered → clear `donePending` (and `doneAttempts`) and pin the record settled done, so the gate
 *                 closes and the next real hook re-arms from a done exactly as before.
 *   - failed    → BOUNDED retry: bump doneAttempts, keep the marker, retry next sweep.
 *   - capped    → stop POSTing and clear the marker anyway, pinning the record settled: an unreachable
 *                 worker must not leave this spinning, and a cleared marker also un-blocks the retire
 *                 net (isRetireEligible) so the row still resolves offline. The worker's own eviction is
 *                 the phone's backstop, exactly as at the other two nets' caps.
 *  The re-POSTed blob's `at` is FROZEN at record.ts (the real event time, epoch seconds) — the done
 *  happened when the Stop hook fired, possibly many sweeps ago, so stamping "now" would make the phone
 *  show a freshly-finished row that never ages out (the same rule the idle reap follows).
 *  Returns the interrupt net's verdict quadruple: "corrected" (delivered a done this sweep) /
 *  "pending" (owns the session, nothing delivered) / "uncorrected" (no debt) / "revoked". */
export async function correctPendingDone(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: PendingDoneDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object, detail: PostDetail) =>
    postEvent(config, body, { timeoutMs: PENDING_DONE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord
    // Owner-only (0600), same as the hook's trackSession / every other record rewrite in this file.
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const reread = deps.readRecord ?? readRecordAt;
  // Never throws: an unreadable/absent record reads as null, which the guards treat as "no evidence"
  // and fall back to the pre-guard snapshot write.
  const freshRecord = async (): Promise<SessionRecord | null> => {
    try { return await reread(path); } catch { return null; }
  };
  const clock = deps.now ?? Date.now;
  try {
    if (!shouldPendingDoneCheck(record)) return "uncorrected";
    // THE COURIER GATE: the hook's done frame is still in the outbox or on its way, so the debt is being
    // paid right now. "pending", like the age grace below: this net keeps owning the session for the
    // sweep (so the retire net stays off it) and re-checks next sweep. Untraced: not an attempt.
    // D77: the live outbox check too (courierOwnsNow), as the greet's: a hook's done frame queued after the
    // courier's last scan must not be beaten by this net's own done.
    if (deps.courierOwns ? deps.courierOwns(sessionId) : await courierOwnsNow(sessionId)) return "pending";
    // THE AGE GRACE (see PENDING_DONE_GRACE_MS): the hook's own POST may still be in flight. "pending",
    // like the hold gate below — the debt is durable, and owning the sweep keeps every other net off a
    // record whose delivery is still undecided. Untraced: it is not an attempt.
    const age = now - record.ts;
    if (age >= 0 && age < PENDING_DONE_GRACE_MS) return "pending";
    // THE LIVE-HOLD GATE (see decisionHoldIsLive). Re-paying the done debt over an open Allow/Deny card
    // costs the user the only frame they can answer, and the debt is DURABLE — `donePending` stays on the
    // record — so deferring costs one sweep and loses nothing. Checked before anything else: this net's
    // very first act would otherwise be the POST.
    //
    // "pending", NOT "uncorrected", and that is the load-bearing part: "pending" makes this net the
    // session's OWNER for the sweep, which is what stands retireDoneStale down. A donePending record is
    // terminal-done by construction, so an hour-old one is retire-eligible — and a retire would DELETE
    // the row out from under the open prompt, the same P0 wearing an op:"end".
    if (await decisionHoldIsLive(sessionId, now, deps)) {
      traceFocus(deps, { event: "pending-done", sessionId, outcome: "held", delivered: false, held: true });
      return "pending";
    }
    const agent: AgentKindWire = recordAgent(record);
    // The settled record: the debt dropped and the terminal done state pinned (the hook already wrote
    // these, but a watchdog rewrite between then and now could have moved them — pin explicitly). It is
    // only ever written after the stale-snapshot guard proves the record hasn't moved under us.
    const settled: SessionRecord = {
      ...record, lastEvent: "done", sentDone: true, op: "done", donePending: undefined, doneAttempts: undefined,
    };
    // Bound against disk AND memory, so a record rewrite that never lands can't reset the count.
    const attempts = effectiveDoneAttempts(record, sessionId);
    // D79: past the fast attempts, one try per window of the shared back-off. "pending" (untraced: not an
    // attempt): the net keeps owning the session, so the retire net stays off a done the relay never got.
    const slow = attempts >= PENDING_DONE_FAST_ATTEMPTS;
    if (slow && !resendAllowed(now)) return "pending";
    // record.ts is the Stop's own write time; a corrupt record with no numeric ts simply omits `at`
    // (the phone then falls back to its own receipt time, as it does for every pre-`at` frame).
    const at = typeof record.ts === "number" && Number.isFinite(record.ts) ? Math.floor(record.ts / 1000) : undefined;
    const detail: PostDetail = {};
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    const outcome = await postWatchdogDone(
      config, sessionId, record, await buildDoneEnvelope(sessionId, record, clock(), config.e2eKey, agent, at), post, detail, deps,
    );
    // Only a slow attempt feeds the shared clock: the fast ones are this net's own every-sweep retries.
    const backoffMs = slow && outcome !== "revoked" ? noteResend(outcome === "delivered", now) : undefined;
    // One line per attempt, whatever happens: the retry ladder is otherwise invisible, and "did this done
    // ever reach the worker" is exactly the question a vanished row raises. `status` / `error` / `ms`
    // say WHY — a 2.00 s "failed" used to be only a guess at a timeout.
    traceFocus(deps, {
      event: "pending-done", sessionId, outcome, attempts, delivered: outcome === "delivered", at,
      status: detail.status, error: detail.error, ms: detail.ms, ...(backoffMs === undefined ? {} : { backoffMs }),
    });
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    if (outcome === "delivered") {
      // RE-READ before writing: the POST above took up to 5 s, and a user prompt landing in that window
      // already flipped this record to `working`. Stamping the pre-POST snapshot back would resurrect
      // `done` on a live session and silence every net that gates off a done record (see
      // pendingDoneSettleWrite for the full matrix).
      const write = pendingDoneSettleWrite(record, await freshRecord(), settled);
      if (write) {
        try { await writeRecord(path, write); } catch {
          // Rewrite failed — worst case we re-POST the same done next sweep, which the worker drops.
        }
      }
      clearDoneAttempts(sessionId);
      return "corrected";
    }
    const retry = pendingDoneRetryWrite(record, await freshRecord(), attempts + 1);
    noteDoneAttempt(sessionId, attempts + 1); // memory-backed bound: holds even if the write below fails
    if (retry) {
      try { await writeRecord(path, retry); } catch {
        // Counter write failed — next sweep retries from the same attempt (still bounded by the cap).
      }
    }
    return "pending";
  } catch {
    return "uncorrected";
  }
}


// --- Undelivered-update reconcile (a RUNNING session's hook POST never got an answer) -----------
//
// The pending-done debt above, generalised to the non-terminal events. A hook gives its POST 2 s; on a
// slow path to the relay (0.4–1.1 s to connect + 2.0–2.8 s to answer, observed 2026-10-13) nearly every
// one of them times out, and a `working` update has no other courier: the staleness heartbeat is gated on
// 5 min of hook SILENCE and a busy session is never silent. The relay then hears nothing for 600 s and the
// island reads "Disconnected?" over a session that is running fine. The hook now stamps `updatePending`
// when its POST throws (hook.ts markUpdatePendingAt) and this net pays the debt.
//
// WHAT IS SENT — the record's CURRENT blob, verbatim, under its current op/prio (buildHeartbeatEnvelope:
// same bytes the heartbeat and the LAN feed already relay, so it can never invent a state), never the
// original event. `ts` is NOW, exactly like the staleness heartbeat, and NOT the record's ts: the relay
// drops a non-terminal frame whose ts is <= its stored lastTs, and the likeliest failure on a slow path
// is that the relay STORED the original event and was cancelled by the client abort before it pushed —
// a record-stamped resend would then be dropped as stale and the island would stay "Disconnected?".
//
// ACCEPTED RACE — a now-stamped frame outranks anything older, so the record is re-read immediately
// before the POST and a moved record is never sent. What remains is the few milliseconds in which a newer
// hook has stamped its envelope but not yet written the record: this resend can then outrank it and the
// relay keeps the older state until that session's next hook event or beat. No record-side guard narrows
// it (the newer hook has left nothing on disk yet), and it self-corrects, so it is left as is.
//
// BACK-OFF, NOT A CAP — the debt is only worth paying while the session lives, the record is rewritten by
// the next hook anyway, and an offline Mac must not spend 5 s per indebted session per sweep. So the
// long-timeout sends (this net and the staleness heartbeat) share ONE pairing-wide clock: a failure
// doubles the wait (5 s … 60 s), a delivery resets it, and at most one of them is attempted per window.

/** Budget for a debt resend / staleness heartbeat — the corrective-done budget, for the same reason. */
export const PENDING_UPDATE_POST_TIMEOUT_MS = PENDING_DONE_POST_TIMEOUT_MS;

/** Ceiling on the shared back-off. Well inside the island's 600 s stale-date, so a network that comes
 *  back is noticed long before the row would read disconnected. */
export const RESEND_BACKOFF_MAX_MS = scaled(60_000, timeScale()); // NOMO_TIME_SCALE: test seam (test-seams.ts)

/** How long to stand down after `failures` consecutive failed long-timeout sends. Pure. */
export function resendBackoffMs(failures: number): number {
  return failures <= 0 ? 0 : Math.min(POLL_MS * 2 ** (failures - 1), RESEND_BACKOFF_MAX_MS);
}

/** The pairing-wide back-off clock (in-memory, like waitingBeatAt: it throttles this process's sends). */
const resendBackoff = { failures: 0, nextAt: 0 };

/** May a long-timeout send go out at `now`? */
export function resendAllowed(now: number): boolean {
  return now >= resendBackoff.nextAt;
}

/** Feed one long-timeout send's result into the back-off. Returns the wait it armed (0 on delivery). */
export function noteResend(delivered: boolean, now: number): number {
  resendBackoff.failures = delivered ? 0 : resendBackoff.failures + 1;
  const wait = resendBackoffMs(resendBackoff.failures);
  resendBackoff.nextAt = delivered ? 0 : now + wait;
  return wait;
}

/** Test-only reset of the back-off (mirrors what a fresh daemon starts with). */
export function resetResendBackoff(): void {
  resendBackoff.failures = 0;
  resendBackoff.nextAt = 0;
}

/** Gate: does this record owe the relay an update? A terminal row is the pending-done net's business
 *  (a corrective that pinned `done` over a marked record leaves an inert marker the next hook drops). */
export function shouldPendingUpdateCheck(record: SessionRecord): boolean {
  return record.updatePending === true && record.op !== "done" && record.lastEvent !== "done"
    && typeof record.ts === "number" && Number.isFinite(record.ts);
}

/** The undelivered-update reconcile for one tracked session. Returns "corrected" (a 2xx — the relay is
 *  current, debt cleared) / "pending" (sent, not delivered: back-off armed, debt kept) / "uncorrected"
 *  (nothing sent this sweep) / "revoked".
 *
 *  NEVER OVER A LIVE APPROVAL: while a decision hold is live the relay's truth is the hold's own card,
 *  not this record, so the resend is deferred (the debt is durable) exactly as the done nets defer.
 *  NEVER A STALE SNAPSHOT: the record is re-read immediately before the POST and again before the clear,
 *  and a record a hook has moved since is left alone — that hook's own POST (or its own debt) owns it. */
export async function correctPendingUpdate(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: PendingDoneDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object, detail: PostDetail) =>
    postEvent(config, body, { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const reread = deps.readRecord ?? readRecordAt;
  try {
    if (!shouldPendingUpdateCheck(record) || !resendAllowed(now)) return "uncorrected";
    // THE COURIER GATE: a newer frame of this session is waiting in the outbox or on its way — it carries
    // the current state and will settle (or re-mark) the debt itself.
    if ((deps.courierOwns ?? courierOwns)(sessionId)) return "uncorrected";
    // Untraced, unlike pending-done's hold line: a hold can stay open for an hour of 5 s sweeps.
    if (await decisionHoldIsLive(sessionId, now, deps)) return "uncorrected";
    const fresh = await reread(path);
    if (!fresh || recordMovedSince(record, fresh) || !shouldPendingUpdateCheck(fresh)) return "uncorrected";
    const envelope = buildHeartbeatEnvelope(sessionId, fresh, (deps.now ?? Date.now)(), config.pairingId);
    if (!envelope) {
      // No blob, or one sealed under a pairing that is gone: unsendable forever → drop the debt.
      await writeRecord(path, { ...fresh, updatePending: undefined });
      return "uncorrected";
    }
    const detail: PostDetail = {};
    const outcome = await post(envelope, detail);
    const delivered = outcome === "delivered";
    const backoffMs = outcome === "revoked" ? undefined : noteResend(delivered, now);
    traceFocus(deps, {
      event: "pending-update", sessionId, outcome, delivered, op: fresh.op, lastEvent: fresh.lastEvent,
      status: detail.status, error: detail.error, ms: detail.ms, backoffMs,
    });
    if (outcome === "revoked") return "revoked";
    if (!delivered) return "pending";
    // Clear ONLY the marker, on the record as it is NOW — and only if no hook moved it during the POST.
    const after = await reread(path);
    if (after && !recordMovedSince(fresh, after) && after.updatePending === true) {
      try { await writeRecord(path, { ...after, updatePending: undefined }); } catch {
        // Clear didn't land → one redundant resend of the same blob next sweep.
      }
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Re-pair reseal (NOM-174: a live session's blob is sealed under the PREVIOUS pairing) ----------
//
// A re-pair rotates pairingId + e2eKey and the new pairing's worker row list starts empty. Every record
// on disk still holds a blob sealed under the OLD key, so buildHeartbeatEnvelope refuses it (correctly —
// the phone can't open it) and the greet beat, heartbeat and pending-update nets all send nothing. A busy
// session reappeared on its next hook; an idle one never did. This net rebuilds the record's CURRENT
// state from its local fields (buildTitleRepairEnvelope — the same plaintext every corrective uses), seals
// it under the CURRENT key, POSTs it to the CURRENT pairing, and restamps blob + pairingId on a 2xx.
// The old key is never read and the old blob is never sent. Records with no pairingId are legacy
// (pre-key-rotation-guard) and skipped. Shares the long timeout + back-off with the pending-update net.

/** Gate: is this record's blob sealed under a pairing other than `pairingId`? Pure. */
export function shouldReseal(record: SessionRecord, pairingId: string): boolean {
  return typeof record.pairingId === "string" && record.pairingId.length > 0 && record.pairingId !== pairingId
    && typeof record.ts === "number" && Number.isFinite(record.ts);
}

/** The reseal net for one tracked session. Same verdicts as correctPendingUpdate. */
export async function resealForPairing(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: PendingDoneDeps = {},
): Promise<"corrected" | "pending" | "uncorrected" | "revoked"> {
  const post = deps.post ?? ((body: object, detail: PostDetail) =>
    postEvent(config, body, { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail }));
  const writeRecord = deps.writeRecord
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const reread = deps.readRecord ?? readRecordAt;
  try {
    if (!shouldReseal(record, config.pairingId) || !resendAllowed(now)) return "uncorrected";
    if (await decisionHoldIsLive(sessionId, now, deps)) return "uncorrected";
    const fresh = await reread(path);
    if (!fresh || recordMovedSince(record, fresh) || !shouldReseal(fresh, config.pairingId)) return "uncorrected";
    // `at` = the record's last real event (what its last hook stamped), so an idle done row ages honestly.
    const envelope = await buildTitleRepairEnvelope(
      sessionId, fresh, typeof fresh.title === "string" ? fresh.title : "", (deps.now ?? Date.now)(),
      config.e2eKey, recordAgent(fresh), Math.floor(fresh.ts / 1000),
    );
    const detail: PostDetail = {};
    const outcome = await post(envelope, detail);
    const delivered = outcome === "delivered";
    const backoffMs = outcome === "revoked" ? undefined : noteResend(delivered, now);
    traceFocus(deps, {
      event: "reseal", sessionId, outcome, delivered, op: fresh.op, lastEvent: fresh.lastEvent,
      status: detail.status, error: detail.error, ms: detail.ms, backoffMs,
    });
    if (outcome === "revoked") return "revoked";
    if (!delivered) return "pending";
    const after = await reread(path);
    if (after && !recordMovedSince(fresh, after) && shouldReseal(after, config.pairingId)) {
      try { await writeRecord(path, { ...after, blob: envelope.blob, pairingId: config.pairingId, updatePending: undefined }); } catch {
        // Restamp didn't land → one redundant reseal next sweep.
      }
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Idle-done retire (free the worker cap slot a long-idle done row still occupies) -----------
//
// v1.1.6 froze the reap's blob `at` so a resumed-but-idle session AGES OUT of the phone's
// display — but that is only a phone-side VISUAL filter. The worker session row the reap left behind
// (an op:done) still counts against the per-pairing session cap (maxSessionsPerPairing): enough
// idle-open TUIs and NEW sessions can no longer appear. The frozen `at` never freed that slot. This
// net closes the last gap: a session that is genuinely DONE (the idle-reaped done, or a normal
// Stop) whose last REAL event is over an hour old — pid still alive, so the dead-pid reaper never
// touches it — is RETIRED: a blob-less op:end (the worker DELETES the row, unlike a passively-evicting
// op:done) carrying the FROZEN real-last-event `at`. Claude and headless Codex records are deleted;
// an interactive Codex TUI leaves a blob-less local owner marker so discovery cannot recreate it.
// Either way the cap slot is freed and the row is gone from the phone.
//
// Revival is intact by construction: trackSession rebuilds a record whole on the next genuine hook,
// dropping any owner marker and recreating the worker row. Retirement is never a one-way door. Working /
// needsAttention are NEVER retired merely for age (a silent 2-h build,
// an unanswered permission prompt): isRetireEligible requires a terminal done state, so those keep
// heartbeating exactly as before.

/** How long a DONE session may sit event-idle (its last REAL event = record.ts — a heartbeat never
 *  rewrites it) before the watchdog retires it with a blob-less op:end. WHY ~1 h: it tracks the phone's
 *  own display-age filter (the frozen blob `at` ages a done row
 *  out of view at ~the same horizon), and it sits FAR above both HEARTBEAT_AFTER_MS (5 min) and the
 *  worker's one-hour eviction — so retirement is always a DELIBERATE, settled decision, never racing a
 *  session the hooks are still keeping fresh nor one the worker is about to evict anyway. Deliberately
 *  well below SESSION_STALE_MS (24 h): retirement fires FIRST for done rows, and the 24 h stale cap stays
 *  the backstop for NON-done sessions (e.g. a needsAttention prompt abandoned for a full day).
 *  DERIVED, NEVER LITERAL: it must stay STRICTLY GREATER than PLAN_PICKER_PENDING_MAX_MS (the plan-picker
 *  hard TTL, declared far above this line). Both were independently written as 1 h, and that collision was
 *  a real defect: settlePendingPlanPickerDone settles a picker exactly at its TTL, so the resulting done
 *  was BORN past this horizon and the next sweep retired it (blob-less op:end → the worker deletes the
 *  row) seconds later. The settle now re-stamps ts, and this margin makes the trap unreachable even if a
 *  future pended-then-settled path forgets to. */
export const RETIRE_AFTER_MS = PLAN_PICKER_PENDING_MAX_MS + 15 * 60_000; // 1 h 15 min

/** Whether a KEPT session is DONE past the retire horizon — the predicate the retire net keys on. True
 *  iff it is a real session or Codex provisional (never a non-Codex provisional / existing owner marker),
 *  is in a terminal done state (op:"done" OR lastEvent:"done" — exactly what the
 *  v1.1.6 idle-reap writes back and what a normal Stop leaves; NEVER working/needsAttention, so a silent
 *  build or an unanswered permission prompt keeps heartbeating), and its last REAL event (record.ts) is
 *  older than RETIRE_AFTER_MS. A record with no numeric ts can't be aged → not retired (classifySession
 *  deletes it via the un-ageable path instead). Pure so the whole matrix is unit-testable. */
export function isRetireEligible(record: SessionRecord, now: number): boolean {
  if (typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) return false;
  // Codex provisionals are real visible done rows too. Retirement converts them into an owner marker,
  // which is precisely what prevents discoverLive from recreating them while the idle TUI stays open.
  if (record.provisional === true && record.agent !== "codex") return false;
  if (record.op !== "done" && record.lastEvent !== "done") return false;
  if (typeof record.ts !== "number") return false;
  return now - record.ts >= RETIRE_AFTER_MS;
}

/** Injectable seams for the retire net, so its end-POST + delete/marker write is testable. */
export interface RetireDeps {
  post?: (body: object) => Promise<PostOutcome>;
  deleteRecord?: (path: string) => Promise<void>;
  writeRecord?: (path: string, rec: SessionRecord) => Promise<void>;
  /** Conservative real-TUI locator. Undefined means no discoverable interactive owner, so deletion
   *  cannot start a discovery loop (the common headless/app-server one-shot case). */
  locateTuiPid?: (sessionId: string, record: SessionRecord) => Promise<number | undefined>;
  pidAlive?: (pid: number) => boolean;
  /** Re-reads the record from disk immediately before the end-POST and again before the DELETE, so a
   *  session the user just woke up (a prompt landing mid-sweep) is never retired out from under its own
   *  hooks. Defaults to a real read; null (absent/unreadable) keeps the pre-guard behavior. */
  readRecord?: (path: string) => Promise<SessionRecord | null>;
  /** Diagnostics seam. Defaults to the session trace (argv-guarded). Retirement DELETES the row on both
   *  sides, so without a breadcrumb a vanished session is indistinguishable from one that was never sent. */
  trace?: (event: object) => void;
}

/** The idle-done retire net for one kept session. Gated by isRetireEligible, then it POSTs a
 *  best-effort blob-less op:end carrying the FROZEN real-last-event `at` (record.ts/1000 — so the worker
 *  ages any surfaced end frame by real activity, consistent with 5aa1214). It deletes the local record
 *  unless a live Codex TUI would be rediscovered, in which case it writes an invisible owner marker.
 *  Local retirement is unconditional on delivered vs transient failure; worker eviction backstops a
 *  dropped end. Returns:
 *   - "retired"         → the op:end 2xx'd; record deleted/marked → pairing alive.
 *   - "retired-offline" → the op:end failed; record deleted/marked anyway → NOT delivered.
 *   - "skip"            → not eligible (leave it for the other nets / the heartbeat).
 *   - "revoked"         → the POST 404'd: the pairing is gone server-side → the caller tears down (the
 *                         record is LEFT in place, mirroring the stale path's revoke bail). */
export async function retireDoneStale(
  config: Config, path: string, sessionId: string, record: SessionRecord, now: number, deps: RetireDeps = {},
): Promise<"retired" | "retired-offline" | "skip" | "revoked"> {
  const post = deps.post ?? ((body: object) => postEvent(config, body));
  const deleteRecord = deps.deleteRecord ?? ((p: string) => unlink(p).catch(() => {}));
  const writeRecord = deps.writeRecord
    ?? ((p: string, rec: SessionRecord) => atomicWrite(p, JSON.stringify(rec), 0o600));
  const alive = deps.pidAlive ?? pidAlive;
  const locateTuiPid = deps.locateTuiPid ?? locateCodexOwnedTui;
  const reread = deps.readRecord ?? readRecordAt;
  const freshRecord = async (): Promise<SessionRecord | null> => {
    try { return await reread(path); } catch { return null; }
  };
  // Every line that leaves this net AFTER eligibility is traced (the not-eligible early return is not —
  // that is every kept session on every sweep). One breadcrumb answers "who deleted this row, how old was
  // it, and did the end frame land": the born-expired plan-picker incident was invisible in the log.
  const breadcrumb = (outcome: string, tuiPid?: number) => traceFocus(deps, {
    event: "retire",
    reason: "idle-done",
    sessionId,
    recordTs: record.ts,
    ageMs: typeof record.ts === "number" ? now - record.ts : undefined,
    tuiPid,
    outcome,
  });
  try {
    if (!isRetireEligible(record, now)) return "skip";
    let tuiPid: number | undefined;
    if (record.agent === "codex") {
      const cached = typeof record.tuiPid === "number" && Number.isFinite(record.tuiPid)
        ? record.tuiPid : undefined;
      if (cached !== undefined && alive(cached)) tuiPid = cached;
      if (tuiPid === undefined) {
        try {
          const located = await locateTuiPid(sessionId, record);
          if (typeof located === "number" && Number.isFinite(located) && alive(located)) tuiPid = located;
        } catch { /* no trustworthy interactive owner → ordinary delete */ }
      }
    }
    // STALE-SNAPSHOT GUARD (before the POST): `record` is the snapshot the sweep read at the top of this
    // iteration, and the correctives ahead of us already awaited POSTs. If a real hook landed since — the
    // user woke this session up — the row is no longer a settled 1-h-old done, and both the op:end and the
    // record delete would be a lie (deleting the record also orphans the live session: no reap file, no
    // heartbeat). A null re-read (absent/unreadable) keeps the pre-guard behavior.
    const before = await freshRecord();
    if (before && (recordMovedSince(record, before) || !isRetireEligible(before, now))) {
      breadcrumb("skip-woken", tuiPid);
      return "skip";
    }
    // record.ts is guaranteed a number by isRetireEligible → floor it into epoch seconds for the frozen `at`.
    const outcome = await post(buildEndEnvelope(sessionId, now, record, Math.floor(record.ts / 1000)));
    if (outcome === "revoked") {
      breadcrumb("revoked", tuiPid);
      return "revoked"; // pairing gone → bubble up; leave the record for teardown
    }
    // …and again immediately before the DELETE: the POST above took up to 2 s, which is plenty for a
    // prompt to land. The end frame we just sent is superseded by that hook's own frame; the RECORD must
    // survive so the woken session keeps its reap/heartbeat handle.
    const after = await freshRecord();
    if (after && recordMovedSince(record, after)) {
      breadcrumb("skip-woken-post", tuiPid);
      return "skip";
    }
    heartbeatAt.delete(sessionId); // dropping the row → drop its heartbeat-throttle entry (like the sweep's delete)
    clearDoneAttempts(sessionId);
    if (record.agent === "codex" && tuiPid !== undefined) {
      // Durable recreation-loop break: the minimal marker stays in the same known-record set discovery
      // already consults, but has no blob/op/full text so neither worker nor LAN can serve it. A genuine
      // hook rewrites this file whole and revives the session; TUI death makes classifySession delete it.
      await writeRecord(path, {
        pid: tuiPid,
        machine: record.machine,
        label: record.label,
        ts: record.ts,
        agent: "codex",
        tuiPid,
        retiredAt: now,
      });
    } else {
      await deleteRecord(path);
      await forgetDevinGrants(path);
    }
    const verdict = outcome === "delivered" ? "retired" : "retired-offline";
    breadcrumb(verdict, tuiPid);
    return verdict;
  } catch {
    return "skip";
  }
}

// --- Codex title-repair (heal a permanent blank title from a dropped post-SessionStart hook) --
//
// Codex dispatches SessionStart BEFORE the first prompt is recorded to the rollout, and that hook's
// payload carries no prompt — so all three of codexAdapter.title()'s sources (session_index thread_name,
// rollout user_message scan, input.prompt) are empty at SessionStart and the blob ships title:"". Normally
// the next UserPromptSubmit hook corrects it, but Codex silently drops lifecycle hooks (openai/codex#16430),
// so the blank title can become PERMANENT. This net re-runs the codex title resolution on each sweep — by
// sweep time the session_index thread_name is written (~30-40s) and the user_message line is flushed to the
// rollout — and, once a title resolves, caches it on the record and POSTs a corrective blob carrying the
// SAME op/status with only the title fixed. Idempotent: a record that already holds a non-empty title is
// skipped, so this fires at most until the first title lands.
//
// Which records are due, and where the title comes from, is the adapter's `titleRepair` seam. Cursor is
// the second user: its chat name can land in Cursor's own store after a short chat's stop, so a DONE
// Cursor row is looked up for a short window and re-POSTed only when the name differs from the record's.

/** How much of the codex rollout HEAD the title-repair fallback scans (the first user_message rides the
 *  opening lines). Matches the hook's TITLE_SCAN_BYTES. */
const TITLE_REPAIR_HEAD_BYTES = 128 * 1024;

/** The semantic status a rebuilt blob should carry for `record` (mirrors hook.ts planOp: a fresh
 *  `sessionStart` shows "working"; otherwise the stored status kind is the lastEvent string). */
function statusFromRecord(record: SessionRecord): CCStatus {
  if (record.lastEvent === "needsAttention") return "needsAttention";
  if (record.lastEvent === "done") return "done";
  return "working"; // "working" or a fresh "sessionStart"
}

/** The title-repair corrective envelope: re-POST the session's CURRENT state (op/prio/status unchanged)
 *  with a freshly-resolved title, rebuilding the encrypted blob from the record's cached machine/label/
 *  model/turn anchor. Used to heal a codex session that shipped title:"" from a SessionStart before the
 *  session_index thread_name existed and then had every later hook dropped. Loses only the transient tool
 *  `detail` sub-status (never cached on the record) — restored by the next real hook. */
export async function buildTitleRepairEnvelope(
  sessionId: string, record: SessionRecord, title: string, now: number, e2eKey: Bytes, agent: AgentKindWire = "codex", at?: number,
  held = false,
): Promise<{ v: 2; sessionId: string; op: CCOp; prio: 0 | 1; ts: number; blob: string; startedAt?: number; attentionKind?: "userInput" }> {
  // Re-read live, exactly as buildDoneEnvelope does (see there).
  const branch = sessionBranch(record);
  const base = {
    status: statusFromRecord(record),
    title,
    machine: typeof record.machine === "string" ? record.machine : "",
    label: typeof record.label === "string" ? record.label : "",
    ...adapterFor(agent).blobAgentFields,
    ...(typeof record.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt) ? { turnStartedAt: record.turnStartedAt } : {}),
    ...(typeof record.model === "string" && record.model.length > 0 ? { model: record.model } : {}),
    // `at` (epoch SECONDS) appended LAST — the OBSERVED now: this re-POSTs the session's CURRENT state
    // (a fresh frame with the title fixed), so the phone should treat it as live. Omitted when absent.
    ...(typeof at === "number" && Number.isFinite(at) ? { at } : {}),
    // The record's pinned folder key, in the same slot as buildDoneEnvelope's (see there) — a title
    // repair must not cost the row its folder card.
    ...(typeof record.folderKey === "string" && record.folderKey.length > 0 ? { folderKey: record.folderKey } : {}),
    ...(branch ? { branch } : {}),
    ...sidField(sessionId),
    ...recordVersionField(record),
    // OpenCode 2.x's append-last keys, kept from the record's own blob (pickCarriedKeys).
    ...(await carriedSessionKeys(record, e2eKey, statusFromRecord(record))),
  };
  const dbg = appendCodexBridgeMarker(agent === "codex" ? record.dbg ?? formatPlanPickerDebug({
    event: "title", classifier: statusFromRecord(record), marker: record.pendingPlanPicker ? "p" : record.planPickerVerificationPending ? "v" : record.planPickerSettled ? "s" : "0", by: "wd",
  }) : undefined, codexBridgeIsDown());
  const blob = await encryptBlob(e2eKey, appendFittedPlanAndDebug(base, undefined, dbg));
  return { v: 2, sessionId, op: record.op ?? "update", prio: record.prio ?? 0, ts: now, blob, ...startedAtField(record), ...attentionKindField(record, held) };
}

/** Gate: should this sweep try to repair a still-tracked session's title? The agent's own rule
 *  (adapter `titleRepair.due` — Codex: no non-empty title yet; Cursor: done moments ago; Claude names
 *  its session from the transcript on the very first hook, so it has no seam), and never a provisional
 *  discovery row (those carry a cwd-basename title). Pure. */
export function shouldRepairTitle(record: SessionRecord, now: number = Date.now()): boolean {
  if (record.provisional === true) return false;
  return adapterFor(recordAgent(record)).titleRepair?.due(record, now) === true;
}

/** The rewritten record after a delivered title repair: the resolved title, the freshly-sealed blob, AND
 *  the pairing that blob was sealed under. The pairingId restamp is load-bearing: the repair seals under
 *  the CURRENT config.e2eKey, so a legacy record whose pairingId is absent/stale would otherwise hold a
 *  now-decryptable blob that buildHeartbeatEnvelope's key-rotation guard still refuses (pairingId
 *  mismatch → null) — the corrected title would never be heartbeated. Pure so the restamp is testable. */
export function titleRepairedRecord(record: SessionRecord, title: string, blob: string, pairingId: string): SessionRecord {
  return { ...record, title, blob, ...(pairingId.length > 0 ? { pairingId } : {}) };
}

/** The title-repair net for one tracked codex session. Gated by shouldRepairTitle, then it re-runs the
 *  codex title resolver (session_index thread_name → rollout user_message scan — both readable by sweep
 *  time even if every post-SessionStart hook was dropped). If a title resolves it caches the title, the
 *  freshly-sealed blob, AND the sealing pairingId on the record (the heartbeat re-sends record.blob
 *  verbatim, so a stale blank-title blob left in place would let a later heartbeat re-push the very
 *  title:"" we just fixed — and the rewritten record must pass the heartbeat's key-rotation guard, see
 *  titleRepairedRecord) and POSTs the corrective at the session's CURRENT op/status. No title yet (still
 *  pre-thread_name / empty rollout) → nothing to do, retried next sweep. Returns the same verdict triple
 *  as the other nets. */
export async function repairTitle(
  config: Config, path: string, sessionId: string, record: SessionRecord,
  deps: { post?: (body: object) => Promise<PostOutcome>; resolve?: (sessionId: string) => string | undefined } & DecisionHoldGateDeps = {},
): Promise<"corrected" | "uncorrected" | "revoked"> {
  try {
    if (!shouldRepairTitle(record)) return "uncorrected";
    const adapter = adapterFor(recordAgent(record));
    const resolve = deps.resolve ?? adapter.titleRepair?.resolve;
    let title: string | undefined;
    if (resolve) {
      title = resolve(sessionId);
    } else {
      let prefix = "";
      if (typeof record.transcript === "string" && record.transcript.length > 0) {
        try { prefix = await readPrefix(record.transcript, TITLE_REPAIR_HEAD_BYTES); } catch { /* rollout gone / unreadable → index-only */ }
      }
      // input:{} — the watchdog has no hook payload, so this reduces to the PRIMARY session_index lookup plus
      // the rollout-prefix fallback (the UserPromptSubmit input.prompt path is inert without an input).
      title = await adapter.title({ sessionId, prefix, input: {}, transcriptPath: record.transcript });
    }
    // No title yet (pre-thread_name, empty rollout, no chat name) or nothing new → retry next sweep.
    if (!title || title === record.title) return "uncorrected";
    // The stale-snapshot guard (see correctIdleClaude): this re-POSTs the snapshot's op/status, so a
    // record a hook has moved since the sweep read it must not be answered with its old state.
    const unmoved = async (): Promise<boolean> => {
      try {
        const fresh = await readRecordAt(path);
        return fresh !== null && !recordMovedSince(record, fresh);
      } catch { return false; }
    };
    if (!await unmoved()) return "uncorrected";
    // Re-POSTing the CURRENT state with the title fixed → `at` is the OBSERVED now (epoch seconds).
    // The envelope `ts` is now too, NOT record.ts + 1: the worker's lastTs is advanced past record.ts by
    // a watchdog-reported finish (the interrupt / idle / pending-done nets post their done at "now" and
    // leave record.ts on the last real event), so a record-derived stamp is strictly older there and the
    // title frame of a watchdog-finished row is dropped as stale — on a 2xx, so it is never retried.
    const repairNow = Date.now();
    const held = record.attentionKind === "userInput" && await decisionHoldIsLive(sessionId, repairNow, deps);
    const envelope = await buildTitleRepairEnvelope(sessionId, record, title, repairNow, config.e2eKey, adapter.kind, Math.floor(repairNow / 1000), held);
    const outcome = await (deps.post ?? ((body: object) => postEvent(config, body)))(envelope);
    if (outcome === "revoked") return "revoked"; // pairing gone → bubble up so the loop can tear down
    if (outcome !== "delivered") return "uncorrected"; // failed POST → keep the old record, retry next sweep
    try {
      // Owner-only (0600), same as every other record rewrite in this file.
      if (await unmoved()) await atomicWrite(path, JSON.stringify(titleRepairedRecord(record, title, envelope.blob, config.pairingId)), 0o600);
    } catch {
      // Rewrite failed — worst case we re-resolve + re-POST next sweep (the worker dedupes the frame).
    }
    return "corrected";
  } catch {
    return "uncorrected";
  }
}

// --- Heartbeat decision ---------------------------------------------------------------------

/** Should this KEPT (alive) session get a heartbeat this sweep? Pure so every guardrail is unit-
 *  testable without fs/network. True iff ALL hold: the session isn't already `done` (mirrors
 *  shouldInterruptCheck's done/sessionStart skip — a finished session must be left to the worker's
 *  own eviction, not kept alive/re-pinned forever by a repeating heartbeat), the interrupt net did
 *  NOT just correct it, it has been event-quiet ≥ HEARTBEAT_AFTER_MS (record.ts is the last REAL hook
 *  event — a heartbeat never rewrites it), and it isn't throttled (no heartbeat within the last
 *  HEARTBEAT_AFTER_MS). */
export function shouldHeartbeat(record: SessionRecord, now: number, lastHeartbeat: number | undefined, correctedThisSweep: boolean): boolean {
  if (record.op === "done") return false; // finished session → never re-armed by a heartbeat
  // The interrupt net has TAKEN this session (it confirmed an Esc/deny and is bounded-retrying its
  // corrective done): while doneAttempts > 0 the heartbeat must hold off rather than re-send the stale
  // needsAttention blob and fight the interrupt net — the same reaper-vs-heartbeat agreement the idle
  // Claude reap enforces below. Persisted, so the hold-off survives the sweep that failed to deliver.
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0) return false;
  // Idle-CLAUDE reap-eligible → never heartbeat it back to "working": the reaper and the heartbeat must
  // agree, so even when the reap POST FAILED this sweep (record not yet pinned done) the heartbeat holds
  // off rather than keeping a resumed-but-dead-idle session alive on the phone forever.
  if (isClaudeIdleReapEligible(record, now)) return false;
  if (correctedThisSweep) return false;
  if (typeof record.ts !== "number") return false;
  if (now - record.ts < HEARTBEAT_AFTER_MS) return false; // still inside the hook cadence → skip
  if (lastHeartbeat !== undefined && now - lastHeartbeat < HEARTBEAT_AFTER_MS) return false; // throttled
  return true;
}

// --- Waiting-session fast beat (the command-pickup latency floor) ------------------------------
//
// Commands ride back on the RESPONSE to a watchdog /cc/event POST (see the command-intake section),
// so the worst-case delay between a phone tap and the Mac acting on it is exactly "how long until
// this daemon next POSTs". For the target scenario — a session PARKED on a plan picker / permission
// hold / question, i.e. precisely when a user reaches for "Open on Mac" — that was up to FIVE
// MINUTES, and here is why, from the gates themselves:
//   - shouldPendingApprovalCheck returns false once `lastEvent === "needsAttention"` (fire-once
//     dedup), so the pending-approval net stops POSTing the moment the wait is surfaced;
//   - correctResolvedPlanPicker / correctPlanPickerVerification return "uncorrected" WITHOUT a POST
//     while the picker is genuinely still open (state "pending");
//   - correctInterrupt / correctIdleClaude / repairTitle / retireDoneStale all no-op on a titled,
//     alive, uninterrupted attention row;
//   - discoverLiveSessions skips any pid that is already tracked, and reconcileProvisionalsSweep
//     only ever fires for a provisional that a real record now covers — neither POSTs for this row;
//   - the blocking permission hold itself talks to /v1/cc/decision*, never /cc/event.
// Which leaves the staleness heartbeat, gated on `now - record.ts >= HEARTBEAT_AFTER_MS` (5 min).
//
// The fix is deliberately the smallest one that adds no polling loop: while a session is WAITING, the
// pairing gets one extra verbatim heartbeat every WAITING_HEARTBEAT_AFTER_MS. It reuses the existing
// heartbeat envelope (the record's last blob, unchanged op/prio) so it can never alter state, it
// piggybacks on the sweep that already runs every POLL_MS, and it is throttled on a PAIRING-level
// clock rather than a per-session one — so ten waiting sessions cost exactly what one costs.

/** How long the pairing waits between fast beats while any session is parked on the user. Sized
 *  against the sweep cadence (POLL_MS = 5 s) so the next sweep is eligible, and against the
 *  worker's 300-per-60-s-per-pairing /cc/event limit: because the throttle clock is per-PAIRING,
 *  this adds at most 12 POSTs per minute in total (4 % of the budget) no matter how many sessions
 *  wait. Non-waiting sessions are untouched — they keep the 5-minute cadence exactly. */
export const WAITING_HEARTBEAT_AFTER_MS = scaled(5_000, timeScale()); // NOMO_TIME_SCALE: test seam (test-seams.ts)

/** Is this session parked on the USER — a permission hold, a question, or the Codex plan picker?
 *  Pure, and the only thing the fast beat keys on:
 *    - `lastEvent === "needsAttention"` is what every attention producer writes (hook.ts stamps the
 *      posted status; PermissionRequest maps to needsAttention, and the blocking decisionPending
 *      frame is sealed over that same record state);
 *    - `pendingPlanPicker` is the Codex TUI picker's explicit durable marker;
 *    - `prio === 1` is the wire-level attention marker, which only survives while the episode does
 *      (any later working/done hook rewrites op+prio together).
 *  A terminal row is never "waiting", whatever else it carries. */
export function isWaitingSession(record: SessionRecord): boolean {
  if (record.op === "done" || record.lastEvent === "done") return false;
  return record.lastEvent === "needsAttention" || record.pendingPlanPicker === true || record.prio === 1;
}

/** Should this session provide the pairing's fast beat this sweep? Every guardrail shouldHeartbeat
 *  enforces applies identically (a done row, a net that owns the session this sweep, or an in-flight
 *  corrective-done retry all stand down), plus: the session must be waiting, must have been
 *  event-quiet for at least one interval (so this never doubles up on the hook POST that just opened
 *  the episode), and the PAIRING must not have fast-beaten within the interval. `lastWaitingBeat` is
 *  that pairing-wide clock — passed in, so this stays pure. */
export function shouldWaitingHeartbeat(
  record: SessionRecord, now: number, lastWaitingBeat: number | undefined, correctedThisSweep: boolean,
): boolean {
  if (!isWaitingSession(record)) return false;
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0) return false;
  if (isClaudeIdleReapEligible(record, now)) return false;
  if (correctedThisSweep) return false;
  if (typeof record.ts !== "number") return false;
  if (now - record.ts < WAITING_HEARTBEAT_AFTER_MS) return false; // the opening hook POST just happened
  if (lastWaitingBeat !== undefined && now - lastWaitingBeat < WAITING_HEARTBEAT_AFTER_MS) return false;
  return true;
}

// --- Fresh-pairing greet beat (the just-paired latency floor) ----------------------------------
//
// A brand-new pairing starts EMPTY, and nothing in the sweep fills it: every net above no-ops on a
// healthy row, and the staleness heartbeat is gated on `now - record.ts >= HEARTBEAT_AFTER_MS`
// (5 min) — so a session that fired hooks seconds ago (the one that just ran the pair command, which
// is the overwhelmingly common case) sends NOTHING to the new pairing until the user's next prompt.
// The app renders that gap as a spinner: its `isSyncing` holds while the pairing has no sessions and
// still carries the "Computer" placeholder name, for a 120 s fresh window.
//
// This was masked until 2026-08-23. Pairing itself used to take just under 60 s (Workers KV's 60 s
// per-colo read cache — see server/src/pairing-window.ts), and that stall ran CONCURRENTLY with this
// wait, so by the time pairing reported success the first envelope had usually landed. Making pairing
// fast (~12 s) did not create this delay, it merely stopped hiding it.
//
// The fix is one unthrottled beat per pairing per daemon run. It reuses the existing heartbeat
// envelope (the record's last blob, unchanged op/prio) so it can never alter state, and it keeps
// every ownership guard the other beats enforce. Two things ride on it:
//   - the app's spinner clears on its next 3 s poll instead of on the user's next prompt;
//   - the LAN hint travels ONLY as a passenger on /cc/event (createLanHintPublisher in
//     core/lan-listener.ts attaches it, it has no request of its own), so the greet beat is also
//     what gets the Mac's address to a freshly paired phone without waiting out the 5 min cadence.
//     Since 2.5.4 it also fires whenever the current listener's lid has never been delivered
//     (LanHintPublisher.due): a restart that bound before any POST, or a pairing that was Free.
//
// SCOPE — "new" means new TO THIS PROCESS, not new in wall-clock: Config carries no createdAt, and a
// pairing age is not worth persisting for this. The cost of that approximation is exactly one extra
// POST per daemon start on an already-paired machine, against a 300-per-60 s-per-pairing budget.

/** The pairing this daemon has already greeted (in-memory, like waitingBeatAt). Undefined until the
 *  first sweep that finds a config, so the greet fires once and never again for that pairing. */
let greetedPairingId: string | undefined;

/** Should this session carry the pairing's one-shot greet beat? Deliberately skips BOTH quiet gates
 *  (`record.ts` freshness and the per-session throttle) — a just-paired phone needs the envelope the
 *  session's recent hook activity is the very reason it would otherwise not get. Every OWNERSHIP
 *  guard shouldHeartbeat enforces still applies unchanged: a terminal row, a net that took the
 *  session this sweep, an in-flight corrective done, and an idle-reap-eligible Claude row all stand
 *  down, so the greet can never resurrect a session the other nets are retiring. */
export function shouldGreetHeartbeat(record: SessionRecord, now: number, pairingIsNew: boolean, correctedThisSweep: boolean): boolean {
  if (!pairingIsNew) return false;
  if (record.op === "done") return false;
  if (typeof record.doneAttempts === "number" && record.doneAttempts > 0) return false;
  if (isClaudeIdleReapEligible(record, now)) return false;
  if (correctedThisSweep) return false;
  if (typeof record.ts !== "number") return false;
  return true;
}

/** Which heartbeat (if any) this session gets this sweep. The stale beat wins when both apply, so a
 *  waiting session that has ALSO been quiet for five minutes still only sends one POST. Pure — the
 *  whole cadence matrix is unit-testable without fs/network.
 *
 *  `pairingIsNew` is optional and last so every existing 5-argument call — and every existing test —
 *  keeps its exact behaviour (undefined → no greet). */
export type HeartbeatKind = "none" | "stale" | "waiting" | "greet";
export function heartbeatKind(
  record: SessionRecord, now: number, lastHeartbeat: number | undefined,
  lastWaitingBeat: number | undefined, correctedThisSweep: boolean, pairingIsNew = false,
): HeartbeatKind {
  if (shouldHeartbeat(record, now, lastHeartbeat, correctedThisSweep)) return "stale";
  if (shouldWaitingHeartbeat(record, now, lastWaitingBeat, correctedThisSweep)) return "waiting";
  // Last: a session that already earns a stale/waiting beat needs no second POST to say the same thing.
  if (shouldGreetHeartbeat(record, now, pairingIsNew, correctedThisSweep)) return "greet";
  return "none";
}

// --- Stale `.hold` marker housekeeping ---------------------------------------------------------
//
// `clearDecisionHold` runs from the permission hook's `finally`, which a SIGKILL — or the SIGTERM a closed
// terminal sends — never reaches, so a killed hook leaves its marker behind forever. Three leftovers were
// found on the reporter's disk on 2026-08-09, one of them four days old, all with dead holder pids.
//
// The leak was harmless while a marker was only ever read to DECIDE A FRAME (both stateHoldLive and
// lanHoldLive require the holder pid alive, so an orphan already rendered nothing). It stops being
// harmless now that a live marker SUPPRESSES the done correctives: the pid probe is what keeps an orphan
// from wedging a session, and this sweep is the housekeeping half, so the sessions directory does not
// accumulate one file per killed hook indefinitely.
//
// CONSERVATIVE BY DESIGN — only a marker NOBODY COULD OWN is removed: unreadable/corrupt
// (writeDecisionHoldAt goes through atomicWrite's rename, so a reader never sees a partial file — a parse
// failure is real corruption), no usable holder pid, or a holder pid that is gone. A marker whose holder
// is still ALIVE is left alone even past its TTL: every reader already ignores it, and unlinking a file a
// live hook still expects to compare-and-clear (clearDecisionHoldAt) buys nothing.

/** Injectable seams for the stale-marker sweep. The defaults are inert under `bun test` — a unit test
 *  sees the developer's REAL session directory, and unlinking their live markers is not acceptable. */
export interface PruneHoldsDeps {
  readHold?: (sessionId: string) => Promise<DecisionHold | null>;
  isAlive?: (pid: number) => boolean;
  removeHold?: (sessionId: string) => Promise<void>;
  trace?: (event: object) => void;
  /** Retires the worker's card for a dead holder's `requestId` (NOM-165). Absent (unpaired) = skip. */
  resolveCard?: (requestId: string) => Promise<void>;
}

/** Remove every `.hold` marker among `files` (one SESSIONS_DIR listing, which the sweep already has)
 *  whose holding process is gone. Returns how many were removed. Best-effort; never throws. */
export async function pruneStaleDecisionHolds(files: string[], deps: PruneHoldsDeps = {}): Promise<number> {
  const inert = lanRunningUnderTest();
  // Fully inert under `bun test` unless a test injected its own seams: a unit test sees the DEVELOPER's
  // real session directory, and neither reading nor unlinking their live markers is acceptable.
  if (inert && deps.readHold === undefined && deps.removeHold === undefined) return 0;
  const readHold = deps.readHold
    ?? (inert ? async () => null : (id: string) => readDecisionHoldAt(SESSIONS_DIR, id));
  const removeHold = deps.removeHold ?? (inert ? async () => {} : async (id: string) => {
    await unlink(`${SESSIONS_DIR}/${decisionHoldFileName(id)}`).catch(() => {});
  });
  const isAlive = deps.isAlive ?? pidAlive;
  let removed = 0;
  for (const file of files) {
    if (!file.endsWith(DECISION_HOLD_SUFFIX)) continue;
    const sessionId = basename(file, DECISION_HOLD_SUFFIX);
    if (sessionId.length === 0) continue;
    let hold: DecisionHold | null = null;
    try { hold = await readHold(sessionId); } catch { hold = null; }
    if (hold && typeof hold.pid === "number" && Number.isFinite(hold.pid)) {
      // A THROWING probe counts as alive: this sweep may only ever remove a marker it has POSITIVELY
      // established nobody owns. Guessing the other way would delete a card the user is looking at.
      let alive = true;
      try { alive = isAlive(hold.pid); } catch { alive = true; }
      if (alive) continue;
    }
    // NOM-165: the holder is gone (Codex SIGKILLs the hook when a network approval ends; a closed
    // terminal SIGTERMs it), so nobody will ever read an answer — retire the phone's card now instead
    // of leaving live Allow/Deny up until the worker's 30 s poll-liveness sweep. Fire-and-forget off
    // the sweep path; a resolve on an already-answered record is a worker no-op.
    if (typeof hold?.requestId === "string" && deps.resolveCard) {
      void Promise.resolve(deps.resolveCard(hold.requestId)).catch(() => {});
    }
    try { await removeHold(sessionId); removed++; } catch { /* best-effort, like every write here */ }
  }
  if (removed > 0) traceFocus(deps, { event: "hold-prune", removed });
  return removed;
}

/** The pairing-wide clock behind the waiting fast beat (in-memory, exactly like heartbeatAt: a
 *  waiting session is by definition alive, so the daemon outlives the wait it is throttling). */
let waitingBeatAt: number | undefined;

/** The result of one sweep. `revoked` means a /cc/event POST came back gone (404/410) THIS sweep — NOT
 *  a definitive teardown signal on its own: the loop feeds it through the shared 2-strike gate (a
 *  single transient gone never tears down). Otherwise `remaining` is how many session files are left
 *  (so the loop can auto-exit at zero) and `delivered` is true iff at least one POST landed 2xx this
 *  sweep — proof the pairing is alive, so the loop resets any accumulated gone-strike streak. */
export type SweepResult = { revoked: true } | { revoked: false; remaining: number; delivered: boolean };

/** One pass over the sessions dir. A POST that fails (transient) leaves its file in place for the
 *  next sweep (bounded by the 24 h staleness rule); a dead session with no config is still cleaned up
 *  locally. If any POST comes back `revoked` (server 404 — the pairing was forgotten, most likely
 *  from the phone), the sweep bails immediately with `{revoked:true}` so the loop can delete the stale
 *  config: there's no point beating a dead pairing, and /status must stop reporting "paired". */
interface SweepDeps {
  threadWaitState?: (threadId: string) => Promise<CodexThreadWaitState>;
}

async function sweep(config: Config | null, deps: SweepDeps = {}): Promise<SweepResult> {
  let files: string[];
  try {
    files = await readdir(SESSIONS_DIR);
  } catch {
    return { revoked: false, remaining: 0, delivered: false }; // no sessions dir yet → nothing to reap
  }
  const now = Date.now();
  // Housekeeping FIRST, off the listing we already have: retire the `.hold` markers of hooks that were
  // killed before their `finally` could compare-and-clear. An orphan gates nothing (the correctives'
  // hold gate probes the holder pid), but the directory must not grow one per killed hook forever.
  await pruneStaleDecisionHolds(files, config ? { resolveCard: (id) => resolveOnRelay(config, id) } : {});
  let remaining = 0;
  // Any 2xx POST this sweep proves the pairing is alive → the loop resets the gone-strike streak, so a
  // real success from EITHER the watchdog or the hook clears a stray transient strike.
  let delivered = false;
  // The one-shot greet beat for a pairing this daemon has not yet fed (see shouldGreetHeartbeat).
  // Claimed only on DELIVERY, below: a greet whose POST failed must be retried on the next sweep —
  // a wifi flap at pair time is exactly the case this exists to cover.
  const pairingIsNew = config !== null && config.pairingId !== greetedPairingId;
  let greetDelivered = false;
  // 2.5.4: the greet also carries a LAN hint the worker has never received for this listener instance (a
  // restart's fresh lid, or a Free→Pro flip). Re-asked per session, so it costs one POST, not one each.
  const lanConfig = lanConfigFor(config);
  for (const file of files) {
    if (!file.endsWith(".json")) continue;
    const path = `${SESSIONS_DIR}/${file}`;
    const sessionId = basename(file, ".json");
    let record: SessionRecord | null = null;
    try {
      record = JSON.parse(await readFile(path, "utf8")) as SessionRecord;
    } catch {
      record = null; // unreadable / half-written / corrupt → classified as delete
    }
    const verdict = classifySession(record, now, pidAlive);
    // A live retired-owner marker is bookkeeping, not a session: keep the daemon resident so discovery
    // remains suppressed, but run none of the delivery/corrective/title/heartbeat nets against it. When
    // its TUI dies classifySession returns delete and the ordinary unlink path below removes it silently.
    if (verdict === "keep" && record?.agent === "codex" &&
        typeof record.retiredAt === "number" && Number.isFinite(record.retiredAt)) {
      remaining++;
      continue;
    }
    if (verdict === "keep" && record?.agent === "antigravity" && !lanRunningUnderTest()) {
      // A phone reply stranded behind an agy that has since exited is resumed (core/antigravity-inbox).
      const stranded = await sweepStrandedReplies(SESSIONS_DIR, sessionId, record);
      if (stranded.resumed) traceFocus({}, { event: "reply", sessionId, agent: "antigravity", result: "resumed-stranded" });
      if (stranded.refused.length > 0) {
        traceFocus({}, { event: "reply", sessionId, agent: "antigravity", result: "resume-died", reason: "agy exited before its first step", mids: stranded.refused });
      }
      // `w` (waking: no Cancel) or `x` must reach the phone now, not at the resumed run's first hook.
      if (config && (stranded.resumed || stranded.refused.length > 0)) {
        await publishReplyReceipts(config, sessionId, SESSIONS_DIR).catch(() => {});
      }
    }
    if (verdict === "keep") {
      // Long-lived Plan verification runs before the done-debt net: a killed/old Stop may have left a
      // donePending record whose terminal state is precisely what still needs classification.
      let planVerificationHandled = false;
      if (config && record) {
        const verification = await correctPlanPickerVerification(config, path, sessionId, record, {
          ...(deps.threadWaitState ? { threadWaitState: () => deps.threadWaitState!(sessionId) } : {}),
        });
        if (verification === "revoked") return { revoked: true };
        if (verification === "corrected") delivered = true;
        planVerificationHandled = verification === "corrected" || verification === "pending";
      }
      if (planVerificationHandled) {
        remaining++;
        continue; // the sweep snapshot is stale after any correction; no competing net may use it
      }
      // Undelivered-done reconcile BEFORE everything else: a record can carry a done the worker never
      // received (the hook's write-before-POST ordering — see correctPendingDone), and until that debt
      // is settled the worker's view of this session is a stale "update", so no other net's decision
      // about it is meaningful. Handling it (delivered, retrying, or capped) makes this net the
      // session's owner for the sweep — retire, the correctives and the heartbeat all stand down, so a
      // just-repaired done gets to be the phone's last word before retirement can drop the row.
      let pendingDoneHandled = false;
      if (config && record) {
        const pendingDone = await correctPendingDone(config, path, sessionId, record, now);
        if (pendingDone === "revoked") return { revoked: true };
        if (pendingDone === "corrected") delivered = true; // its done 2xx'd → the pairing is alive
        pendingDoneHandled = pendingDone === "corrected" || pendingDone === "pending";
      }
      // Idle-done RETIRE next: any terminal row whose last REAL event is >1 h old gets a blob-less
      // op:end. Codex retains only an invisible real-TUI owner marker, preventing discoverLive from
      // undoing the retirement; other rows delete normally. Working / needsAttention never qualify.
      // Same no-resurrection rule as the reap below: a retire is a blob-less end too.
      if (config && record && !pendingDoneHandled && !courierOwns(sessionId)) {
        const retire = await retireDoneStale(config, path, sessionId, record, now);
        if (retire === "revoked") return { revoked: true };
        if (retire !== "skip") {
          if (retire === "retired") delivered = true; // its op:end 2xx'd → the pairing is alive
          continue; // record deleted or replaced by an invisible owner marker; never heartbeated
        }
      }
      remaining++;
      // `!pendingDoneHandled`: the undelivered-done net took this session this sweep, so nothing below
      // may POST for it (the in-memory `record` is also stale w.r.t. that net's rewrite).
      if (config && record && !pendingDoneHandled) {
        // Idle-provisional corrective FIRST: a discovery row advertised "working" whose TUI has gone
        // idle gets its one op:done before anything else could heartbeat the stale working blob.
        // Gated to provisional records of a probe-capable agent (codex); everything else no-ops.
        const idleFix = await correctIdleProvisional(config, path, sessionId, record);
        if (idleFix === "revoked") return { revoked: true };
        if (idleFix === "corrected") delivered = true; // it POSTed a done → a 2xx landed
        // A Stop/notify-classified Codex Plan picker stays needsAttention until the rollout proves the
        // Mac answered it. Clear that explicit episode before the generic correctives/heartbeat; a
        // failed/unknown probe leaves it untouched and the heartbeat sustains the pending state.
        const planResolution = await correctResolvedPlanPicker(config, path, sessionId, record, {
          ...(deps.threadWaitState ? { threadWaitState: () => deps.threadWaitState!(sessionId) } : {}),
          tuiCandidates: readAllRecords,
        });
        if (planResolution === "revoked") return { revoked: true };
        const resolvedPlan = planResolution === "corrected";
        const planResolutionHandled = resolvedPlan || planResolution === "pending";
        if (resolvedPlan) delivered = true;
        // Ordering is the guardrail: run the interrupt-recovery net next. If either net corrected the
        // session (POSTed a done), it is effectively done, so we must NOT also heartbeat it — the
        // returned flags carry that. Only a clean, alive, quiet, uncorrected session gets a
        // heartbeat, which re-sends its last blob to re-arm the island's stale-date.
        const corrected = planResolutionHandled ? "uncorrected" : await correctInterrupt(config, path, sessionId, record, now);
        if (corrected === "revoked") return { revoked: true }; // gone this POST → gated teardown in run()
        if (corrected === "corrected") delivered = true; // it POSTed a done → a 2xx landed
        // "corrected" OR "pending" both mean the interrupt net has taken ownership of this session this
        // sweep (delivered a done, or is bounded-retrying / just settled it locally): the other nets and
        // the heartbeat must all stand down so they can't re-raise the stale needsAttention state.
        const interruptHandled = corrected === "corrected" || corrected === "pending";
        // Pending-approval backstop: only if the interrupt-net didn't just take the session. Re-raises
        // needsAttention when a DROPPED Codex PermissionRequest (openai/codex#16430) left the session
        // silently blocked. Claude's adapter offers no classifier, so this no-ops for Claude records.
        let flaggedAttention = false;
        if (!planResolutionHandled && !interruptHandled) {
          const attn = await correctPendingApproval(config, path, sessionId, record, now);
          if (attn === "revoked") return { revoked: true };
          if (attn === "corrected") { delivered = true; flaggedAttention = true; }
        }
        // Idle-session reap: Claude keeps its historical event/transcript silence rule. Codex additionally
        // needs a correlated live TUI + readable exact rollout proving no turn is open. Only if no earlier
        // net already finished the turn this sweep.
        let reapedIdle = false;
        if (idleFix !== "corrected" && !planResolutionHandled && !interruptHandled && !flaggedAttention) {
          const idleClaude = await correctIdleClaude(config, path, sessionId, record, now);
          if (idleClaude === "revoked") return { revoked: true };
          // "corrected" (delivered a done) OR "pending" (bounded-retrying / just pinned done locally) both
          // mean the reap OWNS this session this sweep — the title net + the heartbeat must stand down so
          // they can't re-raise or re-arm it; only a delivered done counts toward `delivered`.
          if (idleClaude === "corrected" || idleClaude === "pending") reapedIdle = true;
          if (idleClaude === "corrected") delivered = true;
        }
        // Codex title-repair: heal a session that shipped title:"" from a SessionStart and then had every
        // later hook dropped (openai/codex#16430) — by sweep time the session_index thread_name / rollout
        // user_message are on disk. Only when nothing else corrected this sweep (a done row with a blank
        // title is fixed on a later sweep, since the record persists); no-ops for claude / titled records.
        let repairedTitle = false;
        if (idleFix !== "corrected" && !planResolutionHandled && !interruptHandled && !flaggedAttention && !reapedIdle) {
          const titleFix = await repairTitle(config, path, sessionId, record);
          if (titleFix === "revoked") return { revoked: true };
          if (titleFix === "corrected") { delivered = true; repairedTitle = true; }
        }
        const netOwned = idleFix === "corrected" || planResolutionHandled || interruptHandled || flaggedAttention || reapedIdle || repairedTitle;
        // Undelivered-update debt (see correctPendingUpdate): only for a session no net above took this
        // sweep. A resend IS this sweep's beat — it carries the same blob — so the heartbeat stands down.
        let resent = false;
        // Re-pair reseal (see resealForPairing) — before the debt net, which can't send an old-key blob.
        if (!netOwned) {
          const reseal = await resealForPairing(config, path, sessionId, record, now);
          if (reseal === "revoked") return { revoked: true };
          if (reseal === "corrected") delivered = true;
          resent = reseal === "corrected" || reseal === "pending";
        }
        if (!netOwned && !resent) {
          const pendingUpdate = await correctPendingUpdate(config, path, sessionId, record, now);
          if (pendingUpdate === "revoked") return { revoked: true };
          if (pendingUpdate === "corrected") delivered = true;
          resent = pendingUpdate === "corrected" || pendingUpdate === "pending";
        }
        // D38: the greet stands down while the courier still owns this session (see courierOwnsNow): a
        // greet that beats the courier's frame makes the relay drop that frame as stale. Retried next sweep.
        // D38, refined: nor while the hook that just wrote this record is still on its way to sending its own
        // frame (recordWrittenRecently: the gap between the record write and the frame write).
        const greet = (pairingIsNew || lanHintPublisher.due(lanConfig))
          && !(await recordWrittenRecently(path)) && !(await courierOwnsNow(sessionId));
        const beatKind = heartbeatKind(record, now, heartbeatAt.get(sessionId), waitingBeatAt, netOwned || resent, greet);
        // The staleness beat is the ONLY thing keeping a hook-quiet session's stale-date armed, so it gets
        // the long budget (the default 2 s loses to a relay that answers in 2–3 s) and, in exchange,
        // shares the debt net's back-off so an offline Mac is not charged 5 s per quiet session per sweep.
        const slow = beatKind === "stale";
        if (beatKind !== "none" && !(slow && !resendAllowed(now))) {
          // A marked Codex question is withheld its mark while a hold is live (see attentionKindField);
          // the marker read costs one file stat only for a record that carries the mark.
          const held = record.attentionKind === "userInput" && await decisionHoldIsLive(sessionId, now);
          const beat = buildHeartbeatEnvelope(sessionId, record, Date.now(), config.pairingId, held);
          // delivered only: a failed heartbeat mutates NOTHING (not the record, not even the throttle),
          // so quietness stays true and it's retried next sweep. A record with no stored blob yields
          // a null envelope — nothing to send, so it simply isn't heartbeated.
          if (beat) {
            const detail: PostDetail = {};
            const outcome = await postEvent(config, beat, slow ? { timeoutMs: PENDING_UPDATE_POST_TIMEOUT_MS, detail } : {});
            if (slow && outcome !== "revoked") {
              const backoffMs = noteResend(outcome === "delivered", now);
              if (outcome !== "delivered") {
                traceFocus({}, { event: "heartbeat", sessionId, outcome, status: detail.status, error: detail.error, ms: detail.ms, backoffMs });
              }
            }
            if (outcome === "revoked") return { revoked: true };
            if (outcome === "delivered") {
              heartbeatAt.set(sessionId, now); // a fast beat IS a heartbeat — it advances both clocks
              if (beatKind === "waiting") waitingBeatAt = now;
              if (beatKind === "greet") greetDelivered = true;
              delivered = true;
            }
          }
        }
      }
      continue;
    }
    // NO RESURRECTION: the reap's and the stale path's blob-less end is the relay's HARD DELETE. While the
    // courier still has a frame of this session waiting or on its way, that frame would land after the
    // delete, find no row, and recreate it as a phantom nobody reaps. So the hard end waits:
    // the courier finishes (or gives up on) its frames within its 5 s budget each, and the next sweep ends
    // the session behind them. The agent is dead, so no new frame of this session can appear meanwhile.
    if ((verdict === "end" || verdict === "stale") && config && record && courierOwns(sessionId)) {
      remaining++;
      continue;
    }
    if (verdict === "end" && config && record) {
      // delivered gates deletion: a 401/500 (bad secret, Worker error) is NOT success, so we keep the
      // file and retry next sweep rather than silently dropping the session. A 404 means the pairing
      // itself is gone → bail and let the loop tear the config down.
      const detail: PostDetail = {};
      const outcome = await postEvent(config, buildEndEnvelope(sessionId, now, record), { detail });
      if (record.provisional === true) {
        traceFocus({}, { event: "provisional-end", sessionId, by: "reap", outcome, status: detail.status, error: detail.error, ms: detail.ms });
      }
      if (outcome === "revoked") return { revoked: true };
      if (outcome !== "delivered") {
        remaining++;
        continue;
      }
      delivered = true; // the reap POST landed 2xx → the pairing is alive
    }
    if (verdict === "stale" && config && record) {
      // 24 h-abandoned session (its POSTs have kept failing, or the machine slept through the death):
      // POST a best-effort terminal end so the phone's row RESOLVES instead of orphaning until the
      // worker's TTL (never silent-vanish), then fall through to delete REGARDLESS — unlike the dead-pid
      // reap, the staleness cap exists to STOP retrying, so a failed POST here does not keep the file.
      // A revoke still bails the whole sweep so the loop can tear the pairing down.
      const outcome = await postEvent(config, buildEndEnvelope(sessionId, now, record));
      if (outcome === "revoked") return { revoked: true };
      if (outcome === "delivered") delivered = true;
    }
    heartbeatAt.delete(sessionId); // session is being removed → drop its throttle entry
    clearDoneAttempts(sessionId); // …and its corrective-done retry count (a new session must start at 0)
    try {
      await unlink(path);
    } catch {
      // Already gone (raced with another sweep or a SessionEnd hook) — fine.
    }
    await forgetDevinGrants(path);
  }
  // Claim the greet only once an envelope actually landed. With no sessions on disk there is nothing
  // to greet WITH, so the flag stays unclaimed and the very first session to appear gets the beat.
  if (config !== null && greetDelivered) greetedPairingId = config.pairingId;
  return { revoked: false, remaining, delivered };
}

/** Apply one watchdog-observed gone (404/410) sweep against the SHARED strike counter and decide
 *  whether to tear the local pairing down NOW. Mirrors the hook's guard exactly — same counter file,
 *  same GONE_STRIKE_LIMIT — so a single transient gone from the watchdog behaves like a transient
 *  failure (retry next cycle, no teardown) and only a genuine revoke, which 404s every POST, reaches
 *  the limit. Returns true iff the caller should call removeRevokedConfig (and exit if it tore down). Exported so the
 *  strike-gate decision is unit-testable without driving the whole run() loop. Path injectable for
 *  tests. */
export async function goneStrikeShouldTeardown(pairingId: string, goneStrikesPath?: string): Promise<boolean> {
  return (await recordGoneStrike(pairingId, goneStrikesPath)) >= GONE_STRIKE_LIMIT;
}

/** One watchdog cycle's verdict on the shared gone streak. `goneFor`: a /cc/event POST or a presence ping
 *  answered 404/410 → a strike, against the pairingId that request was sent for, via goneStrikeShouldTeardown ("teardown" at the limit, else "retry"). Do
 *  NOT tear down on the first one — a single gone can be a transient/racing delete (worker redeploy, KV
 *  eventual consistency); a genuine revoke 404s every request, so the streak reaches GONE_STRIKE_LIMIT
 *  within a couple of cycles. Otherwise a delivered sweep proves the pairing alive and clears any stray
 *  strike — EXCEPT for a free pairing, whose "delivered" is postEvent's local short-circuit, not a 2xx:
 *  resetting on it would wipe every strike presence records, and a revoked free pairing would never
 *  tear down. Paths injectable for tests. */
export async function settleGoneStrikes(
  goneFor: string | null, delivered: boolean, paths: { goneStrikesPath?: string; freeModePath?: string } = {},
): Promise<"teardown" | "retry" | "ok"> {
  if (goneFor !== null) return (await goneStrikeShouldTeardown(goneFor, paths.goneStrikesPath)) ? "teardown" : "retry";
  if (delivered && !(await isFreeMode(Date.now(), paths.freeModePath))) await resetGoneStrikes(paths.goneStrikesPath);
  return "ok";
}

// --- Codex remote-input bridge supervision (presence-gated, deadline-decoupled) ----------------
//
// The bridge attaches to the SHARED codex app-server through `codex app-server proxy`, and a real
// request_user_input response must return on that same process. Two rules the sweep loop depends on:
//
//   PRESENCE GATE — construct/start it ONLY while a Codex app-server daemon is actually up. Unguarded,
//   a Claude-only user (no codex installed, or codex installed but never run as a daemon) got a fresh
//   `codex` child spawned on every cycle forever. The probe is one bounded CONNECT to the control socket
//   (codexAppServerSocketAvailable), cheap enough to re-run EVERY sweep — so a user who starts the
//   daemon later gets the bridge without restarting the watchdog, and a daemon that goes away stops it.
//   It is a connect and not a stat because a dead daemon can leave its socket FILE behind, and a stat
//   read that corpse as a healthy daemon (see the 2026-08-09 note below).
//
//   DEADLINE — never let the sweep cadence depend on Codex responsiveness. A wedged proxy child (spawned,
//   never writes, never exits) used to freeze the whole loop at `await bridge.start()`: no reap, no
//   heartbeat, no discovery, no gone-strike teardown — with the pidfile still claimed, so nothing could
//   replace us either. Bridge work now runs DETACHED behind a deadline; the loop never awaits it.
//
//   RECOVERY + HONESTY (2026-08-04) — the presence gate is correct but it used to fail SILENTLY, and the
//   thing it silently disables is the ONLY path by which a phone can answer a Codex TUI
//   `request_user_input` (codex-remote-input builds the questions and injects the answer through
//   answerAppServer → client.answerUserInput; there is no hook-shaped substitute — see the deletion note
//   in core/permission). A daemon that died at 22:14 therefore turned every Codex question into an
//   attention row nobody could answer, with nothing anywhere saying why. So absence now does two things:
//     1. TRIES ONCE PER COOLDOWN to bring the daemon back (`codex app-server daemon start`), detached,
//        bounded, non-interactive, every failure traced and none thrown; and
//     2. RAISES A BREADCRUMB (`cxbridge:down` in the Codex `dbg` tail) for as long as the socket is gone.
//   ORDERING TRUTH: starting the daemon does NOT rescue an already-running TUI — a Codex TUI launched
//   with no daemon hosts its conversation in-process and can never retro-attach. The attempt buys the
//   NEXT session, and the breadcrumb's wording promises nothing more.
//
//   TWO WAYS TO LEARN THE DAEMON IS GONE (2026-08-09) — the recovery above was real but unreachable,
//   because BOTH halves of it hung off a probe that was a `stat`, and the daemon that died that day left
//   its socket file behind. The supervisor believed a corpse, built a bridge on it, and `codex app-server
//   proxy` died on the spot 240 times over five hours; every one of those errors was traced and none of
//   them was ever interpreted. So the supervisor now concludes "daemon down" from EITHER signal:
//     PROBE — a connect, not a stat, so a stale socket reads as absent (core/shared); and
//     THE BRIDGE'S OWN ERRORS — CODEX_PROXY_STDOUT_ENDED means proxy lost the control socket it exists to
//       relay, which is the daemon's death reported by the one component that had already noticed.
//   Both land in the same place: raise the breadcrumb, and arm the SAME cooldown-gated restart, so the
//   two signals together can never attempt more starts than one signal alone.

/** The running loop's bridge teardown, published so the SIGTERM/SIGINT handler can stop the proxy child
 *  through the same path run()'s `finally` uses. Undefined outside a live run(). */
let activeBridgeShutdown: (() => void) | undefined;

/** The running loop's Codex interrupt, published for drainCommands the same way activeBridgeShutdown is
 *  published for the signal handler: the LAN listener's sink is a module function with no handle on
 *  run()'s supervisor. Undefined outside a live run(). */
let activeCodexInterrupt: ((threadId: string, turnId: string) => Promise<CodexTurnInterruptResult>) | undefined;

/** The running loop's LAN listener teardown, published for the SIGTERM/SIGINT handler for the same
 *  reason activeBridgeShutdown is: default signal handling skips run()'s `finally`, and a leaked
 *  listening socket would keep the successor watchdog from re-binding the persisted port. */
let activeLanShutdown: (() => void) | undefined;

/** How long a detached bridge operation may run before the supervisor stops waiting on it. It is NOT a
 *  cancel (the underlying client owns its own retry/backoff) — it just bounds the supervisor's own
 *  bookkeeping so a wedged child can never pin an in-flight operation forever. */
const BRIDGE_OP_DEADLINE_MS = 15_000;
/** Picker status is advisory; a slow daemon must not stretch the five-second sweep cadence. */
const PLAN_PICKER_STATUS_QUERY_DEADLINE_MS = 2_000;

/** Race a promise against a timer, resolving `undefined` at the deadline. The work keeps running (we
 *  can't cancel a child's IO), but the caller stops waiting. The timer is unref'd where the runtime
 *  supports it so it can never hold the process open. */
export function withDeadline<T>(work: Promise<T>, ms: number): Promise<T | undefined> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<undefined>((resolve) => {
    timer = setTimeout(() => resolve(undefined), ms);
    (timer as unknown as { unref?: () => void }).unref?.();
  });
  return Promise.race([work, deadline]).finally(() => { if (timer) clearTimeout(timer); });
}

/** How often the supervisor RE-ARMS a live bridge by calling start() again. The app-server client
 *  retries with exponential backoff and, after enough consecutive failures, deliberately PARKS itself in
 *  a clean restartable state ("stopped": no transport, no timer) — by design it then stays off until
 *  someone calls start() again, and that someone is us. The parked state is normally detected exactly
 *  (the client reports its give-up through onError; see GIVE_UP_PATTERN), and this interval is the
 *  BACKSTOP for every state we cannot observe from outside the bridge. 10 min: re-arming is nearly free
 *  (start() on a ready client resolves immediately and just refreshes subscriptions) and it only ever
 *  runs while a Codex daemon socket genuinely exists, so it can never become the old spawn loop. */
const BRIDGE_REARM_MS = 600_000;

/** The client's give-up report ("…reconnect gave up after N consecutive failures"). Matching it lets the
 *  supervisor re-arm on the NEXT sweep instead of waiting out BRIDGE_REARM_MS. Deliberately loose and
 *  non-load-bearing: if the wording ever drifts, the interval above still re-arms. */
const GIVE_UP_PATTERN = /gave up/i;

/** Does this bridge error mean the shared DAEMON is gone (as opposed to one unlucky connection)? Exactly
 *  one shape qualifies: `codex app-server proxy` ending its stdout unbidden, i.e. the relay lost the
 *  control socket it exists to relay. Deliberately narrow — a transport parse error, a refused answer or
 *  a protocol surprise says nothing about the daemon's liveness, and the sweep's own probe already covers
 *  every case that does. Never throws: an exotic error object reads as "not daemon-down". */
function isDaemonDownError(error: Error): boolean {
  try {
    return String(error.message ?? "").includes(CODEX_PROXY_STDOUT_ENDED);
  } catch {
    return false;
  }
}

/** At most ONE `codex app-server daemon start` attempt per this window, counted from the moment the
 *  attempt is launched (not from its outcome), so a slow or wedged start cannot let a second one in.
 *  Five minutes: long enough that a machine with no codex installed spends effectively nothing on this
 *  forever, short enough that a user who fixes their install sees the bridge come back within one coffee
 *  refill. It is NOT a retry budget — there is no cap on total attempts, because the honest recovery for
 *  a daemon that died hours ago is exactly "try again periodically". */
const BRIDGE_DAEMON_START_COOLDOWN_MS = scaled(300_000, timeScale()); // NOMO_TIME_SCALE: test seam (test-seams.ts)

/** Is the Codex app-server control socket missing as of the most recent sweep? Module-level because the
 *  blob builders below are pure functions called from a dozen places and threading a flag through all of
 *  them would be pure noise; run() republishes it from the supervisor once per cycle. Defaults to FALSE
 *  so nothing that never runs a sweep (every unit test of a builder, the LAN read path) can accidentally
 *  stamp the marker. */
let codexBridgeDown = false;

/** Publish the sweep's observation. Exported for tests and for run()'s once-per-cycle republish. */
export function setCodexBridgeDown(down: boolean): void {
  codexBridgeDown = down;
}

/** The current observation, read by the Codex blob builders when they stamp `dbg`. */
export function codexBridgeIsDown(): boolean {
  return codexBridgeDown;
}

/** The slice of CodexRemoteInputBridge the supervisor drives (start/stop/refresh). Declared structurally
 *  so tests can drive the supervisor with a fake and the real class stays untouched. */
export interface RemoteInputBridgeLike {
  start(): Promise<unknown>;
  stop(): Promise<void>;
  refreshSubscriptions(): Promise<void>;
  readThreadWaitState?(threadId: string): Promise<CodexThreadWaitState>;
  interruptTurn?(threadId: string, turnId: string): Promise<CodexTurnInterruptResult>;
}

/** How the supervisor learned the daemon is gone: the sweep's own probe, or the bridge reporting that
 *  `codex app-server proxy` lost the control socket. Both drive the identical response; the distinction
 *  exists so the trace says which one spoke first. */
export type DaemonDownCause = "socket-unavailable" | "proxy-stdout-ended";

/** Injectable seams for the bridge supervisor. */
export interface BridgeSupervisorDeps {
  /** Is a Codex app-server daemon present right now? Defaults to the bounded control-socket connect. */
  probe?: () => Promise<boolean>;
  /** WHY the socket is unusable, read ONCE per outage for the trace line (never per sweep — it costs an
   *  extra syscall pass). Defaults to the real stale/absent/live classification. */
  diagnose?: () => Promise<CodexAppServerSocketState>;
  /** Builds a bridge for a pairing, wired to the supervisor's error sink. Defaults to the real
   *  CodexRemoteInputBridge. */
  create?: (config: Config, options: { onError: (error: Error) => void }) => RemoteInputBridgeLike;
  /** Runs bridge work OFF the sweep path. Defaults to fire-and-forget behind BRIDGE_OP_DEADLINE_MS with
   *  every rejection swallowed — the daemon's contract is silence, and a bridge failure must never
   *  surface as an unhandled rejection nor stall the loop. Tests inject a collector to await the work. */
  detach?: (work: () => Promise<unknown>) => void;
  /** Diagnostic passthrough for bridge/client errors (the daemon itself reports nothing — silence is the
   *  contract — but the supervisor still inspects them to spot a parked client). */
  onError?: (error: Error) => void;
  /** Best-effort recovery for an ABSENT daemon: `codex app-server daemon start`. Defaults to the real
   *  bounded, non-interactive, never-throwing spawn. Resolves true only when the control socket is
   *  genuinely there afterwards. */
  startDaemon?: () => Promise<boolean>;
  /** Local-only trace sink for the start attempts (never stdout, never the wire). */
  trace?: (event: object) => void;
  now?: () => number;
}

/** Drives the Codex remote-input bridge alongside the sweep loop. `sync` is called once per cycle with
 *  the CURRENT config and returns as soon as the bookkeeping is done — never after the bridge's IO. */
export function createBridgeSupervisor(deps: BridgeSupervisorDeps = {}) {
  const probe = deps.probe ?? (() => codexAppServerSocketAvailable());
  const diagnose = deps.diagnose ?? (() => codexAppServerSocketState());
  const create = deps.create
    ?? ((config: Config, options: { onError: (error: Error) => void }) =>
      new CodexRemoteInputBridge(config, options) as RemoteInputBridgeLike);
  const detach = deps.detach ?? ((work: () => Promise<unknown>) => {
    void withDeadline(Promise.resolve().then(work), BRIDGE_OP_DEADLINE_MS).catch(() => {});
  });
  const now = deps.now ?? Date.now;
  // Under `bun test` the default is a NO-OP: a unit test that drives an absent socket must never spawn a
  // real `codex` on the developer's machine (same guard, same reason, as the hold-marker writers in
  // core/permission). Tests that exercise the recovery inject `startDaemon`.
  const startDaemon = deps.startDaemon
    ?? (lanRunningUnderTest() ? async () => false : () => startCodexAppServerDaemon());
  const trace = deps.trace ?? ((event: object) => traceSession(event));
  let bridge: RemoteInputBridgeLike | undefined;
  let pairingId: string | undefined;
  let lastStartAt = 0;
  /** The client told us it gave up reconnecting → re-arm on the very next sweep. */
  let parked = false;
  /** Was the control socket missing on the most recent PAIRED sync? Read by run() to publish the
   *  `cxbridge:down` breadcrumb, and reset the moment the socket comes back. */
  let daemonDown = false;
  /** When the last daemon start attempt was LAUNCHED (0 = never). Stamped before the work is detached so
   *  the cooldown holds even while an attempt is still in flight. */
  let lastDaemonStartAt = 0;
  /** Which signal has already been REPORTED for the current outage, so the trace carries one line per
   *  outage instead of one per error (the 2026-08-09 outage produced 240 identical error lines and no
   *  conclusion). Cleared the moment a probe finds the daemon back, so a later outage speaks again. */
  let reportedDownCause: DaemonDownCause | undefined;

  /** THE diagnosis line. One `codex-bridge-down` per outage, naming the signal, the socket's real state
   *  (`stale` = a dead daemon left its file behind — the case that used to be invisible), what is broken
   *  while it lasts, and what recovery can and cannot do. The detail is fetched off the sweep path
   *  because it costs a second probe pass; only its absence would be worth hurrying for. */
  const reportDown = (cause: DaemonDownCause): void => {
    if (reportedDownCause === cause) return; // this outage has already been named
    reportedDownCause = cause;
    detach(async () => {
      let socket: CodexAppServerSocketState = "absent";
      try { socket = await diagnose(); } catch { /* the classification is best-effort */ }
      trace({
        event: "codex-bridge-down", cause, socket,
        impact: "codex request_user_input cannot be answered from the phone",
        recovery: `codex app-server daemon start, at most once per ${BRIDGE_DAEMON_START_COOLDOWN_MS / 60_000}min; helps the NEXT codex session, never a running TUI`,
      });
    });
  };

  /** The bridge's error sink: watch for the client's give-up so the re-arm is prompt, notice a daemon
   *  death the probe has not caught up with yet, then pass through. */
  const onError = (error: Error): void => {
    try { if (GIVE_UP_PATTERN.test(error.message)) parked = true; } catch { /* exotic error object */ }
    // `proxy stdout ended` is the daemon's death certificate, delivered by the only component that saw it.
    // Acting on it here means the outage self-heals even if the probe were ever to regress to a `stat`:
    // the breadcrumb goes up now (run() republishes it on this same cycle) and the restart is armed under
    // the SAME cooldown the probe path uses, so no combination of signals can produce a restart storm.
    if (isDaemonDownError(error)) {
      daemonDown = true;
      reportDown("proxy-stdout-ended");
      tryStartDaemon();
    }
    try { deps.onError?.(error); } catch { /* a broken reporter must not break the supervisor */ }
  };

  /** Drop the current bridge (detached — a wedged child must not stall the caller). */
  const teardown = (): void => {
    const dying = bridge;
    bridge = undefined;
    pairingId = undefined;
    parked = false;
    if (dying) detach(() => dying.stop());
  };

  /** (Re-)arm the connection. start() is idempotent: on a READY client it resolves immediately and just
   *  refreshes subscriptions, so calling it periodically is safe. */
  const arm = (target: RemoteInputBridgeLike): void => {
    lastStartAt = now();
    parked = false;
    detach(() => target.start());
  };

  /** Absent socket → try to bring the daemon back, at most once per BRIDGE_DAEMON_START_COOLDOWN_MS.
   *  DETACHED like every other bridge operation: the sweep must never wait on `codex` starting, and a
   *  binary that hangs must cost this loop nothing. The cooldown stamp is taken BEFORE detaching, so the
   *  five-second sweep cadence cannot fire a second attempt while the first is still running. Every
   *  failure mode is inside startDaemon (which never throws); we only record the decision. */
  const tryStartDaemon = (): void => {
    const at = now();
    if (lastDaemonStartAt !== 0 && at - lastDaemonStartAt < BRIDGE_DAEMON_START_COOLDOWN_MS) return;
    lastDaemonStartAt = at;
    try { trace({ event: "codex-daemon-start", outcome: "attempt" }); } catch { /* tracing is never fatal */ }
    detach(async () => {
      // The result is deliberately NOT acted on here: the next sweep's own socket probe is the single
      // source of truth for "is there a daemon", and a successful start therefore builds the bridge on
      // the very next cycle rather than through a second, racier code path.
      await startDaemon().catch(() => false);
    });
  };

  return {
    /** One cycle of supervision. Unpaired → tear down. Paired but no Codex daemon → tear down (and never
     *  construct one, so a Claude-only machine never spawns `codex` at all). Paired + daemon present →
     *  (re)create on a pairing change, re-arm a parked/stale connection, else refresh subscriptions. All
     *  bridge IO is detached. */
    async sync(config: Config | null): Promise<void> {
      if (!config) {
        teardown();
        daemonDown = false; // unpaired: there is no Codex row to be honest to
        reportedDownCause = undefined;
        return;
      }
      let available = false;
      try { available = await probe(); } catch { available = false; }
      if (!available) {
        teardown(); // daemon went away (or never existed) → stop the bridge, keep the sweep running
        // …but do NOT stop there: silence here is what made a dead daemon look like a working one for a
        // whole day. Try to bring it back (bounded, cooldown-gated, detached), name the outage once in the
        // trace, and raise the breadcrumb meanwhile — the attempt is for the NEXT Codex session, never for
        // a TUI already running.
        daemonDown = true;
        reportDown("socket-unavailable");
        tryStartDaemon();
        return;
      }
      daemonDown = false;
      reportedDownCause = undefined; // the outage is over; a future one gets its own line
      if (!bridge || pairingId !== config.pairingId) {
        teardown();
        const next = create(config, { onError });
        bridge = next;
        pairingId = config.pairingId;
        arm(next);
        return;
      }
      const current = bridge;
      // A client that gave up reconnecting stays OFF until start() is called again — so re-arm it (the
      // socket probe above just proved a daemon is there to reach), and re-arm periodically anyway to
      // cover the parked states we cannot observe from outside the bridge.
      if (parked || now() - lastStartAt >= BRIDGE_REARM_MS) {
        arm(current);
        return;
      }
      detach(() => current.refreshSubscriptions());
    },
    /** Final teardown for the loop's `finally` / a signal handler. */
    shutdown(): void {
      teardown();
    },
    /** Query only an already-pending picker. Socket absence, bridge startup, protocol drift, and
     *  timeout all fail open to "unavailable"; the hard marker TTL remains authoritative. */
    async threadWaitState(threadId: string): Promise<CodexThreadWaitState> {
      if (!bridge?.readThreadWaitState) return "unavailable";
      let available = false;
      try { available = await probe(); } catch { return "unavailable"; }
      if (!available) return "unavailable";
      try {
        return await withDeadline(
          bridge.readThreadWaitState(threadId),
          PLAN_PICKER_STATUS_QUERY_DEADLINE_MS,
        ) ?? "unavailable";
      } catch {
        return "unavailable";
      }
    },
    /** The phone's "Interrupt" for a Codex turn. No probe here: a bridge that is not ready answers
     *  "unavailable" itself, and the deadline keeps a wedged proxy from pinning the command drain. */
    async interruptTurn(threadId: string, turnId: string): Promise<CodexTurnInterruptResult> {
      if (!bridge?.interruptTurn) return "unavailable";
      try {
        return await withDeadline(bridge.interruptTurn(threadId, turnId), BRIDGE_OP_DEADLINE_MS) ?? "failed";
      } catch {
        return "failed";
      }
    },
    /** Whether a bridge is currently constructed (test/diagnostic seam). */
    get active(): boolean {
      return bridge !== undefined;
    },
    /** Was the Codex control socket missing on the last PAIRED sync? run() republishes this to the blob
     *  builders as the `cxbridge:down` breadcrumb. */
    get daemonDown(): boolean {
      return daemonDown;
    },
  };
}

/** Claim the single-instance pidfile. Returns false if another *live* watchdog on the SAME build already
 *  holds it, so this instance can exit immediately.
 *
 *  Two things this refuses to be fooled by (see the pidfile note in core/shared):
 *   - a RECYCLED pid — a reboot-surviving pidfile whose pid now belongs to some unrelated process. Trusting
 *     kill(pid,0) there blocked every future watchdog forever; watchdogHolderIsLive `ps`-verifies the
 *     command line, so a recycled pid reads as STALE and we claim it.
 *   - a live incumbent on a DIFFERENT build — we were spawned by ensureWatchdog precisely because it wants
 *     the new bundle running, and it SIGTERMs the incumbent in the same breath. Backing off there would
 *     leave the old code running (and would re-loop: the next hook SIGTERMs + spawns again), so a
 *     version-mismatched incumbent is taken over. Its own release is ownership-checked, so it can never
 *     stomp our claim on the way out. */
async function claimSingleInstance(): Promise<boolean> {
  // OUR bundle's identity, read once. It is stamped into the pidfile so a later hook can tell that a
  // rebuild happened under an unchanged version (see watchdogBuildStamp) — and it is the same test
  // applied here, so a same-version incumbent running DIFFERENT code is taken over rather than deferred
  // to. Without that, ensureWatchdog would SIGTERM the stale daemon and its replacement would politely
  // back off, leaving the machine with no watchdog at all.
  const build = watchdogBuildStamp();
  try {
    const holder = parseWatchdogPidfile(readFileSync(WATCHDOG_PID_PATH, "utf8"));
    if (holder && holder.pid !== process.pid && watchdogHolderIsLive(holder.pid)
        && ((holder.version === PLUGIN_VERSION && !watchdogBuildDiffers(holder.build, build))
          // A live NEWER daemon is never overthrown (2.5.3): an older hook that raced an eviction can
          // spawn us while the newer one is claiming, and taking over would hand the command queue back
          // to code that cannot serve it. Highest version wins here too, as in ensureWatchdog.
          || (holder.version !== undefined && watchdogVersionOutranks(holder.version, PLUGIN_VERSION)))) {
      return false;
    }
  } catch {
    // No pidfile (or unreadable) → free to claim.
  }
  await atomicWrite(WATCHDOG_PID_PATH, formatWatchdogPidfile(process.pid, PLUGIN_VERSION, build));
  return true;
}

export interface WatchdogOwnershipDeps {
  pidPath?: string;
  pid?: number;
  version?: string;
  readPidfile?: () => string;
}

/** Whether this process still owns the exact pidfile claim it started with. Claim-time exclusion is
 *  not enough: a newer build, reset, unpair, or a racing spawn can replace/remove the pidfile while an
 *  old daemon is asleep or stuck in bridge work. Re-check before EVERY sweep so that displaced daemon
 *  notices on its next turn and retires its children instead of continuing as an ownerless zombie. */
export function isRightfulWatchdogOwner(deps: WatchdogOwnershipDeps = {}): boolean {
  try {
    const pidPath = deps.pidPath ?? WATCHDOG_PID_PATH;
    const holder = parseWatchdogPidfile((deps.readPidfile ?? (() => readFileSync(pidPath, "utf8")))());
    return holder?.pid === (deps.pid ?? process.pid) && holder.version === (deps.version ?? PLUGIN_VERSION);
  } catch {
    return false; // missing/unreadable pidfile means nobody may keep sweeping
  }
}

/** Sweep-boundary ownership gate. `shutdown` is the bridge supervisor's teardown path, which stops
 *  its `codex app-server proxy` child (and remains safe to call again from run()'s finally block). */
export function enforceWatchdogOwnership(shutdown: () => void, deps: WatchdogOwnershipDeps = {}): boolean {
  if (isRightfulWatchdogOwner(deps)) return true;
  try { shutdown(); } catch { /* best-effort child cleanup; finally gets another chance */ }
  return false;
}

/** Does ANOTHER live watchdog hold the pidfile now (a successor that started while we were retiring)? */
export function successorHoldsPidfile(deps: WatchdogIdentityDeps & { pidPath?: string } = {}): boolean {
  const holder = readWatchdogPidfile(deps.pidPath);
  return holder !== null && holder.pid !== process.pid && watchdogHolderIsLive(holder.pid, deps);
}

/** Release the pidfile only if we still own it, so we never stomp a successor's claim. */
function releaseSingleInstance(): void {
  try {
    const holder = parseWatchdogPidfile(readFileSync(WATCHDOG_PID_PATH, "utf8"));
    if (holder && holder.pid === process.pid) unlinkSync(WATCHDOG_PID_PATH);
  } catch {
    // Nothing to release.
  }
}

/** Has this pending pairing outlived the QR's TTL? Uses the stamped createdAt when present (createdAt
 *  + PAIRING_TTL_MS), else falls back to a process-local deadline (this watchdog's spawn time +
 *  PAIRING_TTL_MS) so a pre-createdAt config still gets bounded. Pure so the deadline logic is unit-
 *  testable without a clock or fs. */
export function pendingPairingExpired(pending: PendingConfig, now: number, fallbackDeadline: number): boolean {
  const deadline = typeof pending.createdAt === "number" ? pending.createdAt + PAIRING_TTL_MS : fallbackDeadline;
  return now >= deadline;
}

/** Best-effort delete of a stale pending config on a terminal expiry/gone path, so /status stops
 *  reporting "waiting for phone scan" forever. Tolerates ENOENT. Callers only reach here after
 *  confirming the on-disk config is NOT completed, so a healthy completed config is never deleted. */
async function removePendingConfig(): Promise<void> {
  try {
    await unlink(`${CC_DIR}/config.json`);
  } catch {
    // already gone / raced with a SessionEnd or a re-pair — fine
  }
  // Tear down the sibling pairing PAGE too (it embeds the QR secret + one-time code): on a terminal
  // expiry/gone path the page must not be orphaned next to the now-deleted config. Tolerates ENOENT.
  await unlink(`${CC_DIR}/${PAIR_HTML_FILE}`).catch(() => {});
}

/** One self-heal attempt on a mid-pairing config: if `pair wait` never ran (Ctrl-C, closed terminal)
 *  but the phone claimed, this long-lived process completes the pairing for the PC. One status-check/
 *  complete/ack, silently, with a short (2 s) timeout. Returns:
 *   - "continue" → completed (or transient: pending / network): the config is now valid / retry next
 *                  cycle → keep looping.
 *   - "stop"     → rejected / tampered claim: nothing more to do here, but leave the config in place.
 *   - "cleanup"  → the pending record is gone / was already acked by a concurrent completer AND the
 *                  config did NOT complete under us → genuinely unrecoverable; delete the stale
 *                  pending config and stop instead of spinning on a dead record. */
async function selfHealPairing(pending: PendingConfig): Promise<"continue" | "stop" | "cleanup"> {
  let result: PairPollResult;
  try {
    result = await completePendingPairing(pending, `${CC_DIR}/config.json`, { fetchTimeoutMs: 2000, ackAttempts: 1 });
  } catch {
    return "continue"; // unexpected error → try again next cycle
  }
  if (result.state === "gone" || result.state === "already-completed") {
    // Worker has no claimable record. If a concurrent completer wrote the completed config under us,
    // the pairing succeeded and we simply stop; otherwise it's dead — clean up the pending config.
    return (await loadConfig()) ? "stop" : "cleanup";
  }
  if (result.state === "rejected" || result.state === "tampered") return "stop";
  return "continue"; // completed / pending / network
}

async function run(): Promise<void> {
  if (!(await claimSingleInstance())) return; // another live watchdog owns the beat
  // NOM-242: redact raw argv a pre-2.5.4 plugin left in the trace (once per start; no-op when clean).
  await scrubTraceCommandLines();
  // Process-local fallback deadline for a pending config with no stamped createdAt (older `pair`):
  // bound the self-heal to PAIRING_TTL_MS from THIS watchdog's spawn so an unreachable worker can't
  // keep us polling forever.
  const fallbackDeadline = Date.now() + PAIRING_TTL_MS;
  // Idle-grace clock: the last time a sweep saw ANY session (or we just spawned). While paired we linger
  // up to IDLE_GRACE_MS past this so discovery keeps watching for the next freshly-opened Codex TUI
  // instead of retiring the instant the sessions dir empties (see IDLE_GRACE_MS).
  let lastActiveMs = Date.now();
  // THE BRIDGE'S ERRORS GET A HOME. The Codex relay reports every refused phone answer and every
  // undelivered injection through this sink, and until 2026-08-05 run() passed no `onError` at all — so
  // a rejected answer released the hold in total silence and looked, from the phone, like the card
  // flapping on its own. Local-only, best-effort, and content-free by construction (the reporters carry
  // no question, option or answer text), exactly like every other line in this trace.
  // NOMO_NO_SERVICES (test seam, test-seams.ts): start without the named services. Unset → all run.
  const off = disabledServices();
  const onBridgeError = (error: Error): void => traceSession({
    event: "bridge", error: error.name, msg: String(error.message ?? "").slice(0, 200),
  });
  // "bridge" off = behave as on a machine with no Codex daemon, minus the attempt to start one.
  const bridges = createBridgeSupervisor(off.has("bridge")
    ? { onError: onBridgeError, probe: async () => false, startDaemon: async () => false, trace: () => {} }
    : { onError: onBridgeError });
  activeBridgeShutdown = () => bridges.shutdown();
  activeCodexInterrupt = (threadId, turnId) => bridges.interruptTurn(threadId, turnId);
  // The LAN listener starts only AFTER the single-instance claim: exactly one watchdog per machine may
  // own the socket (and the persisted port in lan.json), and a losing instance returned above without
  // ever reaching here. createLanListener returns immediately — the bind runs off this stack, so a
  // refused/occupied port can never delay the first sweep.
  const lan: LanListener = off.has("lan")
    ? { sync() {}, address: () => null, stop() {}, ready: Promise.resolve(null) }
    : createLanListener({
      onCommand: acceptLanCommand,
      // Phase 2: the listener stores the sealed answer itself (the hook's loopback poll and the Codex
      // relay read that store); this sink only fires the worker echo, off the response path.
      onAnswer: (answer) => { void acceptLanAnswer(answer); },
    });
  activeLanListener = lan;
  // The hook-outbox courier, only AFTER the single-instance claim like the LAN socket: one courier per
  // machine. start() reads the folder once (frames a previous helper left) and watches it;
  // the loop below re-reads it every sweep as the safety net. Held `end` retries ride the same back-off
  // clock as the debt resends.
  const courier = createCourier({ retryAllowed: resendAllowed, noteRetry: (delivered, now) => { noteResend(delivered, now); } });
  activeCourier = courier;
  await courier.start();
  // ONE stop, reached from all three teardown seams: run()'s `finally`, an ownership loss mid-sweep
  // (both via `shutdown`), and the SIGTERM/SIGINT handler (via activeLanShutdown, which default signal
  // handling reaches without running the `finally`). lan.stop() is idempotent, so overlapping seams are
  // free; the try/catch is here rather than at each seam so no caller can forget it.
  const stopLan = (): void => {
    try { lan.stop(); } catch { /* best-effort socket teardown */ }
  };
  const shutdown = (): void => {
    bridges.shutdown();
    stopLan();
    void courier.stop(); // an ownerless daemon must not keep sending; `finally` awaits its last stats line
  };
  activeLanShutdown = stopLan;
  // The Antigravity settle tick, between sweeps (see ANTIGRAVITY_SETTLE_TICK_MS). Skips a tick while the
  // previous one is still running; it owns no other agent's cadence.
  let tickConfig: Config | null = null;
  let ticking = false;
  const settleTimer = setInterval(() => {
    if (ticking || !tickConfig) return;
    ticking = true;
    void antigravitySettleTick(tickConfig).catch(() => 0).finally(() => { ticking = false; });
  }, ANTIGRAVITY_SETTLE_TICK_MS);
  (settleTimer as unknown as { unref?: () => void }).unref?.();
  // NOM-142 daily activity summary: scan now, then hourly, off the sweep path (chunked + yielding, so
  // the first ~2 GB backfill never stalls the 5 s poll). Self-gated on pairing; swallows every error.
  const stopActivity = off.has("activity") ? () => {} : startActivityLoop();
  // 2.5.0 presence: who is coding + waiting yes/no, for every pairing — at once on a change, else every
  // 60 s. Its reply's tier keeps the free-mode marker fresh (or clears it the minute a purchase flips the
  // pairing to Pro). Its answer also feeds the gone-strike streak: a free pairing sends no events, so
  // presence is the only request that can learn the phone revoked it (a 404/410 counts as a strike, any
  // tier answer proves the pairing alive).
  let presenceGoneFor: string | null = null; // the pairing the gone presence ping was sent for
  const stopPresence = off.has("presence") ? async () => {} : startPresenceLoop({
    onResult: async (r, pairingId) => {
      if (r === "gone") presenceGoneFor = pairingId;
      else if (r !== null) await resetGoneStrikes();
    },
  });
  /** The pause between iterations. Under --sweep-once there is no next iteration: drain the outbox and
   *  tell the loop to return (the `finally` below releases the pidfile as on any exit). */
  const pauseOrStop = async (): Promise<boolean> => {
    if (SWEEP_ONCE) {
      await courier.drainForExit();
      return false;
    }
    await new Promise((r) => setTimeout(r, POLL_MS));
    return true;
  };
  let idleExit = false;
  try {
    while (true) {
      // A claim can be stolen or removed after startup (upgrade takeover, reset, racing spawn). An
      // ownerless daemon must not touch sessions or retain its proxy/bridge children — or its LAN
      // socket, which a successor needs to re-bind — for another tick.
      if (!enforceWatchdogOwnership(shutdown)) return;
      const config = await loadConfig(); // reload each cycle: a mid-pairing config may complete under us
      tickConfig = config;
      // The courier's safety-net read, BEFORE the sweep: it repairs any fs.watch miss, retries a held end
      // when the back-off allows, deletes everything when unpaired, and refreshes what the debt nets'
      // courier gate sees. A watcher that died (folder re-made) is re-created first.
      courier.ensureWatching();
      await courier.scan();
      // A real Codex request_user_input response must return on the SAME shared app-server process, so
      // the bridge attaches through `codex app-server proxy` — but ONLY while that control socket exists
      // (re-probed every cycle) and never on the sweep's own await path. Fail-open in both directions: no
      // Codex daemon → no bridge and no spawn at all; a wedged proxy child → the sweep keeps its cadence.
      await bridges.sync(config);
      // Publish the socket observation to this cycle's blob builders. While it is down, every Codex frame
      // this sweep seals carries `cxbridge:down` in its `dbg` tail — the phone's diagnostics toggle is
      // then the difference between "my question just sits there" and a nameable cause. It clears itself
      // the moment a daemon is back.
      setCodexBridgeDown(bridges.daemonDown);
      // Re-key the LAN listener from the CURRENT config (a re-pair rotates e2eKey, and K_lan derives
      // from it). Deliberately NOT awaited-on-IO: sync() only swaps a promise and returns, so the LAN
      // channel can never sit on the sweep path — the design's non-negotiable.
      // A free pairing keys the listener OFF (null config): the phone gets no LAN state feed and no LAN
      // answer path, so nothing local can drive the island either. Sticky — see lanConfigFor.
      lan.sync(lanConfigFor(config));
      // Discovery + reconcile run BEFORE the sweep (only when paired). Backstop-reconcile first (retire
      // any provisional whose real session already reported), then discover new TUIs — so a just-
      // surfaced provisional is counted in `remaining` this same cycle, keeping the daemon alive
      // naturally while a discovered TUI lives.
      if (config) {
        await reconcileProvisionalsSweep(config);
        await discoverLiveSessions(config);
      }
      const sweepGateDone = await courierGate("sweep"); // NOMO_TEST_COURIER_GATES: a test seam
      const result = await sweep(config, {
        threadWaitState: (threadId) => bridges.threadWaitState(threadId),
      });
      sweepGateDone();
      // Commands the worker piggybacked on THIS cycle's POST responses (discovery/reconcile/sweep).
      // Drained once per tick, off the POST path, so a slow osascript can never delay a status event.
      // Best-effort by construction — drainCommands swallows everything and returns a count.
      if (config) await enqueueDrainCommands(config);
      // A /cc/event POST or a presence ping came back gone (404/410) this sweep → one strike against the
      // shared streak; teardown only at the limit (see settleGoneStrikes). The sweep posted with `config`.
      const goneFor = result.revoked && config ? config.pairingId : presenceGoneFor;
      const strikes = await settleGoneStrikes(goneFor, !result.revoked && result.delivered);
      presenceGoneFor = null;
      if (strikes === "teardown" && goneFor !== null && await removeRevokedConfig(goneFor)) {
        // Confirmed gone: tear the stale config down so /status stops claiming "paired", then quit —
        // the next hook (if any) starts a fresh, unpaired-inert cycle. Frames sealed for the gone
        // pairing can never be delivered, so the outbox goes with it. removeRevokedConfig declines when
        // the config on disk is no longer the gone pairing (a re-pair landed in between): keep running.
        await courier.dropAll();
        return;
      }
      if (strikes !== "ok" || result.revoked) { // (a revoked sweep is always a strike; this narrows its type)
        // First strike (or a teardown a re-pair overtook) → retry next cycle against the current config.
        if (!(await pauseOrStop())) return;
        continue;
      }
      const remaining = result.remaining;
      if (!config) {
        // Unpaired OR mid-pairing. Opportunistically complete a pending pairing (self-heal), then keep
        // looping through the pairing window so a claim that arrives after `wait` died still lands.
        const pending = await loadPendingConfig();
        if (!pending) {
          // Unpaired with NOTHING pending: there is no key to send with and nothing to self-heal, so
          // exit NOW instead of idling. Lingering here is how a pre-rotation daemon kept beating after
          // an unpair/re-pair race (config gone, sends continuing off stale state); the next paired
          // hook re-spawns a fresh watchdog that reads the fresh config.
          return;
        }
        // Past the QR's TTL a still-pending config can never complete → clean it up and stop, so an
        // unreachable worker never leaves this detached poller spinning until reboot.
        if (pendingPairingExpired(pending, Date.now(), fallbackDeadline)) {
          await removePendingConfig();
          return;
        }
        const verdict = await selfHealPairing(pending);
        if (verdict === "stop") return;
        if (verdict === "cleanup") {
          await removePendingConfig();
          return;
        }
        if (!(await pauseOrStop())) return;
        continue;
      }
      const nowMs = Date.now();
      // A live session resets the idle-grace clock — and so do frames the courier still has to deliver:
      // the daemon must never take the idle exit with work left in the outbox.
      const outboxPending = courier.pending();
      if (remaining > 0 || outboxPending > 0) lastActiveMs = nowMs;
      if (remaining === 0 && outboxPending === 0) {
        // No sessions this sweep. Unpaired (or mid-pairing with no pending) → nothing to discover, so
        // retire immediately as before; the hook re-spawns us. Paired → linger through the idle grace so
        // discovery can surface the next freshly-opened Codex TUI, then retire once truly idle.
        if (!config) return;
        if (nowMs - lastActiveMs >= IDLE_GRACE_MS) {
          // Hand the pidfile back FIRST, then read the outbox one last time. A hook that confirmed us
          // checks the pidfile again only after writing its frame (outbox.ts ensureDrainerAfterWrite), so
          // every frame is either on disk before this read or written by a hook that finds the pidfile
          // gone and spawns a successor, which drains at start-up. A successor running alongside this
          // drain is safe: couriers take a per-session lock (session-lock.ts).
          releaseSingleInstance();
          await courier.drainForExit();
          idleExit = true;
          return;
        }
      }
      if (!(await pauseOrStop())) return;
    }
  } finally {
    clearInterval(settleTimer);
    stopActivity();
    // Only an idle exit clears presence, and not when a successor a hook spawned meanwhile already holds
    // the pidfile: it owns presence now (startPresenceLoop asks this right before the POST).
    const presenceStopped = stopPresence(() => idleExit && !successorHoldsPidfile());
    shutdown(); // bridge child AND the LAN socket — a retired daemon must leave no listener behind
    const courierStopped = shutdownCourier(courier);
    activeBridgeShutdown = undefined;
    activeCodexInterrupt = undefined;
    activeLanShutdown = undefined;
    activeLanListener = undefined;
    activeCourier = undefined;
    releaseSingleInstance(); // auto-quit on empty: drop our pidfile so the next hook re-spawns
    // Retiring idle: one last presence clears a server copy that still says "coding" (only if it does).
    // After the pidfile release so a successor is never blocked on it; bounded by its 5 s timeout.
    await Promise.all([presenceStopped, courierStopped]);
  }
}

if (import.meta.main) {
  // BELT-AND-BRACES for the detached bridge work (and anything else that escapes a net's own catch): a
  // stray rejection must never take the daemon down. Node's default is to CRASH on an unhandled
  // rejection — which would kill every self-heal net over a transient Codex socket error — so we swallow
  // it and keep sweeping. Silence is the contract, so there is nothing to print.
  process.on("unhandledRejection", () => { /* keep sweeping */ });
  // Graceful stop. ensureWatchdog SIGTERMs a version-mismatched incumbent so the new build can take over,
  // and default SIGTERM handling would skip run()'s `finally` — leaving the pidfile CLAIMED by a dead pid
  // (a stale lock the successor then has to `ps`-disprove). Release it here, kick the bridge's child off
  // the same shutdown path, and give it a beat before exiting — at least 250 ms, and until the courier's
  // last stats line is written (shutdownCourier caps that at COURIER_STOP_CAP_MS).
  const onTerminate = (): void => {
    try { releaseSingleInstance(); } catch { /* nothing to release */ }
    try { activeBridgeShutdown?.(); } catch { /* best-effort */ }
    try { activeLanShutdown?.(); } catch { /* best-effort */ }
    void Promise.all([shutdownCourier(), new Promise((r) => setTimeout(r, 250))]).then(() => process.exit(0));
  };
  process.on("SIGTERM", onTerminate);
  process.on("SIGINT", onTerminate);
  try {
    await run();
  } catch {
    // Silence is the contract — this process must always die quietly.
  }
  process.exit(0);
}
