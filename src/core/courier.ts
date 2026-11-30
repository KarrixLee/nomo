// courier — the watchdog side of the hook outbox (core/outbox.ts): it uploads what the hooks leave there.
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
// it), a failed done keeps its `donePending` (correctPendingDone). The one exception: a failed `end` — the
// only frame with no net, because its session file is already gone — is kept (renamed `.held.json`) and
// retried on the watchdog's shared back-off clock for at most an hour.
//
// The watchdog's correctPendingDone / correctPendingUpdate ask `owns(sessionId)` and stand down while a
// frame of that session is waiting or on its way, so the nets never race the courier.
//
// TWO COURIERS, ONE OUTBOX. Around an idle exit two watchdogs can run for a moment, each with its own
// in-flight set (core/session-lock.ts). A courier sends a session's frames only while it holds that
// session's lock, deletes every frame file BEFORE releasing it, and re-checks that its file still exists
// right after taking it — so no file is sent twice, and every send of one session comes from the one
// courier that knows all of that session's frames on their way (rules 3–5 hold across processes). owns()
// also answers true for a session another live courier holds, so this process's nets and reap stand down
// for it too.
//
// PORTABILITY: bun AND node >= 18 — node:fs only.

import { watch } from "node:fs";
import type { FSWatcher } from "node:fs";
import { mkdir, readdir, readFile, rename, stat, unlink } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { Config, parseConfig, pidAlive, traceSession } from "./shared";
import { createSessionLocks } from "./session-lock";
import { courierGate } from "./test-seams";
import {
  COURIER_POST_TIMEOUT_MS, deliverHookFrame, FALLBACK_LOG_MAX_BYTES, FALLBACK_REASONS, HELD_RETRY_GAP_MS, heldName, markUpdatePendingAt,
  OUTBOX_EXPIRE_MS, OUTBOX_HELD_END_MAX_MS, OUTBOX_STATS_EVERY_MS, OUTBOX_TMP_MAX_MS, OUTBOX_TMP_NAME, OUTBOX_UNKNOWN_MAX_MS, outboxDirProblem,
  checkOutboxFrame, OutboxEnv, OutboxFrame, outboxPaths, parseOutboxName, plainName, readFileNoFollow, readOutboxFrameText,
} from "./outbox";

const KNOWN_FALLBACKS = new Set<string>(FALLBACK_REASONS);

// ---- the planner (pure) -----------------------------------------------------------------------

/** One file in the outbox. `frame` is null for a file this build does not send: `malformed` when it
 *  claims this build's format but is not a valid frame (checkOutboxFrame), else an unknown format. */
export interface PlanEntry {
  name: string;
  writtenAt: number;
  held: boolean;
  frame: OutboxFrame | null;
  malformed?: true;
}

/** One frame on its way. */
export interface InFlight {
  name: string;
  sessionId: string;
  ts: number;
  writtenAt: number;
  important: boolean;
}

export type DropReason = "unpaired" | "pairing" | "expired" | "merged" | "superseded" | "unknown" | "malformed";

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

