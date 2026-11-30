// session-lock — one courier per session, across processes.
//
// An idle-exiting watchdog hands its pidfile back and then drains the outbox; a hook can spawn the
// successor meanwhile, so for a moment two couriers (two processes, each with its own in-flight set)
// read the same folder. A courier sends a frame of a session only while it holds that session's lock:
//   - `<lockDir>/<hash(sessionId)>.lock`, text `<pid> <token>` (the token tells two couriers of one
//     process apart);
//   - created complete in one step: a written temp file hard-linked into place (EEXIST when held);
//   - refreshed at every send start, through the handle its token was read from;
//   - taken over when its owner is dead or it went LOCK_STALE_MS without a refresh (breakLock);
//   - deleted by its owner, or by survey() once a crash has left it behind.
// When no lock can be made at all, the courier sends unlocked: a lone courier is the normal case.
//
// PORTABILITY: bun AND node >= 18 — node:fs only.

import { createHash, randomBytes } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import { link, lstat, mkdir, open, readdir, readFile, rename, unlink, writeFile } from "node:fs/promises";
import type { FileHandle } from "node:fs/promises";
import { LOCK_STALE_MS, OUTBOX_TMP_MAX_MS } from "./outbox";
import { pidAlive } from "./shared";

const LOCK_NAME = /^[0-9a-f]{24}\.lock$/;
/** The only other names this module ever leaves behind: acquire's temp file `<lock>.<pid>.<token>.tmp`
 *  and breakLock's `<lock>.<pid>.<token>.<n>.broken`, when a crash interrupts them. survey() deletes
 *  these (once old) and nothing else: whatever else is in the folder is not ours to remove. */
const LEFTOVER_NAME = /^[0-9a-f]{24}\.lock\.\d+\.[0-9a-f]{16}(?:\.tmp|\.\d+\.broken)$/;
/** Never through a link, and a FIFO under a lock's name cannot hang the read. */
const READ_NO_FOLLOW = fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0) | (fsConstants.O_NONBLOCK ?? 0);

/** Where the lock for one session lives (a hash: session ids are not all file-name safe). */
export function sessionLockPath(lockDir: string, sessionId: string): string {
  return `${lockDir}/${createHash("sha1").update(sessionId).digest("hex").slice(0, 24)}.lock`;
}

export interface SessionLocks {
  /** Take this session's lock, or refresh it when already held. False while another live courier holds it. */
  acquire(sessionId: string): Promise<boolean>;
  /** Let go of this session's lock — only if it is still ours. */
  release(sessionId: string): Promise<void>;
  /** Did another live courier hold this session's lock at the last survey (or the last failed acquire)? */
  heldByOther(sessionId: string): boolean;
  /** Once per courier scan: note which locks other live couriers hold (heldByOther), and remove what
   *  crashed couriers left — locks whose owner is dead or wedged (the takeover rule, so a live owner's
   *  lock is never touched) and this module's own temp/broken files older than OUTBOX_TMP_MAX_MS
   *  (LEFTOVER_NAME) — never any other file. */
  survey(): Promise<void>;
}

/** One look at a lock file, all through one handle, so text and age belong to the same file. */
interface LockFile {
  text: string;
  pid: number;
  token: string;
  ageMs: number;
}

async function readLock(path: string): Promise<LockFile | undefined> {
  let fh: FileHandle | undefined;
  try {
    fh = await open(path, READ_NO_FOLLOW);
    const st = await fh.stat();
    if (!st.isFile() || st.size > 256) return undefined; // `<pid> <token>` is ~30 bytes
    const text = await fh.readFile("utf8");
    const { mtimeMs } = st;
    const [pid, token] = text.trim().split(/\s+/);
    return { text, pid: Number(pid), token: token ?? "", ageMs: Date.now() - mtimeMs };
  } catch {
    return undefined;
  } finally {
    await fh?.close().catch(() => {});
  }
}

/** Remove the lock at `path` only if it is still the one judged dead (`judged` is its text). Two couriers
 *  may judge the same dead lock at once; a plain unlink by the slower one would delete the lock the faster
 *  one has just linked in its place. A rename moves one file atomically, so the slower one moves either
 *  nothing (ENOENT) or the winner's lock — which it sees by the text and links straight back. `breaker`
 *  makes the moved name unique to the caller.
 *  ponytail: a THIRD courier linking in during that put-back leaves the winner lockless; its next refresh
 *  sees a foreign token and it stands off. Two couriers is the real-world maximum (idle exit + successor). */
export async function breakLock(path: string, judged: string, breaker: string): Promise<void> {
  const moved = `${path}.${process.pid}.${breaker}.broken`;
  try { await rename(path, moved); } catch { return; } // already gone: another courier broke it
  if ((await readFile(moved, "utf8").catch(() => judged)) !== judged) await link(moved, path).catch(() => {});
  await unlink(moved).catch(() => {});
}

