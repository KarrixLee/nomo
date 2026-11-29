// outbox — hooks stop waiting on the network.
//
// A status hook used to upload its envelope while the agent waited, with a 2 s limit. Now it writes the
// envelope to a small local file (the OUTBOX) and exits; the long-running watchdog's courier
// (core/courier.ts) notices the file in ~25 ms and uploads it on a warm connection with a 5 s budget.
// Design: docs/hook-outbox-design.md.
//
// This module holds what BOTH sides share; the hook bundles import it, so no courier logic lives here:
//   - the frame file format and names, written atomically 0600 into `<CC_DIR>/outbox/` (0700);
//   - every outbox clock, in one block, with how they relate;
//   - the route decision (sendHookFrame): outbox, or a direct upload exactly as before;
//   - deliverHookFrame: the ONE copy of the hook's upload bookkeeping, called by the hook's direct path
//     with 2 s and by the courier with 5 s. markDoneDelivered stays the only
//     place a hook `done` is confirmed, and every failure lands in the existing updatePending /
//     donePending nets — there is no second retry system;
//   - nextEnvelopeTs: the backwards-clock fix (lastEnvTs).
//
// THE HEADER RULE. A courier upload is a HOOK event relayed late, never a watchdog one: the worker treats
// `x-cc-role: watchdog` as bookkeeping (keeps the old lastTs, refuses a done over an open approval card,
// hands it the phone's queued commands). So deliverHookFrame sends exactly the hook's headers and never
// goes through cc-watchdog's postEvent. outbox.test.ts fails if that header ever appears.
//
// PORTABILITY: bun AND node >= 18 — node:fs only, no Bun.* APIs.

import { closeSync, constants as fsConstants, fstatSync, openSync, writeSync } from "node:fs";
import { lstat, mkdir, open, readdir, readFile, unlink } from "node:fs/promises";
import {
  AgentKindWire, applyTierFromResponse, atomicWrite, CC_DIR, CCOp, Config, ensureWatchdog, flagExists, GONE_STRIKE_LIMIT, isFreeMode, pidAlive,
  localApprovalsState, PLUGIN_VERSION, readRecord, readWatchdogPidfile, recordGoneStrike, removeRevokedConfig, resetGoneStrikes, SESSIONS_DIR,
  SessionRecord, stateFilePaths, traceSession, versionCore, watchdogHolderIsLive, WatchdogStatus,
} from "./shared";
import { testUid, writeGate } from "./test-seams";

/** NOMO_TEST_WRITE_GATE (test seam, test-seams.ts): unset, no pause before an outbox write. */
const WRITE_GATE = process.env.NOMO_TEST_WRITE_GATE;

// ---- constants --------------------------------------------------------------------------------

/** The frame file format this build writes and understands. A courier leaves any other `v` alone. */
export const OUTBOX_FRAME_VERSION = 1;
/** Hard cap on files in the outbox; at or past it hooks upload directly. */
export const OUTBOX_MAX_FILES = 200;
/** The oldest helper build that drains the outbox. An older helper (or one whose version cannot be
 *  read) would leave frames sitting until the stuck check, so hooks upload directly instead. */
export const OUTBOX_MIN_HELPER_VERSION = "2.5.4";
/** The fallback-reason log stops growing past this (it is drained by the courier's stats line), and the
 *  courier never reads more of it than this. */
export const FALLBACK_LOG_MAX_BYTES = 16 * 1024;

// ---- timing: every clock of the hook and the courier, and how they relate ----------------------
//
//   2 s    HOOK_POST_TIMEOUT_MS     a direct upload; the agent waits on it, so it stays short.
//   5 s    COURIER_POST_TIMEOUT_MS  one courier upload; nobody waits on it. The watchdog's sweep runs
//                                   at the same cadence (POLL_MS) and re-reads the folder each time,
//                                   and a held end is retried at most once per HELD_RETRY_GAP_MS.
//   15 s   OUTBOX_STUCK_MS          one upload's wait behind another (5 s) plus its own (5 s), plus
//                                   slack. A frame older than that means the courier is stuck.
//   30 s   LOCK_STALE_MS            a session lock is refreshed at every send start and a send takes
//                                   ≤ 5 s, so 30 s without a refresh means its courier is wedged.
//   60 s   OUTBOX_TMP_MAX_MS        a temp file lives for milliseconds; one this old is a crash's.
//   10 min OUTBOX_EXPIRE_MS         a plain frame this old is stale state, not news: dropped (and
//                                   handed to the debt check). OUTBOX_STATS_EVERY_MS is one stats line.
//   1 h    OUTBOX_HELD_END_MAX_MS   how long a failed end (it has no other net) keeps being retried.
//   24 h   OUTBOX_UNKNOWN_MAX_MS    a file this build cannot read is left that long for a newer helper.

export const HOOK_POST_TIMEOUT_MS = 2000;
/** Same as the watchdog's PENDING_UPDATE_POST_TIMEOUT_MS: the trace shows 17.7% of real uploads on a
 *  slow network took longer than 2 s, and every one of them made it within 5 s. */
export const COURIER_POST_TIMEOUT_MS = 5000;
export const HELD_RETRY_GAP_MS = 5000;
export const OUTBOX_STUCK_MS = 15_000;
export const LOCK_STALE_MS = 30_000;
export const OUTBOX_TMP_MAX_MS = 60_000;
export const OUTBOX_EXPIRE_MS = 10 * 60_000;
export const OUTBOX_STATS_EVERY_MS = 10 * 60_000;
export const OUTBOX_HELD_END_MAX_MS = 60 * 60_000;
export const OUTBOX_UNKNOWN_MAX_MS = 24 * 60 * 60_000;

