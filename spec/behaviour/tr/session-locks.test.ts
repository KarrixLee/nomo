// TR: Session locks — one courier per session, across processes (checklist TR-52…TR-59).
//
// Two couriers on one outbox happen for a moment around a helper handover (an upgrade, an idle exit): the
// incumbent only notices it lost the pidfile at the top of its next loop, while its courier keeps draining.
// Here that window is held open: the first helper sweeps once a minute, the case hands its pidfile to a
// dead pid, and a second helper claims it in the SAME state dir, so both drain the same frames. (Not
// links to a shared outbox: since NOM-235 a courier stands down on a linked outbox/ or outbox-locks/.)
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const helperEnv = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "50" };
const lockName = (sessionId: string) => `${createHash("sha1").update(sessionId).digest("hex").slice(0, 24)}.lock`;

let seq = 0;
/** One important (prio-1) frame, written like a hook (temp + rename). ts strictly increases per call. */
async function writeFrame(sb: Sandbox, sessionId: string, label = `${sessionId}${seq}`) {
  const at = Date.now() + seq++;
  const body = { v: 2, sessionId, op: "update", prio: 1, ts: at, blob: await sb.phone.seal({ label }) };
  const name = `${at}-1-${seq}.json`;
  const tmp = sb.write(`outbox/${name}.x`, {
    v: 1, sessionId, op: "update", prio: 1, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "Notification", version: PLUGIN_VERSION, writtenAt: at, body,
  });
  renameSync(tmp, sb.path(`outbox/${name}`));
  return label;
}

/** The courier uploads (hook frames carry no x-cc-role), with the label sealed in each. */
async function uploads(sb: Sandbox): Promise<{ sessionId: string; label: string; ts: number; text: string }[]> {
  const posts = sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined && r.json?.blob);
  return Promise.all(posts.map(async (r) => ({ sessionId: r.json.sessionId, label: (await sb.phone.open(r.json.blob)).label, ts: r.json.ts, text: r.text })));
}

/** Start the first helper, hand its pidfile to a dead pid, and start a second one on the same state dir:
 *  two live couriers on one outbox until the first one's next loop (a minute away). */
async function twoHelpers(sb: Sandbox): Promise<number[]> {
  // A dead session for the first sweep to end: once its end is posted, that loop is past its ownership check.
  sb.record("warm", { pid: await sb.deadPid() });
  const first = await sb.helper.start({ env: { ...helperEnv, NOMO_POLL_MS: "60000" } });
  await sb.waitFor(() => sb.relay.events().some((e) => e?.sessionId === "warm") || null, { what: "the first helper's first sweep" });
  sb.write("watchdog.pid", `${await sb.deadPid()} ${PLUGIN_VERSION}`);
  const second = sb.start("cc-watchdog", { env: helperEnv, timeoutMs: 120_000 });
  await sb.waitFor(() => sb.file("watchdog.pid").text.startsWith(`${second.pid} `) || null, { what: "the second helper's pidfile" });
  expect(sb.helperProcesses().map((h) => h.pid).sort()).toEqual([first.pid, second.pid].sort());
  return [first.pid, second.pid];
}

spec("BS-TR-25", "a courier holds `outbox-locks/<sha1 24 hex>.lock` (`<pid> <16 hex>`) while it sends, and two couriers never send one session at once", { entries: ["cc-watchdog"] }, async (sb) => {
  let inFlight = 0, most = 0;
  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  sb.relay.on("POST /v1/cc/event", async (r) => {
    if (r.headers["x-cc-role"] || r.json?.sessionId !== "s") return undefined;
    most = Math.max(most, ++inFlight);
    await gate;
    inFlight--;
    return undefined;
  });
  const pids = await twoHelpers(sb);
  await writeFrame(sb, "s", "first");
  await sb.waitFor(async () => (await uploads(sb)).length === 1, { what: "the first frame on its way" });

  const lock = sb.file(`outbox-locks/${lockName("s")}`);
  expect(lock.mode).toBe("0600");
  expect(sb.file("outbox-locks").mode).toBe("0700");
  const [pid, token] = lock.text.split(" ");
  expect(pids).toContain(Number(pid));
  expect(token).toMatch(/^[0-9a-f]{16}$/);

  // Both couriers see the second frame; neither may send it while the first is on its way.
  await writeFrame(sb, "s", "second");
  await Bun.sleep(600);
  expect((await uploads(sb)).map((u) => u.label)).toEqual(["first"]);
  release();
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "both frames delivered" });
  expect((await uploads(sb)).map((u) => u.label)).toEqual(["first", "second"]);
  expect(most).toBe(1);
  await sb.waitFor(() => sb.ls("outbox-locks").length === 0, { what: "the lock released" });
});

