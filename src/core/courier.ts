// courier — the watchdog side of NOM-220: it drains the hook outbox (core/outbox.ts).
//
// The hook writes one file per update into `<CC_DIR>/outbox/` and exits. The courier, living inside the
// long-running watchdog, notices the file (fs.watch on the folder, ~25 ms; the watchdog's 5 s sweep reads
// the folder too, as the safety net), uploads it with deliverHookFrame on a warm connection with a 5 s
// budget, and deletes it. Design: docs/hook-outbox-design.md §2.3–2.6, §2.10, §2.11.
//
// SENDING RULES (per session), all decided by the pure planOutbox below:
//   1. oldest first, by the envelope's `ts` (never by file name: names use the raw clock);
//   2. MERGE — a waiting prio-0 `update` is deleted unsent when a newer frame of the same session is
//      waiting or on its way (each frame carries the whole session state, so the newest says it all);
//   3. one at a time — at most one frame per session on its way;
//   4. the one exception: an IMPORTANT frame (prio 1, start, done, end) does not wait behind a prio-0
//      update already on its way. Safe: it is newer, and the relay drops the older one if it lands late —
//      except after a blob-less end (the relay's hard delete), which therefore always waits;
//   5. nothing ever overtakes an important frame on its way (the relay could drop it as older, and the
//      buzz or the finish would be lost).
//  Across sessions every session has its own line; sessions whose next frame is important start first.
//
// FAILURES go to the EXISTING nets — there is no second retry system. Each file is tried once and deleted:
// a failed start/update has become `updatePending` inside deliverHookFrame (correctPendingUpdate re-sends
// it), a failed done keeps its `donePending` (correctPendingDone). The one exception the owner approved:
// a failed `end` — the only frame with no net, because its session file is already gone — is kept (renamed
// `.held.json`) and retried on the watchdog's shared back-off clock for at most an hour.
//
// The watchdog's correctPendingDone / correctPendingUpdate ask `owns(sessionId)` and stand down while a
// frame of that session is waiting or on its way, so the nets never race the courier.
//
// TWO COURIERS, ONE OUTBOX (NOM-220 follow-up). An idle-exiting watchdog hands its pidfile back and then
// drains; a hook can spawn the successor meanwhile, so for a moment two couriers (two processes, each with
// its own in-flight set) read the same folder. The guarantee is a SESSION LOCK: a courier sends a frame of
// a session only while it holds `<dir>/outbox-locks/<hash(sessionId)>.lock`, created exclusively (a hard link
// of a fully written temp file) and released when its last frame of that session is done. Every frame file is deleted BEFORE the lock
// is released, and a courier that just took the lock re-checks that its file still exists — so no file is
// ever sent twice, and every send of one session comes from the single courier that knows all of that
// session's frames on their way (rules 3–5 hold across processes). A lock whose owner pid is dead, or
// that has not been refreshed for LOCK_STALE_MS (each send start refreshes it; a send takes ≤ 5 s), is
// taken over. owns() also answers true for a session another live courier holds, so this process's nets
// and its reap stand down for it too.
//
// PORTABILITY: bun AND node >= 18 — node:fs only.

import { createHash, randomBytes } from "node:crypto";
import { readFileSync, statSync, watch } from "node:fs";
import type { FSWatcher } from "node:fs";
import { link, mkdir, readdir, readFile, rename, unlink, utimes, writeFile } from "node:fs/promises";
import { Config, parseConfig, pidAlive, traceSession } from "./shared";
import {
  COURIER_POST_TIMEOUT_MS, deliverHookFrame, markUpdatePendingAt, OUTBOX_TMP_NAME, OutboxEnv, OutboxFrame, outboxPaths,
  parseOutboxFrame, parseOutboxName,
} from "./outbox";

/** A plain frame older than this is deleted unsent (and handed to the debt check): a downgrade-then-
 *  upgrade, or a helper that was gone for a long time, must not replay stale state. */
export const OUTBOX_EXPIRE_MS = 10 * 60_000;
/** A held `end` is retried for at most this long after the hook wrote it. */
export const OUTBOX_HELD_END_MAX_MS = 60 * 60_000;
/** A file this build does not understand (another format version, foreign, corrupt) is left alone for
 *  a newer helper — and deleted once it is this old. */
