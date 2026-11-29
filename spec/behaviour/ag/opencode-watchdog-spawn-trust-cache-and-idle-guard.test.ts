// AG: OpenCode watchdog spawn, trust cache and idle guard (src/opencode/plugin.ts, src/opencode/v2.ts) — the built
// plugin driven by opencode-driver.mjs. These cases wait on the plugin's real 15 s guard interval (no seam).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, spec, type Env, type Sandbox } from "../../harness";

const DRIVER = join(import.meta.dir, "opencode-driver.mjs");
let seq = 0;
/** Run one OpenCode scenario (see opencode-driver.mjs) and return its exit and the host calls it logged. */
async function oc(sb: Sandbox, scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}) {
  const n = ++seq;
  const dir = join(sb.root, "tmp");
  const log = join(dir, `oc-${n}.calls.jsonl`);
  const directory = join(sb.root, "work", "api");
  mkdirSync(directory, { recursive: true });
  sb.write(join(dir, `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
  const r = await sb.exec([process.execPath, DRIVER, join(dir, `oc-${n}.json`), ...(opts.argv ?? [])], { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
  const calls: any[] = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  return { r, calls, directory };
}
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });

spec("BS-AG-324", "the 2.x idle guard respawns a helper whose holder is dead or older, and leaves a live same-or-newer one alone", { timeoutMs: 75_000 }, async (sb) => {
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
  const env = (dir: string) => ({ NOMO_CC_DIR: dir, NOMO_SKIP_WATCHDOG: undefined, NOMO_RUNTIME: runtime });
  await Promise.all([
    oc(sb, { mode: "v2", steps: [{ sleep: 16_500 }] }, { env: env(variants.older) }),
    oc(sb, { mode: "v2", steps: [{ sleep: 31_000 }] }, { env: env(variants.same) }),
    oc(sb, { mode: "v2", steps: [{ sleep: 31_000 }] }, { env: env(variants.newer) }),
  ]);
  const lines = existsSync(spawns) ? readFileSync(spawns, "utf8").trim().split("\n") : [];
  expect(lines).toEqual([`${variants.older} --config=/dev/null --env-file=/dev/null ${join(PLUGIN, "dist", "cc-watchdog.mjs")}`]);
  expect(Number(readFileSync(join(variants.same, "watchdog.pid"), "utf8").split(" ")[0])).toBe(live); // never touched
});
