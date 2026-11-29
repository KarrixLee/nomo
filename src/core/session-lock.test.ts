// core/session-lock.ts against a temp lock folder. Two couriers are two createSessionLocks in this one
// process (each has its own token), which is exactly how two processes look to each other on disk.

import { chmod, mkdir, mkdtemp, readdir, rm, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createSessionLocks, LOCK_STALE_MS, sessionLockPath } from "./session-lock";

const dirs: string[] = [];
afterEach(async () => {
  for (const d of dirs.splice(0)) {
    await chmod(join(d, "locks"), 0o700).catch(() => {});
    await rm(d, { recursive: true, force: true });
  }
});

async function rig() {
  const dir = await mkdtemp(join(tmpdir(), "nomo-lock-"));
  dirs.push(dir);
  const lockDir = join(dir, "locks");
  const traces: Record<string, unknown>[] = [];
  const make = () => createSessionLocks(lockDir, { trace: (e) => { traces.push(e as Record<string, unknown>); } });
  /** Push a lock's mtime back, as if its owner had not refreshed it for `ms`. */
  const age = async (sessionId: string, ms: number) => {
    const then = new Date(Date.now() - ms);
    await utimes(sessionLockPath(lockDir, sessionId), then, then);
  };
  return { lockDir, traces, make, age };
}

describe("session locks", () => {
  test("one owner at a time; release lets the next courier in", async () => {
    const r = await rig();
    const a = r.make(), b = r.make();
    expect(await a.acquire("S")).toBe(true);
    expect(await b.acquire("S")).toBe(false);
    expect(b.heldByOther("S")).toBe(true);
    expect(a.heldByOther("S")).toBe(false);
    await a.release("S");
    expect(await b.acquire("S")).toBe(true);
  });

  test("a folder the lock cannot be created in: send anyway (a lone courier is the normal case), traced once", async () => {
    const r = await rig();
    await mkdir(r.lockDir, { recursive: true });
    await chmod(r.lockDir, 0o500);
    const a = r.make();
    expect(await a.acquire("S")).toBe(true);
    expect(await a.acquire("T")).toBe(true);
    await a.release("S");
    expect(r.traces.filter((t) => t.event === "outbox-lock-unavailable")).toHaveLength(1);
  });
});
