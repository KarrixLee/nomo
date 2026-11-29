// NEW: rows the plan adds — how hooks reach the engine (plan §4.1, §4.6): the dist/<entry>.mjs files
// old holders still name, the installed rev-4 shim, and the helper's build stamp.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { appendFileSync, mkdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import { ENGINE, PLUGIN, PLUGIN_VERSION, REPO, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const toolUse = (id: string) => ({ session_id: id, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" });
const argsOf = (pid: number) => spawnSync("/bin/ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim();
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const pidfile = (sb: Sandbox) => { const [pid, version, build] = sb.file("watchdog.pid").text.split(" "); return { pid: Number(pid), version, build }; };
/** Pids of helpers started from plugin copies inside this sandbox. A hook spawns the helper by its real
 *  path (/private/var/… on macOS), which sb.helperProcesses() does not match, so this reads ps itself. */
function sandboxHelpers(sb: Sandbox): number[] {
  const roots = [sb.root, realpathSync(sb.root)];
  return spawnSync("/bin/ps", ["-axo", "pid=,args="], { encoding: "utf8" }).stdout.split("\n")
    .filter((l) => l.includes("cc-watchdog") && roots.some((r) => l.includes(`${r}/plugins/`)))
    .map((l) => Number(l.trim().split(/\s+/)[0]));
}

spec("BS-NEW-06", "dist/<entry>.mjs run directly by node or bun behaves exactly like run.sh", async (sb) => {
  const viaRunSh = await sb.run("status-cmd", { args: ["claude"] });
  expect(viaRunSh.exitCode).toBe(0);
  expect(viaRunSh.stdout).toStartWith(`Nomo ${PLUGIN_VERSION} · Claude Code\n`);

  for (const runtime of ["node", "bun"]) {
    const direct = await sb.exec([runtime, join(PLUGIN, "dist/status-cmd.mjs"), "claude"]);
    expect([runtime, direct.exitCode, direct.stdout]).toEqual([runtime, viaRunSh.exitCode, viaRunSh.stdout]);
  }
});

spec("BS-NEW-07", "an installed rev-4 shim with a stale stamp finds the new plugin folder and delivers", { env: { NOMO_NOTIFY_DEFER_MS: "0" } }, async (sb) => {
  // The shim as 2.5.3 installed it, its stamp naming a plugin folder that no longer exists.
  sb.write("hook-shim.sh", readFileSync(join(REPO, "spec/fixtures/2.5.3/scripts/hook-shim.sh")), { mode: 0o700 });
  sb.write("hook-shim.stamp", `4 ${sb.root}/gone/nomo/2.5.3\n`);
  // The new plugin where Codex installs it.
  const root = sb.path(`~/.codex/plugins/cache/nomo/nomo/${PLUGIN_VERSION}`);
  mkdirSync(dirname(root), { recursive: true });
  expect(spawnSync("/bin/cp", ["-R", PLUGIN, root]).status).toBe(0);
  const shim = sb.path("hook-shim.sh");
  const rollout = sb.codexRollout("t1", [{ type: "session_meta", payload: { id: "t1" } }]);

  const status = await sb.exec([shim, "codex-status"], {
    stdin: { session_id: "t1", turn_id: "u1", hook_event_name: "UserPromptSubmit", prompt: "Fix the bug", cwd: "/tmp/p", transcript_path: rollout },
  });
  expect([status.exitCode, status.stdout]).toEqual([0, ""]);
  const [start] = sb.relay.events().filter((e) => e.sessionId === "t1");
  expect(start).toMatchObject({ sessionId: "t1" });
  expect(await sb.phone.open(start!.blob)).toMatchObject({ status: "working", agent: "codex" });

  // The notify backstop: the shim answers at once and sends the done in the background.
  const notify = await sb.exec([shim, "codex-notify", JSON.stringify({ type: "agent-turn-complete", "thread-id": "t1", "turn-id": "u1", cwd: "/tmp/p", "input-messages": ["Fix the bug"] })]);
  expect([notify.exitCode, notify.stdout]).toEqual([0, ""]);
  const done = await sb.relay.waitFor("POST /v1/cc/event", { count: 2 });
  expect(done.json).toMatchObject({ sessionId: "t1", op: "done" });
  expect(await sb.phone.open(done.json.blob)).toMatchObject({ status: "done", agent: "codex" });
});

spec("BS-NEW-08", "the helper's build stamp: an identical copy leaves it running, a rebuild replaces it once", { helper: true, env: quiet }, async (sb) => {
  const [a, b, c] = ["a", "b", "c"].map((host) => sb.pluginCopy(PLUGIN_VERSION, host));
  rebuild(c!);
  const helper = await sb.helper.start({ pluginRoot: a });
  const first = pidfile(sb);
  expect(first).toMatchObject({ pid: helper.pid, version: PLUGIN_VERSION, build: expect.any(String) });

  // A byte-identical build at another path: same stamp, the running helper is left alone.
  expect((await sb.run("cc-status", { pluginRoot: b, stdin: toolUse("s1") })).exitCode).toBe(0);
  expect(pidfile(sb)).toEqual(first);
  expect(alive(helper.pid)).toBe(true);

  // Same version, another build: the hook replaces the helper with its own…
  expect((await sb.run("cc-status", { pluginRoot: c, stdin: toolUse("s1") })).exitCode).toBe(0);
  const gone = await Promise.race([helper.done, Bun.sleep(5000).then(() => null)]);
  expect(gone).not.toBeNull();
  const second = await sb.waitFor(() => { const p = pidfile(sb); return p.pid && p.pid !== helper.pid ? p : null; }, { what: "the rebuilt helper to claim watchdog.pid" });
  expect(second.version).toBe(PLUGIN_VERSION);
  expect(second.build).not.toBe(first.build);
  expect(argsOf(second.pid)).toContain(c!);

  // …once: its next hook finds its own build running.
  expect((await sb.run("cc-status", { pluginRoot: c, stdin: toolUse("s1") })).exitCode).toBe(0);
  expect(pidfile(sb)).toEqual(second);
  expect(alive(second.pid)).toBe(true);
  expect(sandboxHelpers(sb)).toEqual([second.pid]);
});

/** Make the plugin copy at `root` a different build of the same version. TypeScript stamps the helper
 *  bundle's bytes (shared.ts:1920); the Rust stamp is baked in at compile time (plan §4.6), so a Rust
 *  run needs a second binary built with another stamp, which the harness cannot produce yet. */
function rebuild(root: string): void {
  if (ENGINE === "rust") throw new Error("BS-NEW-08 under rust needs a binary with another build stamp (harness support pending)");
  appendFileSync(join(root, "dist/cc-watchdog.mjs"), "\n// another build of the same version\n");
}
