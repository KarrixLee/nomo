// TR: Outbox — route decision, hook side (checklist TR-07…TR-17).
//
// Where does a hook's frame go? Into the outbox only when the kill switch is off, a live helper new
// enough to drain it is confirmed, fewer than 200 files wait and none is stuck; otherwise the hook
// uploads it itself and appends the reason to `outbox-fallbacks`.
import { expect } from "bun:test";
import { chmodSync, existsSync, mkdirSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { ENGINE, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const FRAME_NAME = /^\d{13}-\d+-\d+\.json$/;

/** A PostToolUse from Claude Code for session `sid`. */
const toolUse = (sid = "s1") => ({
  session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "",
});

/** A live stand-in helper holding `watchdog.pid` (its `ps` command line names cc-watchdog), so the hook's
 *  ensureWatchdog CONFIRMS it. Hooks only look when NOMO_SKIP_WATCHDOG is unset (see `withHelper`). */
function standInHelper(sb: Sandbox, version: string | null = PLUGIN_VERSION) {
  const p = sb.liveProcess("bun /opt/nomo/dist/cc-watchdog.mjs");
  sb.write("watchdog.pid", version === null ? `${p.pid}` : `${p.pid} ${version}`);
  return p;
}
const withHelper = { NOMO_SKIP_WATCHDOG: undefined };

/** A valid frame file `outbox/<writtenAt>-<pid>-<n>.json` for the test pairing; returns its name. */
async function writeFrame(sb: Sandbox, o: { sessionId?: string; writtenAt: number; held?: boolean; n?: number }) {
  const sessionId = o.sessionId ?? "old";
  const blob = await sb.phone.seal({ status: "working", sid: sessionId });
  const name = `${String(o.writtenAt).padStart(13, "0")}-1-${o.n ?? 0}${o.held ? ".held" : ""}.json`;
  sb.write(`outbox/${name}`, {
    v: 1, sessionId, op: o.held ? "end" : "update", prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt: o.writtenAt, body: { v: 2, sessionId, op: o.held ? "end" : "update", prio: 0, ts: o.writtenAt, blob },
  });
  return name;
}

/** The hook's own frames now in the outbox (anything not written by the case). */
const queued = (sb: Sandbox, before: string[] = []) => sb.ls("outbox").filter((n) => FRAME_NAME.test(n) && !before.includes(n));
const fallbacks = (sb: Sandbox) => sb.file("outbox-fallbacks").text.split("\n").filter(Boolean);
const directPosts = (sb: Sandbox) => sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === "s1");

spec("BS-TR-03", "the kill switch (no-outbox file or NOMO_OUTBOX=0) sends directly, and force never overrides it", async (sb) => {
  const variants: [string, Record<string, string | undefined>, boolean][] = [
    ["no-outbox file", {}, true],
    ["NOMO_OUTBOX=0", { NOMO_OUTBOX: "0" }, false],
    ["NOMO_OUTBOX=force + no-outbox file", { NOMO_OUTBOX: "force" }, true],
  ];
  standInHelper(sb); // a helper that could drain: the switch alone must send the hook direct
  for (const [i, [what, env, file]] of variants.entries()) {
    if (file) sb.write("no-outbox", "");
    else rmSync(sb.path("no-outbox"), { force: true });
    const sid = `s${i}`;
    const r = await sb.run("cc-status", { stdin: toolUse(sid), env: { ...withHelper, ...env } });
    expect(r.exitCode, what).toBe(0);
    expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid), what).toHaveLength(1);
    expect(queued(sb), what).toEqual([]);
    expect(fallbacks(sb), what).toEqual(Array(i + 1).fill("switch"));
  }
});

/** SIGKILL the real helpers a hook spawned in this sandbox, and wait until they are gone. Engine-neutral
 *  (plan 6.3: no `NOMO_RUNTIME` stub): the replacement a hook spawns is a real helper, and on any exit but
 *  SIGKILL a helper drains `outbox-fallbacks` into its last outbox-stats line (NOM-233), which would take
 *  away the line a case is reading. Stopped at once, it has done nothing yet: it never got to its exit. */
