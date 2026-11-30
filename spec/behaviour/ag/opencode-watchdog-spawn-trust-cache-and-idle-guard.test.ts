// AG: OpenCode watchdog spawn, trust cache and idle guard (src/opencode/plugin.ts, src/opencode/v2.ts) — the built
// plugin driven by `sb.opencode` (harness/opencode-driver.mjs). NOMO_TIME_SCALE shortens the 60 s trust window and the
// 15 s guard interval; NOMO_TEST_WATCHDOG_CHECK_LOG counts full watchdog checks; NOMO_RUNTIME_CANDIDATES hides the fixed
// runtime spots (all test seams, src/core/test-seams.ts).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, spec } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });

const WATCHDOG = `--config=/dev/null --env-file=/dev/null ${join(PLUGIN, "dist", "cc-watchdog.mjs")}`;
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

spec("BS-AG-322", "the first frame spawns the helper with a real runtime (bun fenced); with no runtime anywhere nothing is spawned and an older helper is not signalled", async (sb) => {
  const spawns = join(sb.root, "tmp", "spawns.log");
  const runtime = sb.write(join(sb.root, "fakert", "bun"), `#!/bin/sh\necho "$*" >> '${spawns}'\n`, { mode: 0o755 });
  const go = join(sb.root, "tmp", "go");
  const first = sb.opencode({ mode: "v1", steps: [busy("ses_322"), { waitFile: go }] }, { env: { NOMO_SKIP_WATCHDOG: undefined, NOMO_RUNTIME: runtime } });
  await sb.relay.waitFor("POST /v1/cc/event");
  await sb.waitFor(() => existsSync(spawns), { what: "the spawn" });
  await Bun.sleep(100);
  expect(readFileSync(spawns, "utf8")).toBe(`${WATCHDOG}\n`);
  sb.write(go, "");
  await first;
  // The session's end frame spawns once more (the stand-in never confirms a helper), and that spawn is
  // detached: wait for its line before taking the snapshot the no-runtime half compares against.
  await sb.waitFor(() => readFileSync(spawns, "utf8") === `${WATCHDOG}\n${WATCHDOG}\n` || null, { what: "the end frame's spawn" });

  // No runtime: empty PATH, no ~/.bun, run.sh's negative cache, no fixed candidate.
  const older = sb.liveProcess("bun /x/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${older.pid} 2.5.3`);
  sb.write("runtime", "NONE:1\n");
  const spawned = readFileSync(spawns, "utf8");
  const before = sb.relay.events().length;
  const go2 = join(sb.root, "tmp", "go2");
  const second = sb.opencode({ mode: "v1", steps: [busy("ses_322b"), { waitFile: go2 }] },
    { env: { NOMO_SKIP_WATCHDOG: undefined, NOMO_RUNTIME: undefined, PATH: "", NOMO_RUNTIME_CANDIDATES: "/nonexistent/bun" } });
  await sb.relay.waitFor("POST /v1/cc/event", { count: before + 1 });
  await Bun.sleep(200);
  sb.write(go2, "");
  await second;
  expect(readFileSync(spawns, "utf8")).toBe(spawned); // nothing more was spawned
  expect(alive(older.pid)).toBe(true);
  expect(sb.file("watchdog.pid").text).toBe(`${older.pid} 2.5.3`);
});

spec("BS-AG-323", "a confirmed helper is trusted for 60 s: ten frames inside the window cost one check, the first frame after it checks again", async (sb) => {
  const scale = 0.05; // trust window 60 s → 3 s
  const checks = join(sb.root, "tmp", "checks.log");
  const runtime = sb.write(join(sb.root, "fakert", "bun"), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const live = sb.liveProcess("bun /x/cc-watchdog.mjs");
  sb.write("watchdog.pid", `${live.pid} 99.0.0`); // a newer helper: confirmed, left alone
  const [go, late] = [join(sb.root, "tmp", "go"), join(sb.root, "tmp", "late")];
  const frames = Array.from({ length: 10 }, (_, i) => [busy(`ses_323_${i}`), { sleep: 30_000 * scale / 10 }]).flat();
  const run = sb.opencode({ mode: "v1", steps: [...frames, { waitFile: go }, busy("ses_323_late"), { waitFile: late }] },
    { env: { NOMO_SKIP_WATCHDOG: undefined, NOMO_RUNTIME: runtime, NOMO_TIME_SCALE: String(scale), NOMO_TEST_WATCHDOG_CHECK_LOG: checks } });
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
  const spawns = join(sb.root, "tmp", "spawns.log");
  const runtime = sb.write(join(sb.root, "fakert", "bun"), `#!/bin/sh\necho "$NOMO_CC_DIR $*" >> '${spawns}'\n`, { mode: 0o755 });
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
  const env = (dir: string) => ({ NOMO_CC_DIR: dir, NOMO_SKIP_WATCHDOG: undefined, NOMO_RUNTIME: runtime, NOMO_TIME_SCALE: String(scale) });
  await Promise.all([
    // One guard tick: the plugin stays up until that tick's (detached) spawn has landed, not a fixed 2.2 s
    // that a slow start-up can outlast before the first tick.
    sb.opencode({ mode: "v2", steps: [{ waitText: [spawns, `${variants.older} `] }] }, { env: env(variants.older) }),
    sb.opencode({ mode: "v2", steps: [{ sleep: 31_000 * scale }] }, { env: env(variants.same) }), // two
    sb.opencode({ mode: "v2", steps: [{ sleep: 31_000 * scale }] }, { env: env(variants.newer) }),
  ]);
  const lines = existsSync(spawns) ? readFileSync(spawns, "utf8").trim().split("\n") : [];
  expect(lines).toEqual([`${variants.older} --config=/dev/null --env-file=/dev/null ${join(PLUGIN, "dist", "cc-watchdog.mjs")}`]);
  expect(Number(readFileSync(join(variants.same, "watchdog.pid"), "utf8").split(" ")[0])).toBe(live); // never touched
});
