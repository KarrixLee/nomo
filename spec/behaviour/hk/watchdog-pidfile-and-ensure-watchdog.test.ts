// HK: Watchdog pidfile and ensureWatchdog — when a hook spawns a helper, with what command line, and
// when it leaves (or SIGTERMs) the one named in watchdog.pid.
//
// The spawn is observed for real, the same way for both engines: the helper a hook starts claims
// watchdog.pid, shows up among the sandbox's helper processes (sb.helperProcesses()) with its command
// line, and leads its own session and process group (detached). Stand-in incumbents are plain processes
// whose argv names cc-watchdog; one of them counts the SIGTERMs it receives (and survives them), which is
// how "the helper is checked once per run" is seen.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { ENGINE, PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";

const WATCHDOG = join(PLUGIN, "dist", "cc-watchdog.mjs");
const FENCE = ["--config=/dev/null", "--env-file=/dev/null"];
/** The spawned helpers run with their services off: they only need to claim the pidfile. */
const QUIET = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const ups = (session_id: string) => ({ session_id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });

const alive = (pid: number) => !!spawnSync("/bin/ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().replace(/^Z.*/, "");
function pidfile(sb: Sandbox): { pid: number; version?: string; build?: string } | null {
  const f = sb.file("watchdog.pid");
  if (!f.exists) return null;
  const [p, version, build] = f.text.trim().split(/\s+/);
  const pid = Number.parseInt(p ?? "", 10);
  return pid > 0 ? { pid, ...(version ? { version } : {}), ...(build ? { build } : {}) } : null;
}
/** The helper a hook spawned: watchdog.pid names a live helper process of this sandbox (not one of `not`). */
function spawned(sb: Sandbox, not: number[] = []) {
  return sb.waitFor(() => {
    const p = pidfile(sb);
    const h = p && !not.includes(p.pid) ? sb.helperProcesses().find((x) => x.pid === p.pid) : undefined;
    return p && h ? { ...p, args: h.args } : null;
  }, { what: "a spawned helper to claim watchdog.pid" });
}
/** Leads its own session and process group: Node's `detached: true`, and the Rust helper's setsid. */
function detached(pid: number): boolean {
  const [pgid, stat] = spawnSync("/bin/ps", ["-o", "pgid=,stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().split(/\s+/);
  return Number(pgid) === pid && (stat ?? "").includes("s");
}
/** The helper's command line as each engine builds it: TypeScript runs `<runtime> <plugin>/dist/cc-watchdog.mjs`,
 *  with the fence flags first when the runtime is a bun (so it never reads the user's bunfig/.env); Rust runs
 *  `<plugin>/bin/nomo-<platform> cc-watchdog` (plan 3.1). */
function expectHelperArgs(args: string): void {
  const tokens = args.split(/\s+/);
  if (ENGINE === "rust") return void expect(tokens).toEqual([rustBinary(), "cc-watchdog"]);
  const runtime = tokens[0]!.split("/").pop()!;
  expect(tokens).toEqual(runtime.startsWith("bun") ? [tokens[0]!, ...FENCE, WATCHDOG] : [tokens[0]!, WATCHDOG]);
}
/** SIGTERM a helper and wait until it is gone (it hands watchdog.pid back on the way out). */
async function stop(sb: Sandbox, pid: number): Promise<void> {
  try { process.kill(pid, "SIGTERM"); } catch { /* already gone */ }
  await sb.waitFor(() => !alive(pid), { what: `helper ${pid} to exit` });
}
/** Helpers of this sandbox other than `not`, once a stray spawn has had the time to show up. */
async function othersAfterSettle(sb: Sandbox, not: number[] = []): Promise<number[]> {
  await Bun.sleep(300);
  return sb.helperProcesses().map((p) => p.pid).filter((p) => !not.includes(p));
}
/** A stand-in incumbent that counts the SIGTERMs it receives and survives them. */
function termCounter(sb: Sandbox, argv: string) {
  const log = join(sb.root, "tmp", `terms-${Date.now()}`);
  const p = sb.startExec(["/usr/bin/perl", "-e", '$0 = shift; my $log = shift; $SIG{TERM} = sub { open(my $f, ">>", $log); print $f "TERM\\n"; close $f }; sleep 1 while 1;', argv, log], { timeoutMs: 120_000 });
  return { pid: p.pid, terms: () => (sb.file(log).exists ? sb.file(log).text.split("\n").filter(Boolean).length : 0), kill: () => p.kill("SIGKILL") };
}

spec("BS-HK-47", "with no helper running, a paired event spawns one (detached; a bun runtime fenced), checks it once per run; a suppressed event spawns none", { helper: true, env: { NOMO_OUTBOX: "0", ...QUIET }, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  await sb.run("cc-status", { stdin: ups("s1") });
  const first = await spawned(sb);
  expect(first.version).toBe(PLUGIN_VERSION);
  expectHelperArgs(first.args);
  expect(detached(first.pid)).toBe(true);
  expect(await othersAfterSettle(sb, [first.pid])).toEqual([]); // spawned exactly once

  // A /clear run sends two frames (the predecessor's end and its own start) but checks the helper once:
  // an outranked incumbent gets exactly ONE SIGTERM, and one replacement claims the pidfile.
  await stop(sb, first.pid);
  const incumbent = termCounter(sb, `bun ${join(sb.root, "old", "cc-watchdog.mjs")}`);
  await sb.waitFor(() => alive(incumbent.pid), { what: "the stand-in incumbent" });
  sb.write("watchdog.pid", `${incumbent.pid} 2.5.3`);
  sb.record("A", { pid: sb.parentPid });
  // The hook's own frames only (no x-cc-role): the replacement it spawns may already have swept and greeted
  // s1 and B by the time the run returns (a Rust helper's first sweep takes ~2 ms, NOM-246).
  const hookEvents = () => sb.relay.find("POST /v1/cc/event").filter((r) => r.headers["x-cc-role"] === undefined).map((r) => r.json);
  const before = hookEvents().length;
  await sb.run("cc-status", { stdin: { ...ups("B"), hook_event_name: "SessionStart", source: "clear", transcript_path: sb.claudeTranscript([{ type: "ai-title", aiTitle: "T" }]) } });
  expect(hookEvents().slice(before).map((e) => e.sessionId)).toEqual(["A", "B"]);
  const second = await spawned(sb, [incumbent.pid]);
  expect(await othersAfterSettle(sb, [incumbent.pid, second.pid])).toEqual([]);
  expect(incumbent.terms()).toBe(1);

  // A suppressed event (a headless invoker) spawns nothing.
  await stop(sb, second.pid);
  incumbent.kill();
  await sb.waitFor(() => !alive(incumbent.pid), { what: "the stand-in to exit" });
  sb.write("watchdog.pid", "");
  await sb.run("cc-status", { stdin: ups("h1"), parentArgv: "claude -p --output-format stream-json" });
  expect(sb.file("sessions/h1.json").exists).toBe(false);
  expect(await othersAfterSettle(sb)).toEqual([]);
});

spec("BS-HK-56", "a pidfile naming a live process that is not a watchdog is stale: a new helper is spawned, the process left alone", { helper: true, env: QUIET, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  const stranger = sb.liveProcess(); // a plain `sleep`
  sb.write("watchdog.pid", `${stranger.pid} ${PLUGIN_VERSION}`);
  await sb.run("cc-status", { stdin: ups("s1") });

  const helper = await spawned(sb, [stranger.pid]);
  expectHelperArgs(helper.args);
  expect(await othersAfterSettle(sb, [helper.pid])).toEqual([]);
  expect(alive(stranger.pid)).toBe(true);
});

spec("BS-HK-57", "a live helper is SIGTERMed and replaced only when this build outranks it (older, bare pid, or another bundle of the same version)", { helper: true, env: QUIET, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  // This build's stamp, as its own helper writes it into the pidfile.
  await sb.helper.start({ env: QUIET });
  const build = pidfile(sb)?.build;
  expect(build).toBeTruthy();
  await sb.helper.stop();

  const holderWith = async (version: string | null, expectTakeover: boolean) => {
    const holder = sb.liveProcess(`bun ${WATCHDOG}`);
    sb.write("watchdog.pid", version === null ? `${holder.pid}` : `${holder.pid} ${version}`);
    await sb.run("cc-status", { stdin: ups("s1") });
    if (expectTakeover) {
      await sb.waitFor(() => !alive(holder.pid) || null, { what: `the outranked helper (${version}) to be SIGTERMed` });
      const replacement = await spawned(sb, [holder.pid]);
      expect([version, replacement.version]).toEqual([version, PLUGIN_VERSION]);
      expect(await othersAfterSettle(sb, [replacement.pid])).toEqual([]);
      await stop(sb, replacement.pid);
    } else {
      expect([version, await othersAfterSettle(sb, [holder.pid])]).toEqual([version, []]);
      expect([version, alive(holder.pid)]).toEqual([version, true]);
      expect(pidfile(sb)?.pid).toBe(holder.pid);
    }
    await holder.kill();
  };

  await holderWith("2.5.3", true);                          // older → replaced
  await holderWith(null, true);                             // bare pid = version unknown = older
  await holderWith(`${PLUGIN_VERSION} ${build}`, false);    // same version, same build
  await holderWith(PLUGIN_VERSION, false);                  // same version, build unknown
  await holderWith(`${PLUGIN_VERSION} 0stale0`, true);      // same version rebuilt in place → replaced
  await holderWith("99.0.0", false);                        // newer peer install
  await holderWith("not-a-version", false);                 // unparseable: never evict
});