async function stopSpawnedHelpers(sb: Sandbox): Promise<void> {
  for (const h of sb.helperProcesses()) try { process.kill(h.pid, "SIGKILL"); } catch { /* gone */ }
  await sb.waitFor(() => sb.helperProcesses().length === 0 || null, { what: "the spawned helpers gone" });
}

spec("BS-TR-04", "no confirmed helper, or one too old to drain, sends directly (no-helper / old-helper)", async (sb) => {
  // The hook's replacement helper is real. It inherits the courier gates seam with its `sweep` point closed,
  // so it waits before its first sweep (no greet, no net can POST) until stopSpawnedHelpers kills it: the
  // only POST a variant can see is the hook's own. Without the gate the helper's first-sweep greet raced the
  // kill (NOM-246: about 1 run in 4 under rust, on feat itself).
  const gates = sb.path("~/gates");
  mkdirSync(gates);
  sb.write(`${gates}/sweep`, "");
  const env = { ...withHelper, NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_TEST_COURIER_GATES: gates };
  const variants: [string, () => void, string][] = [
    ["no pidfile", () => {}, "no-helper"],
    ["NOMO_SKIP_WATCHDOG=1 (nothing checked)", () => {}, "no-helper"],
    ["a 2.5.3 helper (replaced, so not confirmed)", () => standInHelper(sb, "2.5.3"), "no-helper"],
    ["a pidfile with no version (replaced)", () => standInHelper(sb, null), "no-helper"],
    ["a live helper whose version cannot be read", () => standInHelper(sb, "next"), "old-helper"],
  ];
  for (const [i, [what, arrange, reason]] of variants.entries()) {
    rmSync(sb.path("watchdog.pid"), { force: true });
    arrange();
    const sid = `s${i}`;
    await sb.run("cc-status", { stdin: toolUse(sid), env: i === 1 ? {} : env });
    await stopSpawnedHelpers(sb);
    expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid), what).toHaveLength(1);
    expect(queued(sb), what).toEqual([]);
    expect(fallbacks(sb).at(-1), what).toBe(reason);
  }
});

spec("BS-TR-05", "200 frame files waiting send the hook directly (full)", async (sb) => {
  standInHelper(sb);
  const now = Date.now();
  const mine = [];
  for (let n = 0; n < 200; n++) mine.push(await writeFrame(sb, { writtenAt: now, n }));
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });

  expect(directPosts(sb)).toHaveLength(1);
  expect(queued(sb, mine)).toEqual([]);
  expect(fallbacks(sb)).toEqual(["full"]);
});

spec("BS-TR-06", "a frame older than 15 s sends hooks directly with ONE outbox-stuck line; future, held and unknown files never count", async (sb) => {
  standInHelper(sb);
  const now = Date.now();
  // Never stuck: a name from the future (the clock went back), a held end, a file the courier would not send.
  const ignored = [
    await writeFrame(sb, { writtenAt: now + 60_000 }),
    await writeFrame(sb, { writtenAt: now - 60_000, held: true }),
  ];
  const unknown = `${now - 60_000}-1-9.json`;
  sb.write(`outbox/${unknown}`, { v: 99 });
  ignored.push(unknown);
  await sb.run("cc-status", { stdin: toolUse("q"), env: withHelper });
  const mine = queued(sb, ignored);
  expect(mine).toHaveLength(1); // nothing stuck yet → the frame was queued
  expect(fallbacks(sb)).toEqual([]);

  const stuckAt = now - 20_000;
  ignored.push(...mine, await writeFrame(sb, { writtenAt: stuckAt }));
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });

  expect(directPosts(sb)).toHaveLength(2);
  expect(queued(sb, ignored)).toEqual([]);
  expect(fallbacks(sb)).toEqual(["stuck", "stuck"]);
  const lines = sb.trace("outbox-stuck");
  expect(lines).toEqual([expect.objectContaining({ event: "outbox-stuck", stuck: 1, files: 5, oldestMs: expect.any(Number) })]);
  expect(lines[0]!.oldestMs).toBeGreaterThanOrEqual(20_000);
  const marker = sb.file("outbox-stuck");
  expect(marker.mode).toBe("0600");
  expect(marker.text.trim()).toBe(String(stuckAt));
});