export const OUTBOX_UNKNOWN_MAX_MS = 24 * 60 * 60_000;
/** A temp file left by a hook killed mid-write is deleted once it is this old. */
export const OUTBOX_TMP_MAX_MS = 60_000;
/** One `outbox-stats` trace line per this long, while there was traffic. */
export const OUTBOX_STATS_EVERY_MS = 10 * 60_000;
/** A session lock not refreshed for this long belongs to a wedged courier and is taken over. */
export const LOCK_STALE_MS = 30_000;

/** Where the lock for one session lives (a hash: session ids are not all file-name safe). */
export function sessionLockPath(dir: string, sessionId: string): string {
  return `${dir}/outbox-locks/${createHash("sha1").update(sessionId).digest("hex").slice(0, 24)}.lock`;
}

// ---- the planner (pure) -----------------------------------------------------------------------

/** One file in the outbox. `frame` is null for a file this build does not understand. */
export interface PlanEntry {
  name: string;
  writtenAt: number;
  held: boolean;
  frame: OutboxFrame | null;
}

/** One frame on its way. */
export interface InFlight {
  name: string;
  sessionId: string;
  ts: number;
  writtenAt: number;
  important: boolean;
}

export type DropReason = "unpaired" | "pairing" | "expired" | "merged" | "superseded" | "unknown";

export interface OutboxPlan {
  send: PlanEntry[];
  drop: { entry: PlanEntry; reason: DropReason }[];
  /** Per session: plain (not held) frames still waiting after this plan — the ones it starts are not
   *  counted (they are on their way, which the courier tracks itself). */
  waiting: Map<string, number>;
}

/** prio 1, start, done and end are never skipped and never overtaken. */
export function isImportant(f: { op: string; prio: number }): boolean {
  return f.op !== "update" || f.prio === 1;
}

const tsOf = (e: PlanEntry): number => e.frame!.body.ts as number;

/** Total order of a session's frames: `ts`, then write time, then name. */
function compareKey(a: { ts: number; writtenAt: number; name: string }, b: { ts: number; writtenAt: number; name: string }): number {
  return a.ts - b.ts || a.writtenAt - b.writtenAt || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
}

const keyOf = (e: PlanEntry) => ({ ts: tsOf(e), writtenAt: e.writtenAt, name: e.name });

/** Decide, for one look at the folder, which frames to start and which to delete unsent. Pure: files and
 *  the in-flight set in, "send" and "drop" lists out. `retryAllowed` is the shared back-off clock's
 *  answer for a held `end`. */