/** `<writtenAt, 13 digits>-<pid>-<n>.json`; a failed `end` the courier keeps for retry is renamed to
 *  `….held.json` so the hooks' stuck check (which only counts plain `.json`) never mistakes it for a
 *  stuck courier. */
export const OUTBOX_NAME = /^(\d{13})-(\d+)-(\d+)(\.held)?\.json$/;
/** atomicWrite's temp file (`<final name>.<pid>.<n>.tmp`): never read, deleted by the courier when old. */
export const OUTBOX_TMP_NAME = /^(\d{13})-.*\.tmp$/;

/** Why a hook uploaded directly. The courier counts only these lines of the fallback log. */
export const FALLBACK_REASONS = ["switch", "no-helper", "old-helper", "stuck", "full", "write-failed"] as const;
export type FallbackReason = typeof FALLBACK_REASONS[number];

// ---- paths + environment ----------------------------------------------------------------------

/** Every seam the outbox code touches. Production passes nothing: the defaults are the live
 *  `~/.config/cc-status` (NOMO_CC_DIR) locations. Tests pass a temp `dir` (and, for the producers that
 *  already take one, a `sessionsDir`). */
export interface OutboxEnv {
  /** The state root (CC_DIR). Every path below derives from it. */
  dir?: string;
  /** Defaults to `<dir>/sessions` (SESSIONS_DIR for the live root). */
  sessionsDir?: string;
  fetch?: typeof fetch;
  trace?: (event: object) => void;
  now?: () => number;
  /** The NOMO_OUTBOX switch ("0" off, "force" treat the helper as confirmed). Defaults to the env var. */
  mode?: string;
  /** Makes sure a helper runs (spawns one if none does). Defaults to ensureWatchdog. */
  ensureHelper?: () => void;
  /** The user the state dir must belong to (outboxDirProblem). Defaults to process.getuid(); tests pass
   *  another uid to stand for a state dir someone else owns. */
  uid?: number;
}

/** Every path the outbox code touches, under one state root: shared.ts's state files plus the outbox's own. */
export function outboxPaths(env: OutboxEnv = {}) {
  const dir = env.dir ?? CC_DIR;
  const state = stateFilePaths(dir);
  return {
    ...state,
    dir,
    sessionsDir: env.sessionsDir ?? state.sessionsDir,
    // The kill switch: a zero-byte file, same pattern as `no-hold`. Survives a re-pair (config.json does not).
    killSwitch: `${dir}/no-outbox`,
    fallbacks: `${dir}/outbox-fallbacks`,
    stuckMarker: `${dir}/outbox-stuck`,
  };
}

export type OutboxPaths = ReturnType<typeof outboxPaths>;

function traceFor(env: OutboxEnv, paths: OutboxPaths): (event: object) => void {
  return env.trace ?? ((event) => traceSession(event, paths.trace));
}

// ---- file safety: a state dir that is ours, and no file reached through a link ------------------
//
// The helper can run as a different user from the one who owns the state dir — an agent started with
// `sudo` that keeps HOME. Then everything in that dir belongs to someone else, who could plant a link
// or a FIFO under any name the outbox uses. Two rules:
//   - outboxDirProblem: the state dir, outbox/ and outbox-locks/ must be real folders (not links) owned
//     by this user, or hooks upload directly and the courier stands down (the owner's own helper drains
//     the outbox). Checked by both sides, here only;
//   - every outbox-side read or append opens with O_NOFOLLOW (a link fails instead of being followed)
//     and O_NONBLOCK (a FIFO cannot hang the reader), and reads only a regular file, capped.

/** O_NOFOLLOW | O_NONBLOCK where the platform has them (Windows has neither, nor FIFOs to plant). */
const NO_FOLLOW = (fsConstants.O_NOFOLLOW ?? 0) | (fsConstants.O_NONBLOCK ?? 0);

/** At most `maxBytes` of a regular file, never through a link. Throws when the file is missing, a link,
 *  or not a regular file. */
export async function readFileNoFollow(path: string, maxBytes: number): Promise<string> {
  const fh = await open(path, fsConstants.O_RDONLY | NO_FOLLOW);
  try {
    const st = await fh.stat();
    if (!st.isFile()) throw new Error("not a regular file");
    const buf = Buffer.alloc(Math.min(st.size, maxBytes));
    let n = 0;
    while (n < buf.length) {
      const { bytesRead } = await fh.read(buf, n, buf.length - n, n);
      if (bytesRead === 0) break;
      n += bytesRead;
    }
    return buf.toString("utf8", 0, n);
  } finally {
    await fh.close().catch(() => {});
  }
}

/** Why this state dir must not hold an outbox — e.g. `"state:owner"`, `"outbox:link"` — or undefined
 *  when it may. outbox/ and outbox-locks/ may be absent (whoever needs one creates it 0700). Three lstats
 *  in parallel: cheap enough for every hook. Never throws. */