spec("BS-TR-07", "with the kill switch on, a /clear retire's blob-less end still queues behind its session's waiting frame", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  // The predecessor: a Claude row on this TUI (the hook's parent is the test runner) with a frame waiting.
  sb.record("old", { pid: sb.parentPid, ts: Date.now() - 1000 });
  const waiting = await writeFrame(sb, { sessionId: "old", writtenAt: Date.now() - 1000 });
  await sb.run("cc-status", { stdin: { session_id: "new", hook_event_name: "SessionStart", source: "clear", cwd: "/tmp/p", transcript_path: "" } });

  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "old")).toEqual([]);
  const ends = queued(sb, [waiting]).map((n) => sb.file(`outbox/${n}`).json()).filter((f) => f.sessionId === "old");
  expect(ends).toHaveLength(1);
  expect(ends[0]).toMatchObject({ v: 1, sessionId: "old", op: "end", prio: 0, body: { v: 2, sessionId: "old", op: "end", prio: 0 } });
  expect(ends[0].body).not.toHaveProperty("blob");
  expect(sb.file("sessions/old.json").exists).toBe(false);
});

spec("BS-TR-08", "an outbox that cannot be written sends the hook directly (write-failed)", async (sb) => {
  standInHelper(sb);
  // A real folder of ours (so the state-dir guard lets it through, BS-TR-66) that refuses the write. A
  // regular file in its place is no longer a write failure: the guard refuses it before any write.
  mkdirSync(sb.path("outbox"), { mode: 0o500 });
  chmodSync(sb.path("outbox"), 0o500);
  await sb.run("cc-status", { stdin: toolUse(), env: withHelper });
  chmodSync(sb.path("outbox"), 0o700);

  expect(directPosts(sb)).toHaveLength(1);
  expect(sb.ls("outbox")).toEqual([]);
  expect(fallbacks(sb)).toEqual(["write-failed"]);
});

