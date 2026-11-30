// AG: Helper spawn (cc-watchdog) and pidfile handoff. Ported to Rust in M3; these pin both engines.
//
// The spawn is observed for real, the same way for both engines: the helper a hook starts claims
// watchdog.pid, shows up among the sandbox's helper processes with its command line, and leads its own
// session and process group (detached). Incumbents are stand-in processes whose argv names cc-watchdog.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { ENGINE, PLUGIN, PLUGIN_VERSION, rustBinary, type Sandbox, spec } from "../../harness";

const WATCHDOG = join(PLUGIN, "dist", "cc-watchdog.mjs");
const FENCE = ["--config=/dev/null", "--env-file=/dev/null"];
/** The spawned helpers run with their services off: they only need to claim the pidfile. */
const QUIET = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_OUTBOX: "0" };
const prompt = { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" };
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
/** `<pgid> <stat>`: a detached helper leads its own process group (pgid = pid) and session (stat `s`). */
function detached(pid: number): boolean {
  const [pgid, stat] = spawnSync("/bin/ps", ["-o", "pgid=,stat=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim().split(/\s+/);
  return Number(pgid) === pid && (stat ?? "").includes("s");
}
async function stop(sb: Sandbox, pid: number): Promise<void> {
  try { process.kill(pid, "SIGTERM"); } catch { /* already gone */ }
  await sb.waitFor(() => !alive(pid), { what: `helper ${pid} to exit` });
}
async function othersAfterSettle(sb: Sandbox, not: number[] = []): Promise<number[]> {
  await Bun.sleep(300);
  return sb.helperProcesses().map((p) => p.pid).filter((p) => !not.includes(p));
}
/** One hook; `exitCode` 0. */
async function hook(sb: Sandbox, env: Record<string, string | undefined> = {}) {
  const r = await sb.run("cc-status", { stdin: prompt, env });
  expect(r.exitCode).toBe(0);
}

spec("BS-AG-35", "with no helper a hook spawns cc-watchdog detached in its own session and process group (a bun runtime fenced, a node one bare); NOMO_SKIP_WATCHDOG=1 never spawns", { helper: true, env: QUIET, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  await hook(sb);
  const first = await spawned(sb);
  expect(first.version).toBe(PLUGIN_VERSION);
  expect(detached(first.pid)).toBe(true);
  const tokens = first.args.split(/\s+/);
  if (ENGINE === "rust") {
    expect(tokens).toEqual([rustBinary(), "cc-watchdog"]); // plan 3.1: the entry name keeps `cc-watchdog`
  } else {
    // Run.sh found a bun here (its fixed candidates): the helper never reads the user's bunfig or .env.
    expect(tokens[0]!.split("/").pop()!.startsWith("bun")).toBe(true);
    expect(tokens.slice(1)).toEqual([...FENCE, WATCHDOG]);
  }
  expect(await othersAfterSettle(sb, [first.pid])).toEqual([]);
  await stop(sb, first.pid);

  // TypeScript, on a node runtime: the helper runs on node with the bare script path (node reads no bunfig).
  const node = Bun.which("node", { PATH: "/opt/homebrew/bin:/usr/local/bin:/usr/bin" });
  if (ENGINE === "ts" && node) {
    const dir = join(sb.root, "node-only");
    mkdirSync(dir, { recursive: true });
    symlinkSync(node, join(dir, "node"));
    await hook(sb, { PATH: `${dir}:/usr/bin:/bin`, NOMO_RUNTIME_CANDIDATES: "/nonexistent/bun", SHELL: "/nonexistent/sh" });
    const onNode = await spawned(sb, [first.pid]);
    const t = onNode.args.split(/\s+/);
    expect([t[0]!.split("/").pop(), t.slice(1)]).toEqual(["node", [WATCHDOG]]);
    expect(detached(onNode.pid)).toBe(true);
    await stop(sb, onNode.pid);
  }

  sb.write("watchdog.pid", "");
  await hook(sb, { NOMO_SKIP_WATCHDOG: "1" });
  expect(await othersAfterSettle(sb)).toEqual([]);
});

spec("BS-AG-36", "a live helper of this version and build is left alone; the same version from another build is replaced", { helper: true, env: QUIET, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  await sb.helper.start({ env: QUIET }); // this build's stamp, as its own helper writes it
  const build = pidfile(sb)?.build;
  expect(build).toBeTruthy();
  await sb.helper.stop();

  const incumbent = sb.liveProcess(`bun ${join(sb.root, "old", "cc-watchdog.mjs")}`);
  sb.write("watchdog.pid", `${incumbent.pid} ${PLUGIN_VERSION} ${build}`);
  await hook(sb);
  expect(await othersAfterSettle(sb, [incumbent.pid])).toEqual([]);
  expect(alive(incumbent.pid)).toBe(true);

  sb.write("watchdog.pid", `${incumbent.pid} ${PLUGIN_VERSION} 0rebuilt`);
  await hook(sb);
  await sb.waitFor(() => !alive(incumbent.pid), { what: "the stale-build helper to get SIGTERM and exit" });
  const replacement = await spawned(sb, [incumbent.pid]);
  expect(await othersAfterSettle(sb, [replacement.pid])).toEqual([]);
});

spec("BS-AG-37", "versions: a newer or unreadable live helper is left alone, an older one is replaced, a recycled pid is ignored", { helper: true, env: QUIET, entries: ["cc-status", "cc-watchdog"] }, async (sb) => {
  await sb.helper.start({ env: QUIET }); // this build's stamp, as its own helper writes it
  const build = pidfile(sb)?.build;
  await sb.helper.stop();
  const cases: [label: string, version: string, replaced: boolean][] = [
    ["newer", "9.9.9", false],
    ["unparseable", "abc", false],
    ["older", "1.0.0", true],
  ];
  for (const [label, version, replaced] of cases) {
    const incumbent = sb.liveProcess(`bun ${join(sb.root, label, "cc-watchdog.mjs")}`);
    sb.write("watchdog.pid", `${incumbent.pid} ${version} ${build}`);
    await hook(sb);
    if (replaced) {
      await sb.waitFor(() => !alive(incumbent.pid), { what: `the ${label} helper to get SIGTERM and exit` });
      const replacement = await spawned(sb, [incumbent.pid]);
      expect([label, await othersAfterSettle(sb, [replacement.pid])]).toEqual([label, []]);
      await stop(sb, replacement.pid);
    } else {
      expect([label, await othersAfterSettle(sb, [incumbent.pid]), alive(incumbent.pid)]).toEqual([label, [], true]);
    }
    await incumbent.kill();
  }

  // A live pid that is not a watchdog (a recycled pid): spawn, and never signal it.
  const stranger = sb.liveProcess();
  sb.write("watchdog.pid", `${stranger.pid} ${PLUGIN_VERSION} ${build}`);
  await hook(sb);
  const helper = await spawned(sb, [stranger.pid]);
  expect(await othersAfterSettle(sb, [helper.pid])).toEqual([]);
  await Bun.sleep(200);
  expect(alive(stranger.pid)).toBe(true);
});