export async function outboxDirProblem(env: OutboxEnv = {}): Promise<string | undefined> {
  const paths = outboxPaths(env);
  const uid = env.uid ?? testUid() ?? process.getuid?.();
  const check = async (name: string, path: string, mayBeAbsent: boolean): Promise<string | undefined> => {
    try {
      const st = await lstat(path);
      if (st.isSymbolicLink()) return `${name}:link`;
      if (!st.isDirectory()) return `${name}:not-dir`;
      return uid !== undefined && st.uid !== uid ? `${name}:owner` : undefined;
    } catch (e) {
      return mayBeAbsent && (e as { code?: string } | null)?.code === "ENOENT" ? undefined : `${name}:unreadable`;
    }
  };
  const found = await Promise.all([check("state", paths.dir, false), check("outbox", paths.outboxDir, true), check("locks", paths.lockDir, true)]);
  return found.find((p) => p !== undefined);
}

// ---- the frame file ---------------------------------------------------------------------------

/** One outbox file. `body` is the exact envelope the hook would have uploaded; the courier sends it
 *  byte for byte (JSON round-trips these plain values exactly). No secret is stored: the courier reads
 *  pcSecret from config.json when it sends, and `pairingId` (the pairing the blob was sealed under) keeps
 *  a frame from an old pairing from ever going out under a new one. `event` is for the trace only. */
export interface OutboxFrame {
  v: typeof OUTBOX_FRAME_VERSION;
  sessionId: string;
  op: CCOp;
  prio: 0 | 1;
  pairingId: string;
  agent: AgentKindWire;
  event: string;
  version: string;
  writtenAt: number;
  body: Record<string, unknown>;
}

const OPS = new Set<string>(["start", "update", "done", "end"]);
/** A frame file is never bigger than this: the sealed blob is ≤ 3 KB (BLOB_FIT_CHARS) and the rest is a
 *  few short fields. Nothing past it is ever read. */
export const OUTBOX_FRAME_MAX_BYTES = 64 * 1024;
/** Every key a hook envelope can carry (buildEnvelope, and the `/clear` retire's blob-less end). The
 *  courier sends the body as-is, so it must never carry anything else. */
const BODY_KEYS = new Set<string>(["v", "sessionId", "op", "prio", "ts", "blob", "startedAt", "attentionKind"]);
/** x-cc-version is sent from the frame: only a plain version string may get there. */
const VERSION_RE = /^[\w.+-]{1,64}$/;

const finite = (x: unknown): x is number => typeof x === "number" && Number.isFinite(x);
const shortString = (x: unknown): x is string => typeof x === "string" && x.length > 0 && x.length <= 64;

/** Judge a frame file's text:
 *   - the frame, when this build would send it;
 *   - "malformed": it claims this build's format (`v`) but is not a valid frame, or is too big. It is
 *     dropped at once, never sent, never retried;
 *   - null: not JSON, or another format version — a newer helper's, or a writer caught mid-write. Left
 *     alone (deleted after 24 h). */
export function checkOutboxFrame(raw: string): OutboxFrame | "malformed" | null {
  if (Buffer.byteLength(raw) > OUTBOX_FRAME_MAX_BYTES) return "malformed";
  let f: Record<string, unknown>;
  try { f = JSON.parse(raw) as Record<string, unknown>; } catch { return null; }
  if (typeof f !== "object" || f === null || f.v !== OUTBOX_FRAME_VERSION) return null;
  const body = f.body as Record<string, unknown> | null;
  if (typeof f.sessionId !== "string" || f.sessionId.length === 0) return "malformed";
  if (typeof f.op !== "string" || !OPS.has(f.op) || (f.prio !== 0 && f.prio !== 1)) return "malformed";
  if (typeof f.pairingId !== "string" || !finite(f.writtenAt)) return "malformed";
  if (typeof f.version !== "string" || !VERSION_RE.test(f.version) || !shortString(f.agent) || typeof f.event !== "string" || f.event.length > 64) return "malformed";
  if (typeof body !== "object" || body === null || Array.isArray(body) || body.sessionId !== f.sessionId || body.op !== f.op) return "malformed";
  if (Object.keys(body).some((k) => !BODY_KEYS.has(k)) || !finite(body.v) || !finite(body.ts)) return "malformed";
  if ((body.prio !== undefined && body.prio !== 0 && body.prio !== 1) || (body.blob !== undefined && typeof body.blob !== "string")) return "malformed";
  if ((body.startedAt !== undefined && !finite(body.startedAt)) || (body.attentionKind !== undefined && !shortString(body.attentionKind))) return "malformed";
  return f as unknown as OutboxFrame;
}

/** The frame in a frame file's text, or null for anything this build would not send. */
export function parseOutboxFrame(raw: string): OutboxFrame | null {
  const checked = checkOutboxFrame(raw);
  return typeof checked === "object" ? checked : null;
}

/** A frame file's text: never through a link, never more than one byte past OUTBOX_FRAME_MAX_BYTES (so an
 *  oversized file still reads as oversized). Throws when it is gone. */
export const readOutboxFrameText = (path: string): Promise<string> => readFileNoFollow(path, OUTBOX_FRAME_MAX_BYTES + 1);

/** `writtenAt` and the held mark from a frame file's NAME (no stat, no read). Null for any other name. */
export function parseOutboxName(name: string): { writtenAt: number; held: boolean } | null {
  const m = OUTBOX_NAME.exec(name);
  return m ? { writtenAt: Number(m[1]), held: m[4] !== undefined } : null;
}