export function planOutbox(input: {
  entries: PlanEntry[];
  inFlight: InFlight[];
  pairingId: string | null;
  now: number;
  retryAllowed: boolean;
}): OutboxPlan {
  const { now } = input;
  const drop: OutboxPlan["drop"] = [];
  const bySession = new Map<string, PlanEntry[]>();
  for (const entry of input.entries) {
    const age = now - entry.writtenAt;
    if (!entry.frame) {
      // Unknown format: a newer helper may own it. Only an old one goes.
      if (age > OUTBOX_UNKNOWN_MAX_MS) drop.push({ entry, reason: "unknown" });
      continue;
    }
    if (input.pairingId === null) { drop.push({ entry, reason: "unpaired" }); continue; }
    if (entry.frame.pairingId !== input.pairingId) { drop.push({ entry, reason: "pairing" }); continue; }
    if (age > (entry.held ? OUTBOX_HELD_END_MAX_MS : OUTBOX_EXPIRE_MS)) { drop.push({ entry, reason: "expired" }); continue; }
    const list = bySession.get(entry.frame.sessionId) ?? [];
    list.push(entry);
    bySession.set(entry.frame.sessionId, list);
  }
  const flightBySession = new Map<string, InFlight[]>();
  for (const f of input.inFlight) {
    const list = flightBySession.get(f.sessionId) ?? [];
    list.push(f);
    flightBySession.set(f.sessionId, list);
  }

  const send: PlanEntry[] = [];
  const waiting = new Map<string, number>();
  for (const [sessionId, list] of bySession) {
    list.sort((a, b) => compareKey(keyOf(a), keyOf(b)));
    const flying = flightBySession.get(sessionId) ?? [];
    const keys = [...list.map(keyOf), ...flying];
    const newerExists = (e: PlanEntry): boolean => {
      const k = keyOf(e);
      return keys.some((o) => compareKey(o, k) > 0);
    };
    const kept: PlanEntry[] = [];
    for (const e of list) {
      // A held end whose session has spoken again (a resume reused the id) is moot: the relay would drop
      // it as older anyway, and retrying it must not hold the new frames back.
      if (e.held && newerExists(e)) { drop.push({ entry: e, reason: "superseded" }); continue; }
      // Rule 2: merge a plain "still working" frame into any newer one.
      if (!isImportant(e.frame!) && newerExists(e)) { drop.push({ entry: e, reason: "merged" }); continue; }
      kept.push(e);
    }
    const plain = kept.filter((e) => !e.held).length;
    const next = kept[0];
    // Rule 5: nothing overtakes an important frame on its way. Rule 4: an important frame does not wait
    // behind a plain one on its way — EXCEPT a blob-less end: that is the relay's hard delete, and a plain
    // frame landing after it would find no row, look fresh, and recreate it. A held end waits for the
    // back-off clock.
    const hardEnd = next !== undefined && next.frame!.op === "end" && typeof next.frame!.body.blob !== "string";
    const go = next !== undefined && !(next.held && !input.retryAllowed)
      && !(flying.length > 0 && (hardEnd || flying.some((f) => f.important) || !isImportant(next.frame!)));
    if (go) send.push(next);
    const left = plain - (go && !next.held ? 1 : 0);
    if (left > 0) waiting.set(sessionId, left);
  }
  // Sessions whose next frame is important go first; then oldest first.
  send.sort((a, b) => Number(isImportant(b.frame!)) - Number(isImportant(a.frame!)) || a.writtenAt - b.writtenAt);
  return { send, drop, waiting };
}

// ---- the courier ------------------------------------------------------------------------------

export interface CourierDeps extends OutboxEnv {
  /** The current pairing, read before every batch (a re-pair or unpair takes effect at once). Defaults
   *  to `<dir>/config.json`: a MISSING file is unpaired (every frame is deleted); a file that exists but
   *  does not parse as a completed pairing (half-written, mid-pairing) is UNKNOWN — this scan sends and
   *  deletes nothing, and the next one looks again. A custom loader's null means unpaired. */
  loadConfig?: () => Promise<Config | null | "unknown">;
  /** The watchdog's shared long-timeout back-off clock (resendAllowed / noteResend). A held end is
   *  retried only when it allows; a RETRY's result is fed back, and so is every courier delivery (proof
   *  the network is back). A frame's first failure is not a retry and does not raise the clock. */
  retryAllowed?: (now: number) => boolean;
  noteRetry?: (delivered: boolean, now: number) => void;
  /** Least time between two attempts at the same held end (default HELD_RETRY_GAP_MS), so a failed end
   *  never hot-loops while the shared clock is still open. */
  heldRetryGapMs?: number;
  /** Upload budget; defaults to COURIER_POST_TIMEOUT_MS. */
  timeoutMs?: number;
  /** Watch the folder with fs.watch (default true). Off, only explicit scans read it. */
  watch?: boolean;
  statsEveryMs?: number;
}

export interface Courier {
  /** Create the folder (0700), start watching it, and read it once (files a previous helper left). */
  start(): Promise<void>;
  /** Read the folder now and start whatever the rules allow. Serialized: a call during a scan makes that
   *  scan go round once more. Resolves when this round of planning (not the uploads) is done. */
  scan(): Promise<void>;
  /** Re-create the watcher if it died (the folder was deleted and re-made). Called every sweep. */
  ensureWatching(): void;
  /** Is a frame of this session waiting or on its way? (The watchdog's nets stand down while it is.) */
  owns(sessionId: string): boolean;
  /** Files the courier still has work for — waiting, held or on their way. Keeps the watchdog alive. */
  pending(): number;
  /** Delete every frame file unsent (pairing torn down). */
  dropAll(): Promise<void>;
  /** Test seam: resolves once no scan and no upload is running. */
  idle(): Promise<void>;
  /** Before the watchdog exits: keep watching for `graceMs` (a hook that confirmed this helper just
   *  before the pidfile went may still be writing), then read the folder and finish every upload.
   *  Resolves with how many frame files are still left (a held end, or a frame that just arrived) —
   *  the next helper drains those at start-up. */
  drainForExit(graceMs: number): Promise<number>;
  /** Stop watching and scanning (uploads already on their way finish). Writes a final stats line. */
  stop(): void;
}