/** May a session's next frame start now, given what of that session is already on its way? */
function mayStart(next: PlanEntry, flying: InFlight[], retryAllowed: boolean): boolean {
  if (next.held && !retryAllowed) return false; // a held end waits for the shared back-off clock
  if (flying.length === 0) return true;
  // Rule 3 says wait; rule 4 lets an important frame past a plain one. Never past an important one
  // (rule 5), and never a blob-less end: that is the relay's hard delete, and a plain frame landing
  // after it would find no row, look fresh, and recreate it.
  const hardEnd = next.frame!.op === "end" && typeof next.frame!.body.blob !== "string";
  return isImportant(next.frame!) && !hardEnd && !flying.some((f) => f.important);
}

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
      // Malformed: ours but wrong — never sent, gone now. Unknown format: a newer helper may own it; only
      // an old one goes.
      if (entry.malformed) drop.push({ entry, reason: "malformed" });
      else if (age > OUTBOX_UNKNOWN_MAX_MS) drop.push({ entry, reason: "unknown" });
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
    const go = next !== undefined && mayStart(next, flying, input.retryAllowed);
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
  /** Is a frame of this session waiting or on its way, here or (at the last scan) in another courier?
   *  The watchdog's nets and its reap stand down while it is. */
  owns(sessionId: string): boolean;
  /** Files the courier still has work for — waiting, held or on their way. Keeps the watchdog alive. */
  pending(): number;
  /** Delete every frame file unsent (pairing torn down). */
  dropAll(): Promise<void>;
  /** Resolves once no scan and no upload is running. */
  idle(): Promise<void>;
  /** Before the watchdog exits, AFTER it has handed its pidfile back: read the folder once more and
   *  finish every upload. A frame that lands later is the next helper's (see ensureDrainerAfterWrite);
   *  so is a held end still waiting for its retry. */
  drainForExit(): Promise<void>;
  /** Stop watching and scanning (uploads already on their way finish). Writes a final stats line; the
   *  promise resolves once it is written and the fallback log it read is deleted (not the uploads).
   *  Idempotent: every call returns the same promise. The watchdog awaits it before it exits. */
  stop(): Promise<void>;
}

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
  /** When each held end (keyed by its plain name, which does not change when it is held) was last
   *  attempted by THIS courier. */
  const heldAttemptAt = new Map<string, number>();
  const retryAllowed = deps.retryAllowed ?? (() => true);
  const noteRetry = deps.noteRetry ?? (() => {});
  const timeoutMs = deps.timeoutMs ?? COURIER_POST_TIMEOUT_MS;
  const statsEveryMs = deps.statsEveryMs ?? OUTBOX_STATS_EVERY_MS;
  const trace = deps.trace ?? ((event: object) => traceSession(event, paths.trace));
  const locks = createSessionLocks(paths.lockDir, { trace });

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
  let stopping: Promise<void> | null = null;
  let fallbackReads = 0;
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

  let untrustedTraced = false;
  let malformedTraced = false;
  /** May this courier touch the outbox at all? Not in a state dir this user does not own, or one reached
   *  through a link (outbox.ts "file safety"): then it reads, sends, deletes and creates nothing there —
   *  the hooks upload directly and the owner's own helper drains what is left. Asked before every scan,
   *  so it follows the folders as they change; traced once per courier. */
  const dirTrusted = async (): Promise<boolean> => {
    const problem = await outboxDirProblem(deps);
    if (problem !== undefined && !untrustedTraced) { untrustedTraced = true; trace({ event: "outbox-untrusted", problem }); }
    return problem === undefined;
  };

  async function scanOnce(): Promise<void> {
    if (!(await dirTrusted())) {
      waiting = new Map(); // owns nothing it is not sending, exactly like an unreadable folder below
      heldCount = 0;
      return;
    }
    await locks.survey();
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
    // THE IN-FLIGHT SNAPSHOT, taken with the listing (2.5.5 line, BS-TR-402). The listing skips frames on
    // their way and the plan must judge the SAME set as on its way: a reservation can be dropped during
    // this scan's awaits (its lock attempt lost to another courier), and planning against the live map
    // then saw neither that frame (skipped above) nor its flight, and started the NEXT frame of the session
    // ahead of it — delivered out of ts order. With the snapshot that session simply waits for the next scan.
    const flying = [...inFlight.values()];
    const flyingNames = new Set(flying.map((f) => f.name));
    for (const name of [...cache.keys()]) if (!present.has(name)) cache.delete(name);
    const entries: PlanEntry[] = [];
    for (const name of names) {
      const tmp = OUTBOX_TMP_NAME.exec(name);
      if (tmp) {
        if (now - Number(tmp[1]) > OUTBOX_TMP_MAX_MS) await unlinkQuiet(name);
        continue;
      }
      if (flyingNames.has(name)) continue;
      let entry = cache.get(name);
      if (!entry) {
        const parsed = parseOutboxName(name);
        if (!parsed) continue; // not ours — never touched
        let checked: OutboxFrame | "malformed" | null;
        try { checked = checkOutboxFrame(await readOutboxFrameText(`${paths.outboxDir}/${name}`)); } catch {
          continue; // vanished between the listing and the read (another courier sent it), or not a file
        }
        const frame = typeof checked === "object" ? checked : null;
        entry = { name, writtenAt: parsed.writtenAt, held: parsed.held, frame, ...(checked === "malformed" ? { malformed: true as const } : {}) };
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
    const plannable = entries.filter((e) => !e.held || now - (heldAttemptAt.get(plainName(e.name)) ?? -Infinity) >= heldRetryGapMs);
    const gateDone = await courierGate("plan");
    const plan = planOutbox({
      entries: plannable, inFlight: flying, pairingId: config?.pairingId ?? null, now, retryAllowed: retryAllowed(now),
    });
    for (const { entry, reason } of plan.drop) {
      await unlinkQuiet(entry.name);
      cache.delete(entry.name);
      if (reason === "merged") stats.merged++;
      else stats.dropped[reason] = (stats.dropped[reason] ?? 0) + 1;
      if (reason === "malformed" && !malformedTraced) { malformedTraced = true; trace({ event: "outbox-malformed", name: entry.name }); }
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
    for (const key of [...heldAttemptAt.keys()]) if (!present.has(key) && !present.has(heldName(key))) heldAttemptAt.delete(key);
    if (config && !stopped) for (const entry of plan.send) startSend(entry, config);
    gateDone();
    maybeEmitStats(now);
  }

  function startSend(entry: PlanEntry, config: Config): void {
    const frame = entry.frame!;
    // Reserved SYNCHRONOUSLY, before any await, so a scan that runs meanwhile never plans it twice.
    inFlight.set(entry.name, {
      name: entry.name, sessionId: frame.sessionId, ts: frame.body.ts as number, writtenAt: entry.writtenAt, important: isImportant(frame),
    });
    const sessionDone = async (): Promise<void> => {
      inFlight.delete(entry.name);
      for (const f of inFlight.values()) if (f.sessionId === frame.sessionId) return;
      await locks.release(frame.sessionId);
    };
    track((async () => {
      // Another courier may own this session right now: then it sends, and this one looks again on its
      // next scan (the other's delete of the file wakes our watcher).
      const lockGateDone = await courierGate("lock");
      const acquired = await locks.acquire(frame.sessionId);
      lockGateDone();
      if (!acquired) { inFlight.delete(entry.name); return; }
      try { await stat(`${paths.outboxDir}/${entry.name}`); } catch {
        cache.delete(entry.name);
        await sessionDone(); // already sent (and deleted) by the courier that held the lock before us
        return;
      }
      const startedAt = clock();
      const queuedMs = Math.max(0, startedAt - entry.writtenAt);
      const result = await deliverHookFrame(config, frame, { timeoutMs, by: "courier", queuedMs }, deps);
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
        // An end has no other net: keep it (held) and retry it on the shared back-off clock, at most once
        // per heldRetryGapMs; planOutbox expires it an hour after the hook wrote it.
        heldAttemptAt.set(plainName(entry.name), clock());
        if (!entry.held) {
          await rename(`${paths.outboxDir}/${entry.name}`, `${paths.outboxDir}/${heldName(entry.name)}`).catch(() => unlinkQuiet(entry.name));
        }
      } else {
        await unlinkQuiet(entry.name);
      }
      cache.delete(entry.name);
      await sessionDone(); // the file is gone (or held) BEFORE the lock goes — the no-duplicate rule
      schedule(); // the next frame of this session may go now
    })().catch(async () => { await sessionDone().catch(() => {}); }));
  }

  /** Count the fallback log's reasons and delete it. Rename first, then read: a hook appending between a
   *  read and an unlink would be lost; after the rename it simply starts a fresh file. A `.reading` file
   *  whose pid is dead is a reader that died mid-read (SIGKILL, power loss): it is claimed (renamed to
   *  ours, so two couriers never count it twice), counted here and deleted. A live pid's is never touched.
   *  Every name this process takes is unique (`<log>.<pid>.reading.<n>`), so two reads in flight at once
   *  (a periodic line racing stop's) never rename onto each other's file. A claimed file is read never
   *  through a link, only if it is a regular file, at most FALLBACK_LOG_MAX_BYTES, and only lines naming a
   *  FallbackReason are counted — nothing else in it ever reaches the trace. */
  async function readFallbacks(): Promise<Record<string, number>> {
    const counts: Record<string, number> = {};
    if (!(await dirTrusted())) return counts;
    const take = (): string => `${paths.fallbacks}.${process.pid}.reading.${fallbackReads++}`;
    const taken: string[] = [];
    const mine = take();
    if (await rename(paths.fallbacks, mine).then(() => true, () => false)) taken.push(mine);
    const dir = dirname(paths.fallbacks);
    const stale = new RegExp(`^${basename(paths.fallbacks)}\\.(\\d+)\\.reading`);
    for (const name of await readdir(dir).catch(() => [] as string[])) {
      const pid = Number(stale.exec(name)?.[1] ?? 0);
      if (pid <= 0 || pid === process.pid || pidAlive(pid)) continue;
      const claimed = take();
      if (await rename(join(dir, name), claimed).then(() => true, () => false)) taken.push(claimed);
    }
    for (const path of taken) {
      const raw = await readFileNoFollow(path, FALLBACK_LOG_MAX_BYTES).catch(() => "");
      await unlink(path).catch(() => {});
      for (const line of raw.split("\n")) {
        const reason = line.trim();
        if (KNOWN_FALLBACKS.has(reason)) counts[reason] = (counts[reason] ?? 0) + 1;
      }
    }
    return counts;
  }

  function maybeEmitStats(now: number, force = false): Promise<void> {
    if (!force && now - statsSince < statsEveryMs) return Promise.resolve();
    const s = stats;
    const since = statsSince;
    stats = freshStats();
    statsSince = now;
    return track((async () => {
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
    if (!(await dirTrusted())) return;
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
      if (await dirTrusted()) await mkdir(paths.outboxDir, { recursive: true, mode: 0o700 }).catch(() => {});
      ensureWatching();
      await scan();
    },
    scan,
    ensureWatching,
    owns(sessionId) {
      if ((waiting.get(sessionId) ?? 0) > 0) return true;
      for (const f of inFlight.values()) if (f.sessionId === sessionId) return true;
      // Another courier (the idle-exiting predecessor, or a successor) was sending this session at the
      // last scan. The watchdog scans right before its sweep asks, so the answer is fresh where it counts.
      return locks.heldByOther(sessionId);
    },
    async drainForExit() {
      await scan();
      await this.idle();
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
      if (stopping) return stopping;
      stopping = maybeEmitStats(clock(), true).catch(() => {});
      stopped = true;
      try { watcher?.close(); } catch { /* closed */ }
      watcher = null;
      return stopping;
    },
  };
}