/** A frame file's name once the courier holds it for retry (`….held.json`), and its plain name back. */
export const heldName = (name: string): string => name.replace(/\.json$/, ".held.json");
export const plainName = (name: string): string => name.replace(/\.held\.json$/, ".json");

/** Counter inside one process, for the rare process that writes two frames (the `/clear` retire plus
 *  the new session's own update) in the same millisecond. */
let frameCounter = 0;

/** Write one frame atomically (temp file + rename, 0600) into the outbox (created 0700). Throws on any
 *  failure — the caller then uploads directly. Returns the file name. */
export async function writeOutboxFrame(frame: OutboxFrame, env: OutboxEnv = {}): Promise<string> {
  const paths = outboxPaths(env);
  await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 });
  const name = `${String(Math.max(0, Math.floor(frame.writtenAt))).padStart(13, "0")}-${process.pid}-${frameCounter++}.json`;
  await atomicWrite(`${paths.outboxDir}/${name}`, JSON.stringify(frame), 0o600);
  return name;
}

// ---- monotonic ts -----------------------------------------------------------------------------

/** The `ts` for a session's next envelope: the wall clock, but never at or below the last one this
 *  session sealed (SessionRecord.lastEnvTs). The relay orders a session's frames by `ts` and drops a
 *  non-final frame whose ts is <= the one it holds, so a clock that jumped backwards used to silence the
 *  session until the clock caught up. Pure. */
export function nextEnvelopeTs(record: Pick<SessionRecord, "lastEnvTs"> | null | undefined, now: number): number {
  const last = record?.lastEnvTs;
  return typeof last === "number" && Number.isFinite(last) ? Math.max(now, Math.floor(last) + 1) : now;
}

// ---- the delivery bookkeeping helpers ----------------------------------------------------------

/** Clear the done-delivery debt trackSession stamped: called ONLY after an op:done POST came back 2xx,
 *  so the watchdog's correctPendingDone net has nothing to re-send — and, given the frame's `blob`, only
 *  when the record still holds THAT done. Read-modify-write rather than a blind rewrite: the POST took up to 2 s (5 s from the courier), and a concurrent sweep may have touched
 *  the record in that window — we must clear only the marker, never resurrect the pre-POST snapshot.
 *  `donePending: undefined` drops the key on stringify (the same idiom the watchdog's doneAttempts
 *  clears use). Best-effort: a failed clear only costs one redundant re-POST that the worker dedupes. */
export async function markDoneDeliveredAt(sessionsDir: string, sessionId: string, blob?: string): Promise<void> {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record || record.donePending !== true) return; // already clear (or the record is gone) → nothing owed
    // Bound to the DELIVERED frame when the caller knows its blob (every hook frame does): the courier's
    // done(N) can land after turn N+1's Stop has already stamped its own debt, and clearing that debt
    // would strand N+1's finish if its upload then failed. Same key as markUpdatePendingAt.
    if (blob !== undefined && record.blob !== blob) return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, donePending: undefined }), 0o600);
  } catch {
    // Bookkeeping is best-effort, exactly like trackSession's own write.
  }
}

export async function markDoneDelivered(sessionId: string): Promise<void> {
  return markDoneDeliveredAt(SESSIONS_DIR, sessionId);
}

/** Record that the relay's copy of this session is behind: called when a non-terminal event's POST
 *  never got a usable answer (timeout / network / 409 / 429 / 5xx), and for a frame the courier deleted
 *  unsent, so the watchdog's correctPendingUpdate re-sends the record's current state with a longer
 *  budget than a hook can afford. Read-modify-write like markDoneDeliveredAt, and keyed on `blob` — the
 *  one this frame carried — so a NEWER hook's record (whose own upload is still deciding) is never stamped
 *  with this frame's failure. A done record is left to `donePending`. Best-effort: a missed stamp costs
 *  what every failed POST cost before this existed. */
export async function markUpdatePendingAt(sessionsDir: string, sessionId: string, blob: string | undefined): Promise<void> {
  try {
    const record = await readRecord(sessionId, sessionsDir);
    if (!record || !blob || record.blob !== blob || record.op === "done" || record.updatePending === true) return;
    await atomicWrite(`${sessionsDir}/${sessionId}.json`, JSON.stringify({ ...record, updatePending: true }), 0o600);
  } catch {
    // Bookkeeping is best-effort, exactly like trackSession's own write.
  }
}

/** Trace a hook frame's /cc/event POST failure — `error` (timeout / network) or `status`, plus `ms`, and
 *  `by` ("hook" or "courier") and the courier's `queuedMs` — ONCE PER FAILURE STREAK, not per
 *  event: hooks fire every few seconds and the trace is a 256 KB file. A streak is "failures since the
 *  last delivered hook frame": it opens when `failPath` is absent or older than `lastSendPath`, which the
 *  success path already writes — so a healthy hook does nothing new. Returns whether it traced. Never
 *  throws. */
export async function traceSendFailure(
  event: object, failPath: string = outboxPaths().sendFail, lastSendPath: string = outboxPaths().lastSend,
  trace: (event: object) => void = traceSession,
): Promise<boolean> {
  try {
    const stamp = async (path: string): Promise<number> => {
      try { return Number.parseInt((await readFile(path, "utf8")).trim(), 10) || 0; } catch { return 0; }
    };
    const streakStart = await stamp(failPath);
    if (streakStart > 0 && streakStart > await stamp(lastSendPath)) return false; // streak already traced
    await atomicWrite(failPath, String(Date.now()));
    trace({ event: "post-failed", ...event });
    return true;
  } catch {
    return false;
  }
}