export function createSessionLocks(lockDir: string, deps: { trace: (event: object) => void }): SessionLocks {
  /** This courier's identity inside a lock file (pid alone cannot tell two couriers of one process apart). */
  const token = randomBytes(8).toString("hex");
  /** Sessions whose lock this courier holds. */
  const held = new Set<string>();
  let unavailableTraced = false;
  /** Lock paths another live courier held at the last survey (or acquire attempt) — what heldByOther
   *  answers from, so the watchdog's per-session gates cost no file read. Replaced whole at the end of a
   *  survey, never emptied mid-way: a gate asked during a survey still gets the last full answer. */
  let foreign = new Set<string>();
  /** Makes every breakLock name unique, so a survey and an acquire breaking one lock never collide. */
  let breaks = 0;
  /** Per session, the tail of its acquire/release queue. Two sends of one session can overlap (rule 4),
   *  and a send can start while the previous one's release is still deleting the file; interleaved, they
   *  shared one temp path and took their own lock for a foreign one — the important frame stood off. */
  const queues = new Map<string, Promise<unknown>>();
  function oneAtATime<T>(sessionId: string, job: () => Promise<T>): Promise<T> {
    const run = (queues.get(sessionId) ?? Promise.resolve()).then(job, job);
    const tail = run.catch(() => {});
    queues.set(sessionId, tail);
    void tail.then(() => { if (queues.get(sessionId) === tail) queues.delete(sessionId); });
    return run;
  }

  const lockLive = (l: LockFile): boolean => Number.isFinite(l.pid) && l.pid > 0 && pidAlive(l.pid) && l.ageMs < LOCK_STALE_MS;

  /** Mark our lock fresh. False when the file is no longer ours (a courier took it over while we were
   *  wedged). The touch goes through the handle the token was read from, so another courier's lock is
   *  never refreshed by mistake. */
  async function refresh(path: string): Promise<boolean> {
    let fh: FileHandle | undefined;
    try {
      fh = await open(path, READ_NO_FOLLOW);
      if ((await fh.readFile("utf8")).trim().split(/\s+/)[1] !== token) return false;
      const now = new Date();
      await fh.utimes(now, now);
      return true;
    } catch {
      return false;
    } finally {
      await fh?.close().catch(() => {});
    }
  }

  async function acquireNow(sessionId: string): Promise<boolean> {
    const path = sessionLockPath(lockDir, sessionId);
    if (held.has(sessionId)) {
      if (await refresh(path)) return true;
      held.delete(sessionId); // lost: try again like any other courier
    }
    await mkdir(lockDir, { recursive: true, mode: 0o700 }).catch(() => {});
    for (let attempt = 0; attempt < 3; attempt++) {
      // Exclusive AND complete in one step: write a private temp file, then hard-link it into place —
      // link() fails with EEXIST when the lock exists, and a reader never sees a half-written lock (an
      // O_EXCL create is visible EMPTY until its write lands, which reads as "no owner" and lets a
      // second courier take a live lock).
      const tmp = `${path}.${process.pid}.${token}.tmp`;
      try {
        await writeFile(tmp, `${process.pid} ${token}`, { mode: 0o600 });
        await link(tmp, path);
        held.add(sessionId);
        foreign.delete(path);
        return true;
      } catch (e) {
        const code = (e as { code?: string } | null)?.code;
        if (code !== "EEXIST") {
          // The lock cannot be made at all (folder unwritable, disk full, no hard links on this
          // filesystem). Standing off would re-plan the frame forever and a needs-you would reach the
          // phone only when it expires; a lone courier is the normal case, so send unlocked.
          if (!unavailableTraced) { unavailableTraced = true; deps.trace({ event: "outbox-lock-unavailable", code }); }
          return true;
        }
        const lock = await readLock(path);
        if (lock?.token === token && await refresh(path)) { held.add(sessionId); return true; } // left by our own release
        if (lock && lockLive(lock)) { foreign.add(path); return false; }
        if (lock) await breakLock(path, lock.text, `${token}.${breaks++}`); // a dead or wedged owner's lock: take it over
      } finally {
        await unlink(tmp).catch(() => {});
      }
    }
    return false;
  }

  async function releaseNow(sessionId: string): Promise<void> {
    if (!held.delete(sessionId)) return;
    const path = sessionLockPath(lockDir, sessionId);
    if ((await readLock(path))?.token === token) await unlink(path).catch(() => {});
  }

  async function survey(): Promise<void> {
    let names: string[];
    try { names = await readdir(lockDir); } catch { foreign = new Set(); return; } // none yet
    const live = new Set<string>();
    for (const name of names) {
      const path = `${lockDir}/${name}`;
      if (LOCK_NAME.test(name)) {
        const lock = await readLock(path);
        if (!lock || lock.token === token) continue;
        if (lockLive(lock)) live.add(path);
        else await breakLock(path, lock.text, `${token}.${breaks++}`);
      } else if (LEFTOVER_NAME.test(name)) {
        const st = await lstat(path).catch(() => undefined);
        if (st && Date.now() - st.mtimeMs > OUTBOX_TMP_MAX_MS) await unlink(path).catch(() => {});
      }
    }
    foreign = live;
  }

  return {
    survey,
    acquire: (sessionId) => oneAtATime(sessionId, () => acquireNow(sessionId)),
    release: (sessionId) => oneAtATime(sessionId, () => releaseNow(sessionId)),
    heldByOther: (sessionId) => !held.has(sessionId) && foreign.has(sessionLockPath(lockDir, sessionId)),
  };
}
