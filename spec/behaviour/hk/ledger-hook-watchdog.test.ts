// HK ledger gaps (NOM-226): the watchdog spawn gate, and the Codex app-server control-socket probe and
// daemon start the helper drives (shared foundation, seen from the helper's trace).
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";

const WATCHDOG = join(PLUGIN, "dist", "cc-watchdog.mjs");
const ups = (session_id: string) => ({ session_id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });

/** The spawned helpers run with their services off: they only need to claim the pidfile. */
const QUIET = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const alive = (pid: number) => !!spawnSync("/bin/ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().replace(/^Z.*/, "");
/** The helper a hook spawned, observed for real (both engines): watchdog.pid names a live helper process of
 *  this sandbox other than `not`. */
function spawned(sb: Sandbox, not: number[] = []) {
  return sb.waitFor(() => {
    const [p, version] = (sb.file("watchdog.pid").exists ? sb.file("watchdog.pid").text : "").trim().split(/\s+/);
    const pid = Number.parseInt(p ?? "", 10);
    return pid > 0 && !not.includes(pid) && sb.helperProcesses().some((h) => h.pid === pid) ? { pid, version } : null;
  }, { what: "a spawned helper to claim watchdog.pid" });
}
/** Helpers of this sandbox other than `not`, once a stray spawn has had the time to show up. */
async function othersAfterSettle(sb: Sandbox, not: number[] = []): Promise<number[]> {
  await Bun.sleep(300);
  return sb.helperProcesses().map((h) => h.pid).filter((p) => !not.includes(p));
}
async function stop(sb: Sandbox, pid: number): Promise<void> {
  try { process.kill(pid, "SIGTERM"); } catch { /* already gone */ }
  await sb.waitFor(() => !alive(pid), { what: `helper ${pid} to exit` });
}

// HK-109 — dead / garbage pidfiles spawn without a signal; an outranked holder gets ONE SIGTERM per run.
spec("BS-HK-84", "a dead or garbage pidfile spawns a helper; an outranked holder that ignores SIGTERM gets exactly one per hook run", { helper: true, env: { NOMO_OUTBOX: "0", ...QUIET }, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  // Dead or garbage: exactly one helper of this build is spawned (nothing alive to signal).
  for (const pidfile of [`${await sb.deadPid()} ${PLUGIN_VERSION}`, "nonsense"]) {
    sb.write("watchdog.pid", pidfile);
    await sb.run("cc-status", { stdin: ups("s1") });
    const helper = await spawned(sb);
    expect([pidfile, helper.version]).toEqual([pidfile, PLUGIN_VERSION]);
    expect([pidfile, await othersAfterSettle(sb, [helper.pid])]).toEqual([pidfile, []]);
    await stop(sb, helper.pid);
  }

  // An older-version holder that logs SIGTERM and keeps running (a stand-in helper, as liveProcess makes one).
  const log = sb.path("~/term.log");
  const ready = sb.path("~/term.ready"); // created once the handler is installed
  const holder = sb.startExec(["/usr/bin/env", "-i", "/usr/bin/perl", "-e",
    '$0 = shift; my $f = shift; my $r = shift; $SIG{TERM} = sub { open(my $h, ">>", $f); print $h "TERM\\n"; close $h }; open(my $o, ">", $r); close $o; sleep 1 while 1;',
    `nomo-spec:${sb.parentPid} bun ${WATCHDOG}`, log, ready], { timeoutMs: 120_000 });
  await sb.waitFor(() => sb.file(ready).exists, { what: "the stand-in holder to install its SIGTERM handler" });
  const terms = () => (sb.file(log).exists ? sb.file(log).text.split("\n").filter(Boolean).length : 0);
  for (let run = 1; run <= 2; run++) {
    // Each run starts from the outranked holder (the previous run's replacement is stopped first).
    sb.write("watchdog.pid", `${holder.pid} 2.5.3`);
    await sb.run("cc-status", { stdin: ups("s1") });
    const replacement = await spawned(sb, [holder.pid]);
    await sb.waitFor(() => terms() >= run || null, { what: `SIGTERM #${run}` });
    expect(await othersAfterSettle(sb, [holder.pid, replacement.pid])).toEqual([]);
    expect(terms()).toBe(run);
    expect(alive(holder.pid)).toBe(true);
    await stop(sb, replacement.pid);
  }
  holder.kill("SIGKILL");
  await holder.done;
});

// ── the Codex app-server control socket, as the helper sees it ─────────────────────────────────
const bridgeOn = { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100" };
const sockOf = (sb: Sandbox) => join(sb.codexHome, "app-server-control", "app-server-control.sock");

/** A socket inode with no listener: bound by a process that then exits without unlinking it. */
async function staleSocket(sb: Sandbox, path: string): Promise<void> {
  mkdirSync(join(path, ".."), { recursive: true });
  const r = await sb.exec(["/usr/bin/perl", "-MSocket", "-e", "socket(my $s, PF_UNIX, SOCK_STREAM, 0) or die $!; bind($s, pack_sockaddr_un($ARGV[0])) or die $!;", path]);
  expect(r.exitCode).toBe(0);
  expect(statSync(path).isSocket()).toBe(true);
}

/** One helper run: start it, wait until `until` holds, stop it. */
async function helperUntil(sb: Sandbox, what: string, until: () => unknown): Promise<void> {
  await sb.helper.start({ env: bridgeOn });
  try { await sb.waitFor(until, { what, timeoutMs: 15_000 }); } finally { await sb.helper.stop(); }
}

// HK-127 — the probe is a connect: nothing or a plain file is absent, a dead daemon's inode is stale.
spec("BS-HK-85", "the helper probes $CODEX_HOME/app-server-control/app-server-control.sock by connecting: absent / plain file / stale inode are down, a live listener is up", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const sock = sockOf(sb);
  const downs = () => sb.trace("codex-bridge-down");
  const attempts = () => sb.trace("codex-daemon-start").filter((l) => l.outcome === "attempt");
  const daemonStarts = () => sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start");
  const variants: [string, () => Promise<void> | void, string][] = [
    ["nothing at the path", () => {}, "absent"],
    ["a plain file", () => { mkdirSync(join(sock, ".."), { recursive: true }); writeFileSync(sock, ""); }, "absent"],
    ["a stale socket inode", async () => { rmSync(sock); await staleSocket(sb, sock); }, "stale"],
  ];
  for (const [i, [what, setup, socket]] of variants.entries()) {
    await setup();
    // The attempt line is traced BEFORE the detached `codex app-server daemon start` runs: keep the helper
    // up until that call has landed, or stopping it can cancel the spawn.
    await helperUntil(sb, `the down line and a start attempt for ${what}`, () => downs().length > i && attempts().length > i && daemonStarts().length > i);
    expect({ what, line: downs()[i] }).toEqual({ what, line: expect.objectContaining({ cause: "socket-unavailable", socket }) });
  }
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start")).toHaveLength(3);

  // A live listener: the helper attaches its bridge and never reports the daemon down.
  rmSync(sock);
  const app = await sb.codexAppServer();
  await helperUntil(sb, "the bridge to attach through `codex app-server proxy`", () => app.log().some((e) => e.kind === "spawn"));
  expect(downs()).toHaveLength(3);
  expect(attempts()).toHaveLength(3);
  expect(sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start")).toHaveLength(3);
  await app.stop();
});

// HK-128 — `codex app-server daemon start`: bounded, traced, and only a socket that accepts is success.
spec("BS-HK-86", "a daemon start is `started` only once the socket accepts; exit 0 without it, a non-zero exit, a missing binary and a hang are traced failures", { timeoutMs: 90_000 }, async (sb) => {
  const sock = sockOf(sb);
  const outcomes = () => sb.trace("codex-daemon-start").filter((l) => l.outcome !== "attempt");
  const attempts = () => sb.trace("codex-daemon-start").filter((l) => l.outcome === "attempt");
  const startCalls = () => sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start").length;
  const settle = (n: number) => helperUntil(sb, `daemon-start outcome #${n}`, () => outcomes().length >= n);

  // Exit 0, and the socket appears a beat later (the daemon binds after its parent returns).
  sb.fakeBin("codex", "exit 0");
  mkdirSync(join(sock, ".."), { recursive: true });
  const server = createServer();
  await sb.helper.start({ env: bridgeOn });
  try {
    await sb.waitFor(() => startCalls() >= 1 || null, { what: "the start attempt" });
    await new Promise<void>((resolve) => server.listen(sock, resolve));
    await sb.waitFor(() => outcomes().length >= 1 || null, { what: "the started outcome" });
  } finally { await sb.helper.stop(); }
  await new Promise<void>((resolve) => server.close(() => resolve()));
  rmSync(sock, { force: true });
  expect(outcomes()[0]).toMatchObject({ outcome: "started", waitedMs: expect.any(Number) });
  expect(outcomes()[0]!.waitedMs).toBeLessThanOrEqual(4000);

  // Exit 0 and no socket: a bounded 4000 ms wait, then no-socket.
  await settle(2);
  expect(outcomes()[1]).toMatchObject({ outcome: "no-socket", waitedMs: 4000 });

  sb.fakeBin("codex", "exit 1");
  await settle(3);
  expect(outcomes()[2]).toMatchObject({ outcome: "nonzero-exit", code: 1 });

  rmSync(join(sb.binDir, "codex"));
  await settle(4);
  expect(outcomes()[3]).toMatchObject({ outcome: "spawn-failed" });
  expect(existsSync(join(sb.binDir, "codex"))).toBe(false);

  // A child that never exits is SIGTERMed at 8000 ms.
  const termLog = sb.path("~/codex-term.log");
  sb.fakeBin("codex", `trap 'echo TERM >> ${termLog}; exit 143' TERM\nwhile :; do sleep 0.1; done`);
  await settle(5);
  expect(outcomes()[4]).toMatchObject({ outcome: "timeout" });
  expect(outcomes()[4]!.ts - attempts()[4]!.ts).toBeGreaterThanOrEqual(8000);
  await sb.waitFor(() => sb.file(termLog).text.includes("TERM") || null, { what: "the hung start child to get SIGTERM" });
  expect(startCalls()).toBe(4); // the missing binary was never run
});