// ---- delivery ---------------------------------------------------------------------------------

/** The header set for a HOOK /cc/event upload — from the hook itself or relayed by the courier. Pure.
 *  NEVER `x-cc-role` (see the header rule at the top of this file). `version` is the version of the hook
 *  that sealed the frame, which for a courier upload may differ from the helper's own. */
export function hookEventHeaders(config: Config, approvals: "on" | "off", version: string = PLUGIN_VERSION): Record<string, string> {
  return {
    "content-type": "application/json",
    "x-cc-pairing": config.pairingId,
    "x-cc-auth": config.pcSecret,
    "x-cc-version": version,
    // Whether remote approvals are paused ON THIS COMPUTER (`/nomo-cc:approvals off`), so the phone can
    // stop claiming approvals are on while nothing will ever arrive. Plaintext, never in the blob; the
    // worker literal-matches "on"/"off" — see localApprovalsState's contract note.
    "x-cc-approvals": approvals,
  };
}

/** What deliverHookFrame needs to know about one frame. */
export interface HookFrame {
  sessionId: string;
  op: CCOp;
  body: Record<string, unknown>;
  agent: AgentKindWire;
  event: string;
  /** The sealing hook's PLUGIN_VERSION (x-cc-version). Defaults to this build's. */
  version?: string;
}

/** - delivered: 2xx.            - free: free pairing, nothing sent (a done is settled).
 *  - failed: no usable answer (thrown, or a non-2xx that is not "gone").
 *  - gone: one 404/410 strike.  - teardown: the second consecutive strike; the local pairing was removed. */
export type DeliverOutcome = "delivered" | "free" | "failed" | "gone" | "teardown";

export interface DeliverResult {
  outcome: DeliverOutcome;
  status?: number;
  error?: "timeout" | "network";
  ms: number;
  /** A failure worth trying again later: thrown (timeout / network), 409 (pairing still pending on one
   *  relay location), 429 or 5xx. Updates and starts become `updatePending` on exactly these; the courier
   *  keeps a failed `end` (which has no other net) for retry on exactly these. */
  retryable: boolean;
}

/** HTTP statuses after which the frame is still owed (see DeliverResult.retryable). */
export function retryableStatus(status: number): boolean {
  return status === 409 || status === 429 || status >= 500;
}

/** Upload one hook frame and do ALL of the hook's post-upload bookkeeping, for both the hook's direct
 *  path (2 s) and the courier (5 s):
 *   - free pairing → no request at all; a done is settled (nothing is owed to a relay that refuses it);
 *   - every answer → applyTierFromResponse (a not-Pro 403 marks free mode, a 2xx clears it);
 *   - 2xx → last-send, reset gone strikes, and for a done markDoneDeliveredAt — still THE ONLY place a
 *     hook done is confirmed;
 *   - 404/410 → one gone strike; GONE_STRIKE_LIMIT in a row tears the local pairing down;
 *   - anything else → reset gone strikes; a retryable failure of a start/update marks updatePending;
 *   - thrown → updatePending for a start/update, and one post-failed line per streak.
 *  Never throws. */
