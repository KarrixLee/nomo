// session-lock — one courier per session, across processes.
//
// An idle-exiting watchdog hands its pidfile back and then drains the outbox; a hook can spawn the
// successor meanwhile, so for a moment two couriers (two processes, each with its own in-flight set)
// read the same folder. A courier sends a frame of a session only while it holds that session's lock,
// `<lockDir>/<hash(sessionId)>.lock`, whose text is the owner's `<pid> <token>`.
//
// PORTABILITY: bun AND node >= 18 — node:fs only.

import { createHash, randomBytes } from "node:crypto";
import { readFileSync, statSync } from "node:fs";
import { link, mkdir, unlink, utimes, writeFile } from "node:fs/promises";
import { pidAlive } from "./shared";

/** A session lock not refreshed for this long belongs to a wedged courier and is taken over. */
export const LOCK_STALE_MS = 30_000;

/** Where the lock for one session lives (a hash: session ids are not all file-name safe). */
export function sessionLockPath(lockDir: string, sessionId: string): string {
  return `${lockDir}/${createHash("sha1").update(sessionId).digest("hex").slice(0, 24)}.lock`;
}

export interface SessionLocks {
  /** Take this session's lock, or refresh it when already held. False while another live courier holds it. */
  acquire(sessionId: string): Promise<boolean>;
  /** Let go of this session's lock — only if it is still ours. */
  release(sessionId: string): Promise<void>;
  /** Does another live courier hold this session's lock? */
  heldByOther(sessionId: string): boolean;
}

export function createSessionLocks(lockDir: string, deps: { trace: (event: object) => void }): SessionLocks {
  /** This courier's identity inside a lock file (pid alone cannot tell two couriers of one process apart). */
  const token = randomBytes(8).toString("hex");
  /** Sessions whose lock this courier holds. */
  const held = new Set<string>();
  let unavailableTraced = false;

  function readLock(sessionId: string): { pid: number; token: string; ageMs: number } | undefined {
    const path = sessionLockPath(lockDir, sessionId);
    try {
      const [pid, owner] = readFileSync(path, "utf8").trim().split(/\s+/);
      return { pid: Number(pid), token: owner ?? "", ageMs: Date.now() - statSync(path).mtimeMs };
    } catch {
      return undefined;
    }
  }
  const lockLive = (l: { pid: number; ageMs: number }): boolean =>
    Number.isFinite(l.pid) && l.pid > 0 && pidAlive(l.pid) && l.ageMs < LOCK_STALE_MS;

  async function acquire(sessionId: string): Promise<boolean> {
    const path = sessionLockPath(lockDir, sessionId);
    if (held.has(sessionId)) {
      const now = new Date();
      await utimes(path, now, now).catch(() => {});
      return true;
    }
    await mkdir(lockDir, { recursive: true, mode: 0o700 }).catch(() => {});
    for (let attempt = 0; attempt < 2; attempt++) {
      // Exclusive AND complete in one step: write a private temp file, then hard-link it into place —
      // link() fails with EEXIST when the lock exists, and a reader never sees a half-written lock (an
      // O_EXCL create is visible EMPTY until its write lands, which reads as "no owner" and lets a
      // second courier take a live lock).
      const tmp = `${path}.${process.pid}.${token}.tmp`;
      try {
        await writeFile(tmp, `${process.pid} ${token}`, { mode: 0o600 });
        await link(tmp, path);
        held.add(sessionId);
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
        const lock = readLock(sessionId);
        if (lock && lockLive(lock)) return false;
        await unlink(path).catch(() => {}); // a dead or wedged owner's lock: take it over
      } finally {
        await unlink(tmp).catch(() => {});
      }
    }
    return false;
  }

  async function release(sessionId: string): Promise<void> {
    if (!held.delete(sessionId)) return;
    if (readLock(sessionId)?.token === token) await unlink(sessionLockPath(lockDir, sessionId)).catch(() => {});
  }

  function heldByOther(sessionId: string): boolean {
    if (held.has(sessionId)) return false;
    const lock = readLock(sessionId);
    return lock !== undefined && lock.token !== token && lockLive(lock);
  }

  return { acquire, release, heldByOther };
}
