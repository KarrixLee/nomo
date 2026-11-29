// AG: Helper spawn (cc-watchdog) and pidfile handoff. Ported to Rust in M3; these pin the TypeScript line.
//
// The spawn is observed through NOMO_RUNTIME (the runtime the hook starts the helper with): a recorder
// that logs its argv and process group, then exits, so no real helper ever starts.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, type Sandbox, spec } from "../../harness";
import { recorder } from "./launch-kit";

const WATCHDOG = join(PLUGIN, "dist", "cc-watchdog.mjs");
const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };
/** The pidfile's build stamp for this bundle: FNV-1a-32 over its bytes, base36. */
function buildStamp(): string {
  let h = 0x811c9dc5;
  for (const b of readFileSync(WATCHDOG)) h = Math.imul(h ^ b, 0x01000193);
  return (h >>> 0).toString(36);
}
/** A runtime that records `<pid> <pgid>` and its argv. */
const runtime = (sb: Sandbox, name = "node-rt") => recorder(sb, "rt", name, `ps -o pid=,pgid= -p $$ >> '${join(sb.root, "rt", `${name}.pg`)}'`);
const alive = (pid: number) => !!spawnSync("/bin/ps", ["-o", "stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().replace(/^Z.*/, "");
/** One hook, then the spawns it caused (a detached spawn may land just after the hook exits). */
async function hook(sb: Sandbox, rt: ReturnType<typeof runtime>, expectSpawns: number) {
  const r = await sb.run("cc-status", { stdin: prompt, env: { NOMO_RUNTIME: rt.path, NOMO_OUTBOX: "0" } });
  expect(r.exitCode).toBe(0);
  if (expectSpawns) await sb.waitFor(() => rt.calls().length >= expectSpawns, { what: `${expectSpawns} helper spawn(s)` });
  else await Bun.sleep(300); // nothing to wait for; give a stray spawn the chance to show up
  return rt.calls();
}

spec("BS-AG-35", "with no helper a hook spawns cc-watchdog.mjs detached on NOMO_RUNTIME (fenced when it is a bun); NOMO_SKIP_WATCHDOG=1 never spawns", { helper: true }, async (sb) => {
  const node = runtime(sb);
  expect((await hook(sb, node, 1)).map((c) => c.argv)).toEqual([[WATCHDOG]]);
  const pg = await sb.waitFor(() => sb.file(join(sb.root, "rt", "node-rt.pg")).text.trim(), { what: "the spawned runtime to record its process group" });
  const [pid, pgid] = pg.split(/\s+/);
  expect(pgid).toBe(pid); // its own process group: detached from the hook

  const bun = runtime(sb, "bun-rt");
  expect((await hook(sb, bun, 1)).map((c) => c.argv)).toEqual([["--config=/dev/null", "--env-file=/dev/null", WATCHDOG]]);

  const skipped = runtime(sb, "skip-rt");
  const r = await sb.run("cc-status", { stdin: prompt, env: { NOMO_RUNTIME: skipped.path, NOMO_OUTBOX: "0", NOMO_SKIP_WATCHDOG: "1" } });
  expect(r.exitCode).toBe(0);
  await Bun.sleep(300);
  expect(skipped.calls()).toEqual([]);
});

spec("BS-AG-36", "a live helper of this version and build is left alone; the same version from another build is replaced", { helper: true }, async (sb) => {
  const incumbent = sb.liveProcess(`bun ${join(sb.root, "old", "cc-watchdog.mjs")}`);
  sb.write("watchdog.pid", `${incumbent.pid} ${PLUGIN_VERSION} ${buildStamp()}`);
  const same = runtime(sb, "same-rt");
  expect(await hook(sb, same, 0)).toEqual([]);
  expect(alive(incumbent.pid)).toBe(true);

  sb.write("watchdog.pid", `${incumbent.pid} ${PLUGIN_VERSION} 0rebuilt`);
  const rebuilt = runtime(sb, "rebuilt-rt");
  expect(await hook(sb, rebuilt, 1)).toHaveLength(1);
  await sb.waitFor(() => !alive(incumbent.pid), { what: "the stale-build helper to get SIGTERM and exit" });
});

spec("BS-AG-37", "versions: a newer or unreadable live helper is left alone, an older one is replaced, a recycled pid is ignored", { helper: true }, async (sb) => {
  const cases: [label: string, version: string, spawns: number, killed: boolean][] = [
    ["newer", "9.9.9", 0, false],
    ["unparseable", "abc", 0, false],
    ["older", "1.0.0", 1, true],
  ];
  for (const [label, version, spawns, killed] of cases) {
    const incumbent = sb.liveProcess(`bun ${join(sb.root, label, "cc-watchdog.mjs")}`);
    sb.write("watchdog.pid", `${incumbent.pid} ${version} ${buildStamp()}`);
    const rt = runtime(sb, `${label}-rt`);
    expect([label, (await hook(sb, rt, spawns)).length]).toEqual([label, spawns]);
    if (killed) await sb.waitFor(() => !alive(incumbent.pid), { what: `the ${label} helper to get SIGTERM and exit` });
    else expect([label, alive(incumbent.pid)]).toEqual([label, true]);
    await incumbent.kill();
  }

  // A live pid that is not a watchdog (a recycled pid): spawn, and never signal it.
  const stranger = sb.liveProcess();
  sb.write("watchdog.pid", `${stranger.pid} ${PLUGIN_VERSION} ${buildStamp()}`);
  const rt = runtime(sb, "recycled-rt");
  expect(await hook(sb, rt, 1)).toHaveLength(1);
  await Bun.sleep(200);
  expect(alive(stranger.pid)).toBe(true);
});