spec("BS-TR-10", "a helper confirmed before the write but gone by then (pidfile removed) gets a replacement spawned after the frame is written", { entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  const gate = join(sb.root, "tmp", "gate");
  // The replacement is a real helper (observed for both engines); its services are off.
  const quietHelper = { ...withHelper, NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
  const standIn = standInHelper(sb);
  const others = () => sb.helperProcesses().map((p) => p.pid).filter((p) => p !== standIn.pid);

  // Control: the helper still holds the pidfile after the write → nothing is spawned.
  await sb.run("cc-status", { stdin: toolUse("s0"), env: quietHelper });
  expect(queued(sb)).toHaveLength(1);
  await Bun.sleep(300);
  expect(others()).toEqual([]);

  // The hook confirmed the helper and is held at the gate (test seam) just before writing; the helper lets go.
  const fallbacksBefore = fallbacks(sb);
  const hook = sb.start("cc-status", { stdin: toolUse(), env: { ...quietHelper, NOMO_TEST_WRITE_GATE: gate } });
  await sb.waitFor(() => existsSync(gate), { what: "the hook at the write gate" });
  expect(others()).toEqual([]);
  rmSync(sb.path("watchdog.pid"));
  rmSync(gate);
  const r = await hook.done;

  expect(r.exitCode).toBe(0);
  // The frame was written, not uploaded: a direct upload always notes its fallback reason first.
  expect(fallbacks(sb)).toEqual(fallbacksBefore);
  // The replacement, spawned after the write: a real helper of this build claims the pidfile, alone…
  const replacement = await sb.waitFor(() => {
    const [p, version] = (sb.file("watchdog.pid").exists ? sb.file("watchdog.pid").text : "").trim().split(/\s+/);
    const pid = Number(p);
    return pid && pid !== standIn.pid && others().includes(pid) ? { pid, version } : null;
  }, { what: "the replacement helper spawn" });
  expect(replacement.version).toBe(PLUGIN_VERSION);
  const args = sb.helperProcesses().find((h) => h.pid === replacement.pid)!.args;
  expect(args.endsWith("/cc-watchdog.mjs") || args.endsWith(" cc-watchdog")).toBe(true);
  await Bun.sleep(300);
  expect(others()).toEqual([replacement.pid]);
  // …and its courier delivers the queued frame, once, as the hook frame it is (never `x-cc-role`; the
  // helper's own posts for the session, which carry it, are not the frame).
  const hookFrames = () => directPosts(sb).filter((p) => p.headers["x-cc-role"] === undefined);
  await sb.waitFor(() => hookFrames().length >= 1 || null, { what: "the courier to deliver the queued frame" });
  await Bun.sleep(200);
  expect(hookFrames()).toHaveLength(1);
});

spec("BS-TR-09", "every helper exit writes its last outbox-stats line, counting its traffic and the hooks' fallbacks, and drains the capped fallback log", async (sb) => {
  const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
  const leftovers = () => sb.ls().filter((n) => n.startsWith("outbox-fallbacks"));
  // The hooks' log, appended once per direct upload; a one-sweep helper's exit writes the line.
  sb.write("outbox-fallbacks", "switch\nstuck\n");
  await writeFrame(sb, { sessionId: "a", writtenAt: Date.now() });
  await sb.helper.sweepOnce({ env: quiet });
  const [line, ...more] = sb.trace("outbox-stats");
  expect(more).toEqual([]);
  expect(line).toMatchObject({
    event: "outbox-stats", windowMs: expect.any(Number), written: 1, sent: 1, merged: 0, failed: 0, dropped: {},
    waitP50: expect.any(Number), waitP90: expect.any(Number), waitMax: expect.any(Number),
    uploadP50: expect.any(Number), uploadP90: expect.any(Number), fallbacks: { switch: 1, stuck: 1 },
  });
  expect(leftovers()).toEqual([]);

  // A quiet window writes no line at all.
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.trace("outbox-stats")).toHaveLength(1);

  // A SIGTERMed helper writes its line too, and leaves no `.reading` file behind (NOM-233).
  await sb.helper.start({ env: { ...quiet, NOMO_POLL_MS: "100" } });
  sb.write("outbox-fallbacks", "full\n");
  await writeFrame(sb, { sessionId: "b", writtenAt: Date.now() });
  await sb.waitFor(() => sb.ls("outbox").length === 0 || null, { what: "the frame delivered" });
  await sb.helper.stop();
  expect(sb.trace("outbox-stats").slice(1)).toEqual([expect.objectContaining({ sent: 1, fallbacks: { full: 1 } })]);
  expect(leftovers()).toEqual([]);

  // A `.reading` left by a reader that died mid-read is adopted, counted and deleted; a live reader's is not touched.
  const dead = `outbox-fallbacks.${await sb.deadPid()}.reading`;
  const live = `outbox-fallbacks.${sb.livePid()}.reading`;
  sb.write(dead, "no-helper\n");
  sb.write(live, "old-helper\n");
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.trace("outbox-stats").slice(2)).toEqual([expect.objectContaining({ sent: 0, fallbacks: { "no-helper": 1 } })]);
  expect(leftovers()).toEqual([live]);

  // A full log (≥ 16 384 bytes) takes no more lines.
  const full = "switch\n".repeat(2341) + "x"; // 16 388 bytes
  sb.write("outbox-fallbacks", full);
  await sb.run("cc-status", { stdin: toolUse(), env: { NOMO_OUTBOX: "0" } });
  expect(sb.file("outbox-fallbacks").text).toBe(full);
});