export async function deliverHookFrame(
  config: Config, frame: HookFrame,
  opts: {
    timeoutMs: number; by: "hook" | "courier"; queuedMs?: number;
    /** Print the "pairing gone" line on a teardown. Default: only for the Claude/Codex hook's own upload —
     *  the courier has no terminal, and Cursor/Devin/Antigravity hooks promise silent stdio. */
    stderr?: boolean;
  },
  env: OutboxEnv = {},
): Promise<DeliverResult> {
  const paths = outboxPaths(env);
  const clock = env.now ?? Date.now;
  const trace = traceFor(env, paths);
  const started = clock();
  const owesUpdate = frame.op !== "done" && frame.op !== "end";
  const blob = typeof frame.body.blob === "string" ? frame.body.blob : undefined;
  try {
    // Free pairing (2.5.0): the session stays tracked locally but no event leaves the computer. A frame
    // written just before the flip is treated as delivered, exactly as postEvent does.
    if (await isFreeMode(clock(), paths.freeMode)) {
      if (frame.op === "done") await markDoneDeliveredAt(paths.sessionsDir, frame.sessionId, blob);
      return { outcome: "free", ms: 0, retryable: false };
    }
    const failure = {
      sessionId: frame.sessionId, agent: frame.agent, hook_event_name: frame.event, op: frame.op, by: opts.by,
      ...(typeof opts.queuedMs === "number" ? { queuedMs: opts.queuedMs } : {}),
    };
    let res: Response;
    try {
      res = await (env.fetch ?? fetch)(`${config.url}/v1/cc/event`, {
        method: "POST",
        headers: hookEventHeaders(config, await localApprovalsState(paths.noHold), frame.version ?? PLUGIN_VERSION),
        body: JSON.stringify(frame.body),
        signal: AbortSignal.timeout(opts.timeoutMs),
      });
    } catch (e) {
      // The POST never got an answer (the budget, DNS, offline). A done already carries its own
      // `donePending` debt and an end has no record; anything else would simply be LOST — a running
      // session's relay copy goes stale and the phone shows "Disconnected?" — so leave the debt for the
      // watchdog's correctPendingUpdate.
      const error = (e as { name?: string } | null)?.name === "TimeoutError" ? "timeout" as const : "network" as const;
      const ms = clock() - started;
      if (owesUpdate) await markUpdatePendingAt(paths.sessionsDir, frame.sessionId, blob);
      await traceSendFailure({ ...failure, ms, error }, paths.sendFail, paths.lastSend, trace);
      return { outcome: "failed", error, ms, retryable: true };
    }
    const ms = clock() - started;
    if (!res.ok) await traceSendFailure({ ...failure, status: res.status, ms }, paths.sendFail, paths.lastSend, trace);
    await applyTierFromResponse(res, paths.freeMode);
    // Drain the (tiny) body so the connection goes back to the pool — the courier's whole point is a
    // warm connection. A 403 body was already read by applyTierFromResponse; that read throws here.
    await res.arrayBuffer().catch(() => undefined);
    if (res.ok) {
      // Success marker for the `status` command: the epoch-ms of the last delivered event. A delivered
      // event also breaks any gone streak (the pairing is plainly alive again).
      await atomicWrite(paths.lastSend, String(Date.now())).catch(() => {});
      await resetGoneStrikes(paths.goneStrikes);
      // The ONLY place a done's delivery is confirmed. Every other exit leaves trackSession's pessimistic
      // `donePending` standing, which is precisely the debt the watchdog then settles.
      if (frame.op === "done") await markDoneDeliveredAt(paths.sessionsDir, frame.sessionId, blob);
      return { outcome: "delivered", status: res.status, ms, retryable: false };
    }
    if (res.status === 404 || res.status === 410) {
      // The pairing is GONE server-side (404 = deleted, 410 = dormant-GC'd once). A single gone response
      // can be a transient/racing delete, so require GONE_STRIKE_LIMIT CONSECUTIVE ones before deleting
      // the credential-bearing config; the watchdog counts against the SAME shared streak. The strike
      // is for the pairing this frame was SENT with, so a late answer can never count toward the next one.
      const strikes = await recordGoneStrike(config.pairingId, paths.goneStrikes);
      // The teardown removes only THIS pairing: one re-paired in between survives, and the frame is just gone.
      if (strikes >= GONE_STRIKE_LIMIT && await removeRevokedConfig(config.pairingId, paths.config, paths.lastSend, paths.goneStrikes, paths.freeMode)) {
        if (opts.stderr ?? (opts.by === "hook")) {
          process.stderr.write(`[nomo-cc] pairing gone server-side (HTTP ${res.status}) — removed local pairing; re-pair with \`nomo-cc pair\` to reconnect\n`);
        }
        return { outcome: "teardown", status: res.status, ms, retryable: false };
      }
      return { outcome: "gone", status: res.status, ms, retryable: false };
    }
    // 401/403/409/429/5xx — ambiguous / transient (a not-Pro 403 marked free mode above). Never tear
    // down; just clear any gone streak so a real revoke later still needs its own two gone responses.
    await resetGoneStrikes(paths.goneStrikes);
    // 409 = the pairing is still pending on the server (a colo serving the pre-claim record for ~60 s);
    // 429/5xx = the relay could not take it now. The event is owed: leave the debt for the watchdog.
    const retryable = retryableStatus(res.status);
    if (retryable && owesUpdate) await markUpdatePendingAt(paths.sessionsDir, frame.sessionId, blob);
    return { outcome: "failed", status: res.status, ms, retryable };
  } catch {
    return { outcome: "failed", ms: clock() - started, retryable: false };
  }
}

// ---- the route --------------------------------------------------------------------------------

/** Can a helper stamped `version` drain the outbox? Our own build always can (a dev build reports
 *  0.0.0-dev); otherwise it must be OUTBOX_MIN_HELPER_VERSION or newer. Unknown or unreadable → no. Pure. */
export function helperCanDrain(version: string | undefined, mine: string = PLUGIN_VERSION): boolean {
  if (version === undefined) return false;
  if (version === mine) return true;
  const a = versionCore(version), b = versionCore(OUTBOX_MIN_HELPER_VERSION);
  if (a === undefined || b === undefined) return false;
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? 0, y = b[i] ?? 0;
    if (x !== y) return x > y;
  }
  return true;
}

export type OutboxRoute = { ok: true } | { ok: false; reason: FallbackReason };

/** May this hook leave its frame in the outbox? ALL of these must hold, else it uploads directly:
 *   1. the kill switch is off (NOMO_OUTBOX=0 or the `no-outbox` file → "switch");
 *   2. ensureWatchdog CONFIRMED a live helper — one it just spawned does not count ("no-helper") —
 *      unless NOMO_OUTBOX=force;
 *   3. that helper is new enough to drain the outbox ("old-helper"), unless NOMO_OUTBOX=force;
 *   4. fewer than OUTBOX_MAX_FILES files wait ("full");
 *   5. no plain frame file is older than OUTBOX_STUCK_MS ("stuck"). The age comes from the NAME; a name
 *      "from the future" (the clock went backwards) never counts, a held `end` is not counted, and nor
 *      is a file the courier would not send (unknown format).
 *  The first stuck detection of an episode writes ONE `outbox-stuck` trace line. Never throws. */