spec("BS-TR-26", "a lock left by a dead courier, or one not refreshed for 30 s, is recovered; old strays in the lock folder are swept", async (sb) => {
  const now = Date.now();
  sb.write(`outbox-locks/${lockName("dead")}`, `${await sb.deadPid()} 0123456789abcdef`);
  sb.write(`outbox-locks/${lockName("wedged")}`, `${sb.livePid()} fedcba9876543210`, { mtimeMs: now - 31_000 });
  // A crashed acquire's temp file (the only stray shape the courier writes, see BS-TR-70): old → swept, young → kept.
  sb.write(`outbox-locks/${lockName("x")}.1.0123456789abcdef.tmp`, "", { mtimeMs: now - 61_000 });
  sb.write(`outbox-locks/${lockName("y")}.2.0123456789abcdef.tmp`, "");
  await writeFrame(sb, "dead");
  await writeFrame(sb, "wedged");
  await sb.helper.sweepOnce({ env: helperEnv });

  expect((await uploads(sb)).map((u) => u.sessionId).sort()).toEqual(["dead", "wedged"]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.ls("outbox-locks")).toEqual([`${lockName("y")}.2.0123456789abcdef.tmp`]);
});

spec("BS-TR-27", "a lock folder of ours that refuses lock files: frames are still sent, and one outbox-lock-unavailable line says why; a file in its place stands the courier down", async (sb) => {
  mkdirSync(sb.path("outbox-locks"), { mode: 0o500 });
  chmodSync(sb.path("outbox-locks"), 0o500);
  await writeFrame(sb, "a");
  await writeFrame(sb, "b");
  await sb.helper.sweepOnce({ env: helperEnv });
  chmodSync(sb.path("outbox-locks"), 0o700);

  expect((await uploads(sb)).map((u) => u.sessionId).sort()).toEqual(["a", "b"]);
  expect(sb.trace("outbox-lock-unavailable")).toEqual([expect.objectContaining({ event: "outbox-lock-unavailable", code: "EACCES" })]);
  expect(sb.ls("outbox-locks")).toEqual([]);

  // A regular file where the folder should be is not a folder of ours (BS-TR-67): nothing is sent.
  rmSync(sb.path("outbox-locks"), { recursive: true });
  sb.write("outbox-locks", "a file, not a folder");
  await writeFrame(sb, "c");
  await sb.helper.sweepOnce({ env: helperEnv });
  expect((await uploads(sb)).map((u) => u.sessionId).sort()).toEqual(["a", "b"]);
  expect(sb.ls("outbox")).toHaveLength(1);
  expect(sb.trace("outbox-untrusted")).toEqual([expect.objectContaining({ event: "outbox-untrusted", problem: "locks:not-dir" })]);
  expect(sb.trace("outbox-lock-unavailable")).toHaveLength(1);
});

spec("BS-TR-28", "two couriers draining one outbox send each of 20 frames exactly once, each session in ts order", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", (r) => (r.headers["x-cc-role"] ? undefined : { delayMs: 20, status: 200, json: { ok: true } }));
  await twoHelpers(sb);
  const written: Record<string, string[]> = { a: [], b: [], c: [] };
  for (let i = 0; i < 20; i++) {
    const sid = "abc"[i % 3]!;
    written[sid]!.push(await writeFrame(sb, sid));
  }
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the outbox drained", timeoutMs: 15_000 });
  await Bun.sleep(300); // a duplicate still on its way would land here

  const sent = await uploads(sb);
  expect(sent).toHaveLength(20);
  expect(new Set(sent.map((u) => u.text)).size).toBe(20);
  for (const sid of ["a", "b", "c"]) expect(sent.filter((u) => u.sessionId === sid).map((u) => u.label)).toEqual(written[sid]);
});

spec("BS-TR-70", "the lock survey deletes only its own old leftovers (acquire temp, broken lock) and never any other name", async (sb) => {
  const now = Date.now();
  const old = { mtimeMs: now - 61_000 };
  const L = lockName("z");
  const swept = [`${L}.123.0123456789abcdef.tmp`, `${L}.123.0123456789abcdef.4.broken`];
  const kept = [
    `${L}.124.0123456789abcdef.tmp`, `${L}.124.0123456789abcdef.5.broken`, // young
    "x.lock.1.0123456789abcdef.tmp", `${L}.1.0123456789abcde.tmp`, `${L}.1.0123456789abcdef.broken`, "notes.txt", `${L}.tmp`, // never ours
  ];
  for (const n of swept) sb.write(`outbox-locks/${n}`, "", old);
  for (const [i, n] of kept.entries()) sb.write(`outbox-locks/${n}`, "", i < 2 ? {} : old);
  sb.write(`outbox-locks/${lockName("dead")}`, `${await sb.deadPid()} 0123456789abcdef`);
  await writeFrame(sb, "dead");
  await sb.helper.sweepOnce({ env: helperEnv });

  expect((await uploads(sb)).map((u) => u.sessionId)).toEqual(["dead"]);
  expect(sb.ls("outbox-locks")).toEqual([...kept].sort());
});

