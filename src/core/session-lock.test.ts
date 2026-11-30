// core/session-lock.ts against a temp lock folder. Two couriers are two createSessionLocks in this one
// process (each has its own token), which is exactly how two processes look to each other on disk.

import { chmod, lutimes, mkdir, mkdtemp, readdir, readFile, rm, symlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { LOCK_STALE_MS, OUTBOX_TMP_MAX_MS } from "./outbox";
import { breakLock, createSessionLocks, sessionLockPath } from "./session-lock";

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

  test("after a takeover the old owner has lost the lock: its refresh says so and never touches the new lock", async () => {
    const r = await rig();
    const a = r.make(), b = r.make();
    expect(await a.acquire("S")).toBe(true);
    await r.age("S", LOCK_STALE_MS + 1000); // a wedged
    expect(await b.acquire("S")).toBe(true); // b takes over
    await r.age("S", 5000);
    expect(await a.acquire("S")).toBe(false); // a's refresh finds b's token: a stands off
    expect(a.heldByOther("S")).toBe(true);
    await a.release("S");
    expect(b.heldByOther("S")).toBe(false);
    expect(await r.make().acquire("S")).toBe(false); // b's lock is still in place, unrefreshed by a
  });

  test("several couriers recovering the same dead lock at once: exactly one wins", async () => {
    const r = await rig();
    await mkdir(r.lockDir, { recursive: true });
    for (let round = 0; round < 40; round++) {
      await writeFile(sessionLockPath(r.lockDir, "S"), "999999 dead-token");
      const couriers = Array.from({ length: 6 }, () => r.make());
      const won = await Promise.all(couriers.map((c) => c.acquire("S")));
      expect(won.filter(Boolean)).toHaveLength(1);
      for (const c of couriers) await c.release("S");
    }
    expect((await readdir(r.lockDir)).filter((n) => !n.endsWith(".lock"))).toEqual([]);
  });

  test("a slow recoverer breaking a lock it judged dead never removes the lock another courier recovered first", async () => {
    const r = await rig();
    await mkdir(r.lockDir, { recursive: true });
    const path = sessionLockPath(r.lockDir, "S");
    await writeFile(path, "999999 dead-token");
    const fast = r.make();
    expect(await fast.acquire("S")).toBe(true); // recovered it
    const fastText = await readFile(path, "utf8");
    await breakLock(path, "999999 dead-token", "slow"); // the slow one acts on its old judgment
    expect(await readFile(path, "utf8")).toBe(fastText);
    expect(await r.make().acquire("S")).toBe(false);
    expect(await readdir(r.lockDir)).toEqual([path.split("/").at(-1)!]);
    await breakLock(path, fastText.replace(/\d+/, "1"), "slow"); // any text but the live one: still put back
    expect(await readFile(path, "utf8")).toBe(fastText);
  });

  test("one courier acquiring a session twice at once holds it both times (a second send while the first is still acquiring)", async () => {
    const r = await rig();
    const a = r.make();
    expect(await Promise.all([a.acquire("S"), a.acquire("S")])).toEqual([true, true]);
    expect(await r.make().acquire("S")).toBe(false);
  });

  test("an acquire right behind a release of the same session holds a real lock", async () => {
    const r = await rig();
    const a = r.make();
    await a.acquire("S");
    const [, got] = await Promise.all([a.release("S"), a.acquire("S")]);
    expect(got).toBe(true);
    expect(await r.make().acquire("S")).toBe(false);
  });

  test("a lock file with our own token is ours (a release that could not delete it, say)", async () => {
    const r = await rig();
    const a = r.make();
    await a.acquire("S");
    const text = await readFile(sessionLockPath(r.lockDir, "S"), "utf8");
    await a.release("S");
    await writeFile(sessionLockPath(r.lockDir, "S"), text);
    expect(await a.acquire("S")).toBe(true);
  });

  test("survey removes what crashed couriers left — dead and wedged locks, old temps — and nothing live", async () => {
    const r = await rig();
    const mine = r.make(), other = r.make();
    await mine.acquire("mine");
    await other.acquire("live");
    await other.acquire("wedged");
    await r.age("wedged", LOCK_STALE_MS + 1000);
    await writeFile(sessionLockPath(r.lockDir, "dead"), "999999 dead-token");
    const oldTemp = `${sessionLockPath(r.lockDir, "x")}.1.${"a".repeat(16)}.tmp`;
    await writeFile(oldTemp, "1 t");
    const then = new Date(Date.now() - OUTBOX_TMP_MAX_MS - 1000);
    await utimes(oldTemp, then, then);
    const youngTemp = `${sessionLockPath(r.lockDir, "y")}.1.${"b".repeat(16)}.tmp`; // a live courier mid-acquire
    await writeFile(youngTemp, "1 t");
    await r.age("mine", LOCK_STALE_MS + 1000); // even a stale lock of OUR own is left to us
    await mine.survey();
    const left = (await readdir(r.lockDir)).sort();
    expect(left).toEqual(["mine", "live"].map((s) => sessionLockPath(r.lockDir, s).split("/").at(-1)!).concat(youngTemp.split("/").at(-1)!).sort());
  });

  test("survey deletes only its own leftovers (old `.tmp` / `.broken`), never another file — however old, link or not", async () => {
    const r = await rig();
    const a = r.make();
    await mkdir(r.lockDir, { recursive: true });
    const lock = sessionLockPath(r.lockDir, "S");
    const ours = [`${lock}.42.${"c".repeat(16)}.tmp`, `${lock}.42.${"c".repeat(16)}.3.broken`];
    const outside = join(r.lockDir, "..", "outside.txt");
    await writeFile(outside, "keep me");
    const base = lock.split("/").at(-1)!;
    const foreign = ["README", "notes.tmp", "x.lock.1.t.tmp", "old.broken", `${base}.42.zz.tmp`, `${base}.bak`];
    for (const name of [...ours, ...foreign.map((n) => join(r.lockDir, n))]) await writeFile(name, "1 t");
    await symlink(outside, join(r.lockDir, `${"d".repeat(24)}.lock.1.${"e".repeat(16)}.tmpx`));
    const then = new Date(Date.now() - OUTBOX_TMP_MAX_MS - 60_000);
    for (const name of await readdir(r.lockDir)) await lutimes(join(r.lockDir, name), then, then);
    await a.survey();
    const left = (await readdir(r.lockDir)).sort();
    expect(left).toEqual([...foreign, `${"d".repeat(24)}.lock.1.${"e".repeat(16)}.tmpx`].sort());
    expect(await readFile(outside, "utf8")).toBe("keep me");
  });

  test("a link or a FIFO under a lock's name is never followed or waited on", async () => {
    const r = await rig();
    const a = r.make();
    await mkdir(r.lockDir, { recursive: true });
    const outside = join(r.lockDir, "..", "secret");
    await writeFile(outside, "999999 dead-token"); // reads like a dead courier's lock
    await symlink(outside, sessionLockPath(r.lockDir, "linked"));
    Bun.spawnSync(["mkfifo", sessionLockPath(r.lockDir, "fifo")]);
    await a.survey(); // returns: neither the link nor the FIFO is opened for real
    expect(await readFile(outside, "utf8")).toBe("999999 dead-token");
    expect((await readdir(r.lockDir)).sort()).toEqual([sessionLockPath(r.lockDir, "fifo"), sessionLockPath(r.lockDir, "linked")].map((p) => p.split("/").at(-1)!).sort());
  });

  test("heldByOther answers from the last survey, without reading the folder per call", async () => {
    const r = await rig();
    const a = r.make(), b = r.make();
    await a.acquire("S");
    expect(b.heldByOther("S")).toBe(false); // not surveyed yet
    await b.survey();
    expect(b.heldByOther("S")).toBe(true);
    await a.release("S");
    expect(b.heldByOther("S")).toBe(true); // still the last survey's answer
    await b.survey();
    expect(b.heldByOther("S")).toBe(false);
  });
});