export async function outboxRoute(helper: WatchdogStatus | undefined, env: OutboxEnv = {}): Promise<OutboxRoute> {
  const paths = outboxPaths(env);
  const mode = env.mode ?? process.env.NOMO_OUTBOX ?? "";
  if (mode === "0") return { ok: false, reason: "switch" };
  if (await flagExists(paths.killSwitch)) return { ok: false, reason: "switch" };
  if (mode !== "force") {
    if (!helper?.confirmed) return { ok: false, reason: "no-helper" };
    if (!helperCanDrain(helper.version)) return { ok: false, reason: "old-helper" };
  }
  let names: string[];
  try { names = await readdir(paths.outboxDir); } catch { names = []; }
  const now = (env.now ?? Date.now)();
  let files = 0;
  let oldestStuck: number | undefined;
  let stuckCount = 0;
  for (const name of names) {
    const parsed = parseOutboxName(name);
    if (!parsed) continue;
    files++;
    if (!parsed.held && now - parsed.writtenAt > OUTBOX_STUCK_MS) {
      // Only a frame the courier WOULD send counts: it deliberately leaves a file it cannot read (a newer
      // format, a foreign writer) for up to 24 h, and that must not force every hook direct for a day.
      // Read only for files already past the stuck age, which a healthy outbox never has.
      if (!parseOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`).catch(() => ""))) continue;
      stuckCount++;
      if (oldestStuck === undefined || parsed.writtenAt < oldestStuck) oldestStuck = parsed.writtenAt;
    }
  }
  if (files >= OUTBOX_MAX_FILES) return { ok: false, reason: "full" };
  if (oldestStuck !== undefined) {
    await traceStuckOnce(oldestStuck, stuckCount, files, now, paths, traceFor(env, paths));
    return { ok: false, reason: "stuck" };
  }
  return { ok: true };
}

/** One `outbox-stuck` line per stuck EPISODE, across hook processes: the marker holds the writtenAt of
 *  the oldest stuck file already reported, so the same stuck file never re-traces, and a later episode
 *  (whose oldest file is newer) does. Best-effort. */
async function traceStuckOnce(
  oldest: number, stuck: number, files: number, now: number, paths: OutboxPaths, trace: (event: object) => void,
): Promise<void> {
  try {
    const marked = Number.parseInt((await readFile(paths.stuckMarker, "utf8").catch(() => "")).trim(), 10);
    if (Number.isFinite(marked) && marked >= oldest) return;
    await atomicWrite(paths.stuckMarker, String(oldest), 0o600);
    trace({ event: "outbox-stuck", stuck, files, oldestMs: now - oldest });
  } catch { /* tracing must never surface into an agent session */ }
}

/** Count one direct-upload fallback for the courier's `outbox-stats` line (one short line appended,
 *  0600; capped). Best-effort, and only ever on a path that is about to make a network call anyway. */
export function noteFallback(reason: FallbackReason, env: OutboxEnv = {}): void {
  const paths = outboxPaths(env);
  let fd: number | undefined;
  try {
    // Never through a link, never into anything but a regular file (see "file safety" above).
    fd = openSync(paths.fallbacks, fsConstants.O_WRONLY | fsConstants.O_APPEND | fsConstants.O_CREAT | NO_FOLLOW, 0o600);
    const st = fstatSync(fd);
    if (st.isFile() && st.size < FALLBACK_LOG_MAX_BYTES) writeSync(fd, `${reason}\n`);
  } catch { /* best-effort */ } finally {
    if (fd !== undefined) try { closeSync(fd); } catch { /* closed */ }
  }
}

// ---- per-session queue helpers: a hard end must never overtake its session's queued frames -------

/** The outbox frame files (plain and held) that belong to `sessionId`. Reads only the frame files;
 *  never throws. */
export async function sessionFrameFiles(sessionId: string, env: OutboxEnv = {}): Promise<string[]> {
  const paths = outboxPaths(env);
  let names: string[];
  try { names = await readdir(paths.outboxDir); } catch { return []; }
  const mine: string[] = [];
  for (const name of names) {
    if (!parseOutboxName(name)) continue;
    const frame = parseOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`).catch(() => ""));
    if (frame?.sessionId === sessionId) mine.push(name);
  }
  return mine;
}

/** Delete every queued frame (and held end) of `sessionId` — for a caller about to HARD-END that
 *  session (reset): a frame sent after a blob-less end would recreate the row. Never throws. */
export async function dropSessionFrames(sessionId: string, env: OutboxEnv = {}): Promise<number> {
  const paths = outboxPaths(env);
  const names = await sessionFrameFiles(sessionId, env);
  for (const name of names) await unlink(`${paths.outboxDir}/${name}`).catch(() => {});
  return names.length;
}

// ---- the one entry point for every producer ----------------------------------------------------

export interface SendHookFrameMeta {
  agent: AgentKindWire;
  /** The hook event name, for the trace. */
  event: string;
  /** What ensureWatchdogStatus said THIS hook run. */
  helper?: WatchdogStatus;
  /** Runs only when the frame is uploaded directly, just before the upload (the Codex hook's
   *  provisional-row reconcile, which the watchdog's own sweep covers on the outbox path). */
  beforeDirect?: () => Promise<void>;
  /** A frame that must never overtake this session's earlier frames (the `/clear` retire's blob-less
   *  end — the relay's hard delete): when the outbox still holds a frame of the session, this one is
   *  queued behind it even on a route that would otherwise upload directly (the courier keeps draining
   *  with the kill switch on, and a spawned helper drains at start-up). */
  queueBehindSession?: boolean;
}