/** Default least gap between two attempts at one held end — the watchdog's sweep cadence. */
export const HELD_RETRY_GAP_MS = 5000;

interface Stats {
  seen: number;
  sent: number;
  failed: number;
  merged: number;
  dropped: Partial<Record<DropReason, number>>;
  waits: number[];
  uploads: number[];
}

const SAMPLE_CAP = 2000; // ponytail: keeps the first 2000 samples per stats window; a reservoir if windows ever get busier

function freshStats(): Stats {
  return { seen: 0, sent: 0, failed: 0, merged: 0, dropped: {}, waits: [], uploads: [] };
}

function pct(xs: number[], p: number): number | undefined {
  if (xs.length === 0) return undefined;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(p * (s.length - 1) + 0.5))];
}

export function createCourier(deps: CourierDeps = {}): Courier {
  const paths = outboxPaths(deps);
  const clock = deps.now ?? Date.now;
  const loadConfig = deps.loadConfig ?? (async (): Promise<Config | null | "unknown"> => {
    let raw: string;
    try { raw = await readFile(paths.config, "utf8"); } catch (e) {
      return (e as { code?: string } | null)?.code === "ENOENT" ? null : "unknown";
    }
    return parseConfig(raw) ?? "unknown";
  });
  const heldRetryGapMs = deps.heldRetryGapMs ?? HELD_RETRY_GAP_MS;
  /** When each held end (by its plain name) was last attempted by THIS courier. */
  const heldAttemptAt = new Map<string, number>();
  /** This courier's identity inside a lock file (pid alone cannot tell two couriers of one process apart). */
  const token = randomBytes(8).toString("hex");
  /** Sessions whose lock this courier holds. */
  const locks = new Set<string>();
  const lockDir = `${paths.dir}/outbox-locks`;

  /** Read a lock: its owner's pid + token and its age. Undefined when there is none. */
  function readLock(sessionId: string): { pid: number; token: string; ageMs: number } | undefined {
    const path = sessionLockPath(paths.dir, sessionId);
    try {
      const [pid, owner] = readFileSync(path, "utf8").trim().split(/\s+/);
      return { pid: Number(pid), token: owner ?? "", ageMs: Date.now() - statSync(path).mtimeMs };
    } catch {
      return undefined;
    }
  }
  const lockLive = (l: { pid: number; ageMs: number }): boolean =>
    Number.isFinite(l.pid) && l.pid > 0 && pidAlive(l.pid) && l.ageMs < LOCK_STALE_MS;

  /** Take (or refresh) this session's lock. False while another live courier holds it. */
  async function acquireLock(sessionId: string): Promise<boolean> {
    const path = sessionLockPath(paths.dir, sessionId);
    if (locks.has(sessionId)) {
      const now = new Date();
      await utimes(path, now, now).catch(() => {});
      return true;
    }
    await mkdir(lockDir, { recursive: true, mode: 0o700 }).catch(() => {});
    for (let attempt = 0; attempt < 2; attempt++) {
      // Exclusive AND complete in one step: write a private temp file, then hard-link it into place —
      // link() fails with EEXIST when the lock exists, and a reader never sees a half-written lock (an
      // O_EXCL create is visible EMPTY until its write lands, which read as "no owner" and let a second
      // courier take a live lock: a duplicate send, caught by the two-courier test).
      const tmp = `${path}.${process.pid}.${token}.tmp`;
      try {
        await writeFile(tmp, `${process.pid} ${token}`, { mode: 0o600 });
        await link(tmp, path);
        locks.add(sessionId);
        return true;
      } catch (e) {
        if ((e as { code?: string } | null)?.code !== "EEXIST") return false;
        const held = readLock(sessionId);
        if (held && lockLive(held)) return false;
        await unlink(path).catch(() => {}); // a dead or wedged owner's lock: take it over
      } finally {
        await unlink(tmp).catch(() => {});
      }
    }
    return false;
  }

  /** Let go of this session's lock — only if it is still ours (a wedged courier may have lost it). */
  async function releaseLock(sessionId: string): Promise<void> {
    if (!locks.delete(sessionId)) return;
    const held = readLock(sessionId);
    if (held?.token === token) await unlink(sessionLockPath(paths.dir, sessionId)).catch(() => {});
  }
  const retryAllowed = deps.retryAllowed ?? (() => true);
  const noteRetry = deps.noteRetry ?? (() => {});
  const timeoutMs = deps.timeoutMs ?? COURIER_POST_TIMEOUT_MS;
  const statsEveryMs = deps.statsEveryMs ?? OUTBOX_STATS_EVERY_MS;
  const trace = deps.trace ?? ((event: object) => traceSession(event, paths.trace));

  /** Parsed files by name. Frame files are immutable once renamed in, so a name is read once. */
  const cache = new Map<string, PlanEntry>();
  const inFlight = new Map<string, InFlight>();
  let waiting = new Map<string, number>();
  let heldCount = 0;
  const work = new Set<Promise<unknown>>();
  let scanning: Promise<void> | null = null;
  let rescan = false;
  let scheduled = false;
  let stopped = false;
  let watcher: FSWatcher | null = null;
  let stats = freshStats();
  let statsSince = clock();

  const track = <T>(p: Promise<T>): Promise<T> => {
    work.add(p);
    void p.finally(() => work.delete(p)).catch(() => {});
    return p;
  };

  const schedule = (): void => {
    if (scheduled || stopped) return;
    scheduled = true;
    setImmediate(() => { scheduled = false; void scan(); });
  };

  const ensureWatching = (): void => {
    if (stopped || deps.watch === false || watcher) return;
    try {
      watcher = watch(paths.outboxDir, () => schedule());
      const drop = (): void => { try { watcher?.close(); } catch { /* closed */ } watcher = null; };
      watcher.on("error", drop);
      watcher.on("close", () => { watcher = null; });
    } catch {
      watcher = null; // folder missing → the next sweep re-creates it and tries again
    }
  };

  const unlinkQuiet = (name: string): Promise<void> => unlink(`${paths.outboxDir}/${name}`).catch(() => {});

  async function scanOnce(): Promise<void> {
    let names: string[];
    try {
      names = await readdir(paths.outboxDir);
    } catch {
      // Unreadable or gone: nothing here can be vouched for, so the courier owns nothing it is not
      // actually sending — a stale `waiting` would keep the debt nets standing down forever.
      waiting = new Map();
      heldCount = 0;
      await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 }).catch(() => {});
      ensureWatching();
      return;
    }
    const now = clock();
    const present = new Set(names);
    for (const name of [...cache.keys()]) if (!present.has(name)) cache.delete(name);
    const entries: PlanEntry[] = [];
    for (const name of names) {
      const tmp = OUTBOX_TMP_NAME.exec(name);
      if (tmp) {
        if (now - Number(tmp[1]) > OUTBOX_TMP_MAX_MS) await unlinkQuiet(name);
        continue;
      }
      if (inFlight.has(name)) continue;
      let entry = cache.get(name);
      if (!entry) {
        const parsed = parseOutboxName(name);
        if (!parsed) continue; // not ours — never touched
        let frame: OutboxFrame | null = null;
        try { frame = parseOutboxFrame(await readFile(`${paths.outboxDir}/${name}`, "utf8")); } catch {
          continue; // vanished between the listing and the read (another courier sent it)
        }
        entry = { name, writtenAt: parsed.writtenAt, held: parsed.held, frame };
        // Only a frame this build understands is cached: an unknown file is re-read next time (a foreign
        // writer that is not atomic must not be judged on a half-written first look).
        if (frame) cache.set(name, entry);
        if (frame && !parsed.held) stats.seen++;
      }
      entries.push(entry);
    }
    const loaded = await loadConfig();
    if (loaded === "unknown") return; // not "unpaired": delete nothing, send nothing, look again next scan
    const config = loaded;
    // A held end attempted less than the gap ago sits this round out (it still counts for pending()).
    const plannable = entries.filter((e) => !e.held || now - (heldAttemptAt.get(e.name.replace(/\.held\.json$/, ".json")) ?? -Infinity) >= heldRetryGapMs);
    const plan = planOutbox({
      entries: plannable, inFlight: [...inFlight.values()], pairingId: config?.pairingId ?? null, now, retryAllowed: retryAllowed(now),
    });
    for (const { entry, reason } of plan.drop) {
      await unlinkQuiet(entry.name);
      cache.delete(entry.name);
      if (reason === "merged") stats.merged++;
      else stats.dropped[reason] = (stats.dropped[reason] ?? 0) + 1;
      // A frame deleted unsent may leave the relay behind: hand it to the debt check, which only marks the
      // session when its record still holds THIS frame's blob. Never for a merged (or superseded) frame:
      // a newer frame of the session is on its way by definition, and when parallel hooks wrote the
      // record out of ts order the record can still hold the OLDER blob — marking it would make the debt
      // net re-send an older state as the newest.
      const f = entry.frame;
      if (f && f.op !== "done" && f.op !== "end" && (reason === "expired" || reason === "pairing")) {
        await markUpdatePendingAt(paths.sessionsDir, f.sessionId, typeof f.body.blob === "string" ? f.body.blob : undefined);
      }
    }
    waiting = plan.waiting;
    const dropped = new Set(plan.drop.map((d) => d.entry.name));
    heldCount = entries.filter((e) => e.held && e.frame && !dropped.has(e.name)).length;
    for (const key of [...heldAttemptAt.keys()]) if (!present.has(key.replace(/\.json$/, ".held.json")) && !present.has(key)) heldAttemptAt.delete(key);
    if (config && !stopped) for (const entry of plan.send) startSend(entry, config);
    maybeEmitStats(now);
  }

  function startSend(entry: PlanEntry, config: Config): void {
    const frame = entry.frame!;
    const flight: InFlight = {
      name: entry.name, sessionId: frame.sessionId, ts: frame.body.ts as number, writtenAt: entry.writtenAt,
      important: frame.op !== "update" || frame.prio === 1,
    };
    // Reserved SYNCHRONOUSLY, before any await, so a scan that runs meanwhile never plans it twice.
    inFlight.set(entry.name, flight);
    const sessionDone = async (): Promise<void> => {
      inFlight.delete(entry.name);
      for (const f of inFlight.values()) if (f.sessionId === frame.sessionId) return;
      await releaseLock(frame.sessionId);
    };
    track((async () => {
      // The session lock (see the header): another courier may own this session right now — then it
      // sends; this one stands off and looks again on its next scan.
      if (!(await acquireLock(frame.sessionId))) { inFlight.delete(entry.name); return; }
      try { statSync(`${paths.outboxDir}/${entry.name}`); } catch {
        cache.delete(entry.name);
        await sessionDone(); // already sent (and deleted) by the courier that held the lock before us
        return;
      }
      const startedAt = clock();
      const queuedMs = Math.max(0, startedAt - entry.writtenAt);
      const result = await deliverHookFrame(config, {
        sessionId: frame.sessionId, op: frame.op, body: frame.body, agent: frame.agent, event: frame.event, version: frame.version,
      }, { timeoutMs, by: "courier", queuedMs }, deps);
      const delivered = result.outcome === "delivered" || result.outcome === "free";
      // The shared back-off: a held end's attempt is a real retry (counted either way); any other
      // delivery proves the network is back and clears it, as the debt nets' own deliveries do.
      if (entry.held) noteRetry(delivered, clock());
      else if (result.outcome === "delivered") noteRetry(true, clock());
      if (stats.waits.length < SAMPLE_CAP && !entry.held) stats.waits.push(queuedMs);
      if (stats.uploads.length < SAMPLE_CAP && result.outcome !== "free") stats.uploads.push(result.ms);
      if (delivered) stats.sent++; else stats.failed++;
      if (result.outcome === "teardown") {
        await dropAll();
      } else if (frame.op === "end" && !delivered && result.retryable) {
        // The owner-approved exception: an end has no other net. Keep it (held) and retry on the shared
        // back-off clock, at most once per heldRetryGapMs; planOutbox expires it an hour after the hook
        // wrote it.
        heldAttemptAt.set(entry.name.replace(/\.held\.json$/, ".json"), clock());
        if (!entry.held) {
          const heldName = entry.name.replace(/\.json$/, ".held.json");
          await rename(`${paths.outboxDir}/${entry.name}`, `${paths.outboxDir}/${heldName}`).catch(() => unlinkQuiet(entry.name));
        }
      } else {
        await unlinkQuiet(entry.name);
      }
      cache.delete(entry.name);
      await sessionDone(); // the file is gone (or held) BEFORE the lock goes — the no-duplicate rule
      schedule(); // the next frame of this session may go now
    })().catch(async () => { await sessionDone().catch(() => {}); }));
  }

  async function readFallbacks(): Promise<Record<string, number>> {
    const counts: Record<string, number> = {};
    // Rename first, then read: a hook appending between a read and an unlink would be lost; after the
    // rename it simply starts a fresh file.
    const taken = `${paths.fallbacks}.${process.pid}.reading`;
    let raw = "";
    try { await rename(paths.fallbacks, taken); raw = await readFile(taken, "utf8"); } catch { return counts; } finally { await unlink(taken).catch(() => {}); }
    for (const line of raw.split("\n")) {
      const reason = line.trim();
      if (reason.length > 0) counts[reason] = (counts[reason] ?? 0) + 1;
    }
    return counts;
  }

  function maybeEmitStats(now: number, force = false): void {
    if (!force && now - statsSince < statsEveryMs) return;
    const s = stats;
    const since = statsSince;
    stats = freshStats();
    statsSince = now;
    track((async () => {
      const fallbacks = await readFallbacks();
      const traffic = s.seen + s.sent + s.failed + s.merged + Object.keys(s.dropped).length + Object.keys(fallbacks).length;
      if (traffic === 0) return;
      trace({
        event: "outbox-stats", windowMs: now - since,
        written: s.seen, sent: s.sent, merged: s.merged, failed: s.failed, dropped: s.dropped,
        waitP50: pct(s.waits, 0.5), waitP90: pct(s.waits, 0.9), waitMax: s.waits.length > 0 ? Math.max(...s.waits) : undefined,
        uploadP50: pct(s.uploads, 0.5), uploadP90: pct(s.uploads, 0.9),
        fallbacks,
      });
    })());
  }

  async function scan(): Promise<void> {
    if (stopped) return;
    if (scanning) { rescan = true; return scanning; }
    scanning = track((async () => {
      try {
        do {
          rescan = false;
          await scanOnce().catch(() => {});
        } while (rescan && !stopped);
      } finally {
        scanning = null;
      }
    })());
    return scanning;
  }

  async function dropAll(): Promise<void> {
    let names: string[] = [];
    try { names = await readdir(paths.outboxDir); } catch { return; }
    for (const name of names) {
      if (!parseOutboxName(name)) continue;
      await unlinkQuiet(name);
      cache.delete(name);
    }
    waiting = new Map();
    heldCount = 0;
  }

  return {
    async start() {
      await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 }).catch(() => {});
      ensureWatching();
      await scan();
    },
    scan,
    ensureWatching,
    owns(sessionId) {
      if ((waiting.get(sessionId) ?? 0) > 0) return true;
      for (const f of inFlight.values()) if (f.sessionId === sessionId) return true;
      // Another courier (the idle-exiting predecessor, or a successor) is sending this session right now.
      const held = locks.has(sessionId) ? undefined : readLock(sessionId);
      return held !== undefined && held.token !== token && lockLive(held);
    },
    async drainForExit(graceMs) {
      await new Promise((r) => setTimeout(r, graceMs));
      await scan();
      await this.idle();
      try { return (await readdir(paths.outboxDir)).filter((n) => parseOutboxName(n)).length; } catch { return 0; }
    },
    pending() {
      let n = inFlight.size + heldCount;
      for (const c of waiting.values()) n += c;
      return n;
    },
    dropAll,
    async idle() {
      while (work.size > 0 || scheduled) {
        await Promise.allSettled([...work]);
        if (scheduled) await new Promise((r) => setImmediate(r));
      }
    },
    stop() {
      if (stopped) return;
      maybeEmitStats(clock(), true);
      stopped = true;
      try { watcher?.close(); } catch { /* closed */ }
      watcher = null;
    },
  };
}