spec("BS-TR-402", "a frame whose lock attempt loses to another courier mid-scan never lets the session's next frame overtake it", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  // NOMO_TEST_COURIER_GATES pauses the courier between listing and planning (`plan`) and before a lock
  // attempt (`lock`), writing `<point>.waiting` meanwhile (removed once the step has run).
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  const gate = (p: string) => `${gates}/${p}`;
  const waiting = (p: string) => sb.file(gate(`${p}.waiting`)).exists;
  sb.record("warm", { pid: await sb.deadPid() });
  await sb.helper.start({ env: { ...helperEnv, NOMO_POLL_MS: "60000", NOMO_TEST_COURIER_GATES: gates } });
  await sb.waitFor(() => sb.relay.events().some((e) => e?.sessionId === "warm") || null, { what: "the helper's first sweep" });

  // Another live courier holds session c's lock.
  const lock = `outbox-locks/${lockName("c")}`;
  sb.write(lock, `${sb.livePid()} 0123456789abcdef`);
  sb.write(gate("plan"), "");
  sb.write(gate("lock"), "");
  const first = await writeFrame(sb, "c");
  await sb.waitFor(() => waiting("plan"), { what: "the scan that lists the first frame" });
  rmSync(gate("plan"));
  await sb.waitFor(() => waiting("lock"), { what: "its lock attempt" });
  // A second frame of c arrives while the first one's lock attempt is pending; its scan lists the folder
  // and pauses before planning (a courier that cannot scan meanwhile simply lists it later).
  sb.write(gate("plan"), "");
  const second = await writeFrame(sb, "c");
  await sb.waitFor(() => waiting("plan"), { what: "the scan that lists the second frame", timeoutMs: 2000 }).catch(() => undefined);
  // The lock attempt loses to the other courier, which then lets go of c.
  rmSync(gate("lock"));
  await sb.waitFor(() => !waiting("lock"), { what: "the first frame's lock attempt to finish" });
  rmSync(sb.path(lock));
  await sb.waitFor(() => waiting("plan"), { what: "a scan paused before planning" });
  rmSync(gate("plan"));
  await writeFrame(sb, "d"); // a fresh look at the folder, whatever the paused scan decided
  await sb.waitFor(() => sb.ls("outbox").length === 0, { what: "the outbox drained", timeoutMs: 15_000 });

  const sent = (await uploads(sb)).filter((u) => u.sessionId === "c").map((u) => u.label);
  expect(sent).toEqual([first, second]);
});

spec("BS-TR-2653", "an entry under a session's lock name that is not a lock file (a folder, a link, a FIFO, an oversized file) is cleared and the session's frame is sent", async (sb) => {
  mkdirSync(sb.path("outbox-locks"), { mode: 0o700 });
  mkdirSync(sb.path(`outbox-locks/${lockName("dir")}`));
  const target = sb.write("elsewhere", `${sb.livePid()} 0123456789abcdef`);
  symlinkSync(target, sb.path(`outbox-locks/${lockName("link")}`));
  expect(spawnSync("/usr/bin/mkfifo", [sb.path(`outbox-locks/${lockName("fifo")}`)]).status).toBe(0);
  sb.write(`outbox-locks/${lockName("big")}`, `${sb.livePid()} 0123456789abcdef`.padEnd(300, " "));
  for (const s of ["dir", "link", "fifo", "big"]) await writeFrame(sb, s);
  await sb.helper.sweepOnce({ env: helperEnv });

  expect((await uploads(sb)).map((u) => u.sessionId).sort()).toEqual(["big", "dir", "fifo", "link"]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.ls("outbox-locks")).toEqual([]);
  expect(sb.file("elsewhere").text).toBe(`${sb.livePid()} 0123456789abcdef`); // a link's target is never touched
});

spec("BS-NEW-2824", "NOM-282: a lock file this user cannot open (a sudo run's root-owned 0600 leftover; here our own file at 0000) is broken like a dead lock and the session's frame is sent", async (sb) => {
  mkdirSync(sb.path("outbox-locks"), { mode: 0o700 });
  chmodSync(sb.write(`outbox-locks/${lockName("locked")}`, `${sb.livePid()} 0123456789abcdef`), 0o000);
  await writeFrame(sb, "locked");
  await sb.helper.sweepOnce({ env: helperEnv });

  expect((await uploads(sb)).map((u) => u.sessionId)).toEqual(["locked"]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.ls("outbox-locks")).toEqual([]);
});

spec("BS-TR-2654", "a live pid's lock dated more than 30 s ahead (the clock stepped back) is taken over; one dated a few seconds ahead is still respected", async (sb) => {
  sb.write(`outbox-locks/${lockName("ahead")}`, `${sb.livePid()} 0123456789abcdef`, { mtimeMs: Date.now() + 3_600_000 });
  sb.write(`outbox-locks/${lockName("near")}`, `${sb.livePid()} 0123456789abcdef`, { mtimeMs: Date.now() + 5_000 });
  await writeFrame(sb, "ahead");
  await writeFrame(sb, "near");
  await sb.helper.sweepOnce({ env: helperEnv });

  expect((await uploads(sb)).map((u) => u.sessionId)).toEqual(["ahead"]);
  expect(sb.ls("outbox")).toHaveLength(1);
  expect(sb.ls("outbox-locks")).toEqual([lockName("near")]);
});