/** "queued": the frame is in the outbox and the courier owns it. Otherwise the direct upload's outcome. */
export type SendResult = "queued" | DeliverOutcome;

/** Hand one sealed frame over. In order:
 *   1. A free pairing: no file — nothing would ever leave the computer. Step 4's deliverHookFrame sends
 *      nothing either and settles a done on the spot. Nor a state dir this user does not own
 *      (outboxDirProblem): no file, no fallback line, a direct upload.
 *   2. The route: outboxRoute's verdict. A frame that must never overtake its session's earlier frames
 *      (queueBehindSession) goes into the outbox whenever one of those is still there, whatever the verdict.
 *   3. Outbox: write the frame file, make sure a helper will drain it (ensureDrainerAfterWrite) → "queued".
 *   4. Otherwise (refused, or the write failed): count the reason for outbox-stats, run beforeDirect,
 *      and upload directly, exactly as the hook always did — 2 s, deliverHookFrame's bookkeeping.
 *  Never throws. */
export async function sendHookFrame(
  config: Config, envelope: Record<string, unknown>, meta: SendHookFrameMeta, env: OutboxEnv = {},
): Promise<SendResult> {
  try {
    const paths = outboxPaths(env);
    const clock = env.now ?? Date.now;
    const frame: OutboxFrame = {
      v: OUTBOX_FRAME_VERSION, sessionId: envelope.sessionId as string, op: envelope.op as CCOp, prio: envelope.prio === 1 ? 1 : 0,
      pairingId: config.pairingId, agent: meta.agent, event: meta.event, version: PLUGIN_VERSION, writtenAt: clock(), body: envelope,
    };
    // A state dir this user does not own (or reached through a link) gets no outbox file and no fallback
    // line: the upload goes direct, exactly as before the outbox existed (see "file safety").
    if (!(await isFreeMode(clock(), paths.freeMode)) && (await outboxDirProblem(env)) === undefined) {
      let route = await outboxRoute(meta.helper, env);
      if (!route.ok && meta.queueBehindSession && (await sessionFrameFiles(frame.sessionId, env)).length > 0) route = { ok: true };
      if (route.ok) {
        try {
          await writeGate(WRITE_GATE);
          await writeOutboxFrame({ ...frame, writtenAt: clock() }, env);
          ensureDrainerAfterWrite(meta.helper, paths, env);
          return "queued";
        } catch {
          noteFallback("write-failed", env);
        }
      } else {
        noteFallback(route.reason, env);
      }
    }
    if (meta.beforeDirect) await meta.beforeDirect().catch(() => {});
    return (await deliverHookFrame(config, frame, {
      timeoutMs: HOOK_POST_TIMEOUT_MS, by: "hook", stderr: meta.agent === "claude" || meta.agent === "codex",
    }, env)).outcome;
  } catch {
    return "failed";
  }
}

/** After a frame is written: make sure some helper will drain it. An idle-exiting helper hands its
 *  pidfile back FIRST and reads the folder one last time AFTER, while this check runs only after the
 *  write — so one side always sees the other:
 *   - the helper still holds the pidfile → its last read comes later and finds the frame;
 *   - the pidfile is gone, or names a dead pid or one that is not a watchdog → ensureWatchdog spawns a
 *     helper, which reads the folder at start-up. A different live watchdog holding it is that successor.
 *  The pid this hook confirmed was ps-verified by ensureWatchdog moments ago, so for it kill(pid, 0) is
 *  enough: the common case is one small read. Skipped when no helper was confirmed (this run's
 *  ensureWatchdog already spawned one, or NOMO_OUTBOX=force). Never throws. */
function ensureDrainerAfterWrite(helper: WatchdogStatus | undefined, paths: OutboxPaths, env: OutboxEnv): void {
  if (!helper?.confirmed || typeof helper.pid !== "number") return;
  try {
    const holder = readWatchdogPidfile(paths.watchdogPid);
    const live = holder !== null && (holder.pid === helper.pid ? pidAlive(holder.pid) : watchdogHolderIsLive(holder.pid));
    if (!live) (env.ensureHelper ?? (() => { ensureWatchdog(); }))();
  } catch { /* best-effort */ }
}

// ---- status -----------------------------------------------------------------------------------

export interface OutboxStatus {
  /** Off when the kill switch is set; "env" names NOMO_OUTBOX=0. */
  on: boolean;
  off?: "file" | "env";
  waiting: number;
  oldestMs?: number;
}

/** The `/nomo-cc:status` Outbox row's facts. One stat + one readdir. Never throws. */
export async function outboxStatus(env: OutboxEnv = {}): Promise<OutboxStatus> {
  const paths = outboxPaths(env);
  const now = (env.now ?? Date.now)();
  const mode = env.mode ?? process.env.NOMO_OUTBOX ?? "";
  const off = mode === "0" ? "env" as const : (await flagExists(paths.killSwitch)) ? "file" as const : undefined;
  let names: string[] = [];
  try { names = await readdir(paths.outboxDir); } catch { /* none yet */ }
  let waiting = 0;
  let oldest: number | undefined;
  for (const name of names) {
    const parsed = parseOutboxName(name);
    if (!parsed) continue;
    waiting++;
    if (oldest === undefined || parsed.writtenAt < oldest) oldest = parsed.writtenAt;
  }
  return { on: off === undefined, ...(off ? { off } : {}), waiting, ...(oldest !== undefined ? { oldestMs: Math.max(0, now - oldest) } : {}) };
}