spec("BS-TR-66", "a state dir the user does not own, or an outbox or lock folder that is a link or a file, gets no frame and no fallback line: the hook uploads directly", async (sb) => {
  standInHelper(sb);
  const uid = process.getuid!();
  const elsewhere = join(sb.root, "elsewhere");
  mkdirSync(elsewhere, { recursive: true });
  const clear = () => { for (const n of ["outbox", "outbox-locks", "outbox-fallbacks"]) rmSync(sb.path(n), { recursive: true, force: true }); };
  const variants: [string, () => void, Record<string, string>][] = [
    ["outbox/ is a link to a real folder", () => symlinkSync(elsewhere, sb.path("outbox")), {}],
    ["outbox/ is a regular file", () => sb.write("outbox", "not a folder"), {}],
    ["outbox-locks/ is a link", () => symlinkSync(elsewhere, sb.path("outbox-locks")), {}],
    // Under rust a state dir another user owns is not used by any entry at all (plan D93): no upload either,
    // which BS-NEW-124 holds the Rust engine to. TypeScript only skips the outbox.
    ...(ENGINE === "ts" ? [["the state dir belongs to another user", () => {}, { NOMO_TEST_UID: String(uid + 1) }] as [string, () => void, Record<string, string>]] : []),
  ];
  for (const [i, [what, arrange, env]] of variants.entries()) {
    clear();
    arrange();
    const sid = `s${i}`;
    const r = await sb.run("cc-status", { stdin: toolUse(sid), env: { ...withHelper, ...env } });
    expect(r.exitCode, what).toBe(0);
    expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid), what).toHaveLength(1);
    expect(readdirSync(elsewhere), what).toEqual([]);
    expect(sb.file("outbox-fallbacks").exists, what).toBe(false);
  }
  expect(sb.file("outbox").text).toBe("");

  // Control: the owner check against our own uid passes, and the frame is queued.
  clear();
  await sb.run("cc-status", { stdin: toolUse("ctl"), env: { ...withHelper, NOMO_TEST_UID: String(uid) } });
  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "ctl")).toEqual([]);
  expect(queued(sb)).toHaveLength(1);
});

spec("BS-TR-68", "the fallback log is appended only as a regular file (never through a link, never blocking on a FIFO), and the helper counts only known reasons from its first 16 KB", { env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence" } }, async (sb) => {
  // A link: the hook's direct upload leaves the file it points at alone.
  const target = sb.write(join(sb.root, "elsewhere", "target"), "untouched\n");
  symlinkSync(target, sb.path("outbox-fallbacks"));
  await sb.run("cc-status", { stdin: toolUse("l1"), env: { NOMO_OUTBOX: "0" } });
  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "l1")).toHaveLength(1);
  expect(sb.file(target).text).toBe("untouched\n");
  // …and the helper's read never follows it either: the link is taken away, the target stays.
  await sb.helper.sweepOnce();
  expect(sb.file(target).text).toBe("untouched\n");
  expect(sb.trace("outbox-stats")).toEqual([]);
  rmSync(sb.path("outbox-fallbacks"), { force: true });

  // A FIFO nobody reads: the hook does not block on it.
  expect(spawnSync("/usr/bin/mkfifo", [sb.path("outbox-fallbacks")]).status).toBe(0);
  const fifo = await sb.run("cc-status", { stdin: toolUse("f1"), env: { NOMO_OUTBOX: "0" }, timeoutMs: 10_000 });
  expect(fifo.timedOut).toBe(false);
  expect(fifo.ms).toBeLessThan(5000);
  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "f1")).toHaveLength(1);
  rmSync(sb.path("outbox-fallbacks"), { force: true });

  // Only known reasons count, only from the first 16 384 bytes.
  const head = `switch\nbogus\n${"y".repeat(200)}\n`;
  sb.write("outbox-fallbacks", `${head}${"x".repeat(16 * 1024 - head.length - 1)}\nstuck\n`);
  await sb.helper.sweepOnce();
  const stats = sb.trace("outbox-stats");
  expect(stats).toHaveLength(1);
  expect(stats[0]!.fallbacks).toEqual({ switch: 1 });
  expect(sb.ls("").filter((n) => n.startsWith("outbox-fallbacks"))).toEqual([]);
});
