// AG: OpenCode watchdog spawn, trust cache and idle guard — since M10 the helper is the BRIDGE's business
// (plan 3.9: `nomo opencode-bridge`, or its TypeScript twin), driven here through the built plugin by
// `sb.opencode` (harness/opencode-driver.mjs). The spawn is observed for real, the same way for both engines
// (as BS-HK-47 does for the hooks): the helper the bridge starts claims watchdog.pid and shows up among the
// sandbox's helper processes. NOMO_TIME_SCALE shortens the 60 s trust window and the 15 s guard interval;
// NOMO_TEST_WATCHDOG_CHECK_LOG counts full helper checks (test seams, src/core/test-seams.ts and
// engine/src/base/seams.rs).
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { ENGINE, PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });

const alive = (pid: number) => !!spawnSync("/bin/ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().replace(/^Z.*/, "");
/** The helpers a bridge starts run with their services off: they only need to claim the pidfile. */
const QUIET = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
/** watchdog.pid of `ccDir` once it names a live helper process of this sandbox (not one of `not`). */
function claimedBy(sb: Sandbox, ccDir: string, not: number[] = []) {
  return sb.waitFor(() => {
    let raw = "";
    try { raw = readFileSync(join(ccDir, "watchdog.pid"), "utf8"); } catch { return null; }
    const [p, version] = raw.trim().split(/\s+/);
    const pid = Number.parseInt(p ?? "", 10);
    const helper = pid > 0 && !not.includes(pid) ? sb.helperProcesses().find((h) => h.pid === pid) : undefined;
    return helper ? { pid, version, args: helper.args } : null;
  }, { what: `a helper to claim ${ccDir}/watchdog.pid` });
}
/** The helper's command line as each engine's bridge starts it: TypeScript runs `<runtime> <plugin>/dist/cc-watchdog.mjs`
 *  (fenced when the runtime is a bun), Rust runs `<plugin>/bin/nomo-<platform> cc-watchdog` (plan 3.1). */
function expectHelperArgs(args: string): void {
  const tokens = args.split(/\s+/);
  if (ENGINE === "rust") return void expect(tokens).toEqual([rustBinary(), "cc-watchdog"]);
  const fence = tokens[0]!.split("/").pop()!.startsWith("bun") ? ["--config=/dev/null", "--env-file=/dev/null"] : [];
  expect(tokens).toEqual([tokens[0]!, ...fence, join(PLUGIN, "dist", "cc-watchdog.mjs")]);
}

spec("BS-AG-322", "the first frame starts the helper through the bridge (detached, this version); with no bridge nothing is sent, nothing is spawned and an older helper is not signalled", async (sb) => {
  const go = join(sb.root, "tmp", "go");
  const first = sb.opencode({ mode: "v1", steps: [busy("ses_322"), { waitFile: go }] }, { env: { NOMO_SKIP_WATCHDOG: undefined, ...QUIET } });
  await sb.relay.waitFor("POST /v1/cc/event");
  const helper = await claimedBy(sb, sb.ccDir);
  expect(helper.version).toBe(PLUGIN_VERSION);
  expectHelperArgs(helper.args);
  const [pgid, stat] = spawnSync("/bin/ps", ["-o", "pgid=,stat=", "-p", String(helper.pid)], { encoding: "utf8" }).stdout.trim().split(/\s+/);
  expect([Number(pgid) === helper.pid, (stat ?? "").includes("s")]).toEqual([true, true]); // its own session
  sb.write(go, "");
  await first;

  // No bridge at all (the engine cannot start): the plugin stays inert — it cannot evict without spawning.
  process.kill(helper.pid, "SIGTERM");
  await sb.waitFor(() => !alive(helper.pid), { what: "the first helper to exit" });
  const older = sb.liveProcess("bun /x/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${older.pid} 2.5.3`);
  const before = sb.relay.requests.length;
  await sb.opencode({ mode: "v1", steps: [busy("ses_322b"), { sleep: 500 }] },
    { env: { NOMO_SKIP_WATCHDOG: undefined, ...QUIET, NOMO_TEST_OPENCODE_BRIDGE: join(sb.root, "no-such-engine") } });
  expect(sb.relay.requests.length).toBe(before);
  expect(alive(older.pid)).toBe(true);
  expect(sb.file("watchdog.pid").text).toBe(`${older.pid} 2.5.3`);
  expect(sb.helperProcesses()).toEqual([]);
});

spec("BS-AG-323", "a confirmed helper is trusted for 60 s: ten frames inside the window cost one check, the first frame after it checks again", async (sb) => {
  const scale = 0.05; // trust window 60 s → 3 s
  const checks = join(sb.root, "tmp", "checks.log");
  const live = sb.liveProcess("bun /x/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${live.pid} 99.0.0`); // a newer helper: confirmed, left alone
  const [go, late] = [join(sb.root, "tmp", "go"), join(sb.root, "tmp", "late")];
  const frames = Array.from({ length: 10 }, (_, i) => [busy(`ses_323_${i}`), { sleep: 30_000 * scale / 10 }]).flat();
  const run = sb.opencode({ mode: "v1", steps: [...frames, { waitFile: go }, busy("ses_323_late"), { waitFile: late }] },
    { env: { NOMO_SKIP_WATCHDOG: undefined, NOMO_TIME_SCALE: String(scale), NOMO_TEST_WATCHDOG_CHECK_LOG: checks } });
  const starts = () => sb.relay.events().filter((e) => e.op !== "end").length; // one busy frame per session
  await sb.waitFor(() => starts() === 10, { what: "ten frames" });
  const t1 = Date.now();
  expect(readFileSync(checks, "utf8")).toBe("check\n");
  await Bun.sleep(Math.max(0, 61_000 * scale - (Date.now() - t1)) + 1_500); // past the window, measured from the first check
  sb.write(go, "");
  await sb.waitFor(() => starts() === 11, { what: "the late frame" });
  await Bun.sleep(100);
  expect(readFileSync(checks, "utf8")).toBe("check\ncheck\n");
  sb.write(late, "");
  await run;
  expect(alive(live.pid)).toBe(true);
});

spec("BS-AG-324", "the 2.x idle guard respawns a helper whose holder is dead or older, and leaves a live same-or-newer one alone", async (sb) => {
  const ccFor = (name: string, pidfile: string) => {
    const dir = join(sb.root, name);
    sb.write(join(dir, "config.json"), sb.pairing);
    mkdirSync(join(dir, "sessions"), { recursive: true });
    sb.write(join(dir, "watchdog.pid"), pidfile);
    return dir;
  };
  const dead = await sb.deadPid();
  const live = sb.livePid();
  const variants = {
    older: ccFor("cc-older", `${dead} 2.5.3`),
    same: ccFor("cc-same", `${live} ${PLUGIN_VERSION}`),
    newer: ccFor("cc-newer", `${live} 99.0.0`),
  };
  const scale = 0.1; // guard 15 s → 1.5 s
  const env = (dir: string) => ({ NOMO_CC_DIR: dir, NOMO_SKIP_WATCHDOG: undefined, NOMO_TIME_SCALE: String(scale), ...QUIET });
  await Promise.all([
    // One guard tick: the plugin stays up until the helper that tick started has claimed the pidfile (it
    // writes this version there), not a fixed 2.2 s that a slow start-up can outlast before the first tick.
    sb.opencode({ mode: "v2", steps: [{ waitText: [join(variants.older, "watchdog.pid"), ` ${PLUGIN_VERSION}`] }] }, { env: env(variants.older) }),
    sb.opencode({ mode: "v2", steps: [{ sleep: 31_000 * scale }] }, { env: env(variants.same) }), // two
    sb.opencode({ mode: "v2", steps: [{ sleep: 31_000 * scale }] }, { env: env(variants.newer) }),
  ]);
  const respawned = await claimedBy(sb, variants.older);
  expect(respawned.version).toBe(PLUGIN_VERSION);
  expectHelperArgs(respawned.args);
  for (const dir of [variants.same, variants.newer]) expect(Number(readFileSync(join(dir, "watchdog.pid"), "utf8").split(" ")[0])).toBe(live); // never touched
  expect(sb.helperProcesses().map((h) => h.pid)).toEqual([respawned.pid]);
});
