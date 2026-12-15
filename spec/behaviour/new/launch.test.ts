// NEW: rows the plan adds — how hooks reach the engine (plan §4.1, §4.6): the dist/<entry>.mjs files
// old holders still name, the installed rev-4 shim, and the helper's build stamp.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, REPO, rebuildPluginCopy, rustBinary, type Sandbox, spec } from "../../harness";

// `usage` too: BS-NEW-08's rebuilt copy is a release build, which ignores the sandbox's NOMO_AGY_BIN (NOM-359),
// so its collector would search the real agy install folders.
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage" };
const toolUse = (id: string) => ({ session_id: id, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" });
const argsOf = (pid: number) => spawnSync("/bin/ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim();
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const pidfile = (sb: Sandbox) => { const [pid, version, build] = sb.file("watchdog.pid").text.split(" "); return { pid: Number(pid), version, build }; };
spec("BS-NEW-06", "dist/<entry>.mjs run directly by node or bun behaves exactly like run.sh", async (sb) => {
  // A plugin copy is the tree that ships: its dist/ holds the forwarding files (plan 4.1).
  const root = sb.pluginCopy();
  const viaRunSh = await sb.run("status-cmd", { args: ["claude"], pluginRoot: root });
  expect(viaRunSh.exitCode).toBe(0);
  expect(viaRunSh.stdout).toStartWith(`Nomo ${PLUGIN_VERSION} · Claude Code\n`);

  for (const runtime of ["node", "bun"]) {
    const direct = await sb.exec([runtime, join(root, "dist/status-cmd.mjs"), "claude"]);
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

spec("BS-NEW-08", "the helper's build stamp: an identical copy leaves it running, a rebuild replaces it once", { helper: true, env: quiet, timeoutMs: 600_000 }, async (sb) => {
  const [a, b, c] = ["a", "b", "c"].map((host) => sb.pluginCopy(PLUGIN_VERSION, host));
  rebuildPluginCopy(c!); // same version, another helper build stamp (spec/harness/rebuild.ts)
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
  expect(sb.helperProcesses().map((p) => p.pid)).toEqual([second.pid]);
});

spec("BS-NEW-15", "the status hook's outbox path opens no socket: it queues the frame and only the courier posts it", { helper: true, env: quiet }, async (sb) => {
  // A new helper greets the first session it sees once (x-cc-role: watchdog, BS-WDB-21). Spend that greet
  // on another session first, or after SIGCONT it races the courier's POST of s1 and the case reads
  // whichever lands first.
  sb.record("warm", { blob: await sb.phone.seal({ status: "working", sid: "warm" }) });
  const helper = await sb.helper.start();
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/event").find((q) => q.json.sessionId === "warm" && q.status === 200), { what: "the helper's greet beat for the other session" });
  // A stopped helper still holds the pidfile (the hook takes the outbox path) but cannot send anything,
  // so every request that arrives while it is stopped is the hook's own.
  helper.kill("SIGSTOP");
  const before = sb.relay.requests.length;
  const r = await sb.run("cc-status", { stdin: toolUse("s1") });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.ls("outbox")).toHaveLength(1);
  expect(sb.relay.requests.slice(before)).toEqual([]);
  const frame = sb.file(`outbox/${sb.ls("outbox")[0]}`).json();
  // The courier delivers it once the helper runs again. (No child process: a dtruss/strace spot check in M3.)
  // The helper's own beat for s1 (x-cc-role: watchdog, the record's blob) may race it: the helper may have
  // been stopped mid-sweep, and that sweep then finds the record the hook just wrote. The courier's POST is
  // the role-less one, and it carries the hook's frame body byte for byte.
  helper.kill("SIGCONT");
  // `before` counts every request, so slice that list (not the event-only one: any other request before
  // it, the 2.5.6 command socket's GET included, would shift the index).
  const post = await sb.waitFor(() => sb.relay.requests.slice(before).find((q) => q.route === "POST /v1/cc/event" && q.json.sessionId === "s1" && q.headers["x-cc-role"] === undefined), { what: "the courier's POST of s1" });
  expect(post.text).toBe(JSON.stringify(frame.body));
});

// ── Rust-only rows (planned differences) ───────────────────────────────────────────────────────────

const prompt = (id: string) => ({ session_id: id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

spec("BS-NEW-01", "nomo dispatches on the entry names: an unknown one exits 0 in silence; --version and --check answer", { entries: ["cc-status"] }, async (sb) => {
  const nomo = rustBinary();
  const bogus = await sb.exec([nomo, "bogus"], { stdin: prompt("s1") });
  expect([bogus.exitCode, bogus.stdout, bogus.stderr]).toEqual([0, "", ""]);
  const version = await sb.exec([nomo, "--version"]);
  expect([version.exitCode, version.stdout.trim()]).toEqual([0, PLUGIN_VERSION]);
  const check = await sb.exec([nomo, "cc-status", "--check"]);
  expect(check.exitCode).toBe(0);
  expect(check.stdout).toContain("cc-status"); // usage text
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
});

spec("BS-NEW-04", "run.sh takes an entry name or the old dist path and passes args and stdin through", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const runSh = join(PLUGIN, "scripts/run.sh");
  const t0 = Math.floor(Date.now() / 1000);
  const byName = await sb.exec([runSh, "cc-status"], { stdin: prompt("a") });
  const byPath = await sb.exec([runSh, join(PLUGIN, "dist/cc-status.mjs")], { stdin: prompt("b") });
  const t1 = Math.ceil(Date.now() / 1000);
  expect([byName.exitCode, byName.stdout]).toEqual([byPath.exitCode, byPath.stdout]);
  const shape = (id: string) => Object.keys(sb.file(`sessions/${id}.json`).json());
  expect(shape("a")).toEqual(shape("b"));
  const [ea, eb] = sb.relay.events();
  const [a, b] = [await sb.phone.open(ea.blob), await sb.phone.open(eb.blob)];
  // `at` and `turnStartedAt` are whole seconds, and the two runs can straddle a second (a loaded machine
  // makes it likely): a range, never equality (spec rule 8). Everything else, key order included, is equal.
  for (const [id, blob] of [["a", a], ["b", b]] as const) {
    expect([id, blob.sid]).toEqual([id, id]);
    for (const k of ["at", "turnStartedAt"]) expect([id, k, blob[k] >= t0 && blob[k] <= t1]).toEqual([id, k, true]);
  }
  const rest = ({ at: _at, turnStartedAt: _t, sid: _s, ...more }: Record<string, unknown>) => more;
  expect(Object.keys(a)).toEqual(Object.keys(b));
  expect(rest(a)).toEqual(rest(b));
  const wait = await sb.exec([runSh, join(PLUGIN, "dist/pair.mjs"), "wait", "--timeout", "1"]);
  expect([wait.exitCode, wait.stdout.trim()]).toEqual([0, "This machine is already paired ✓"]);
});

spec("BS-NEW-05", "no engine binary: hooks exit 0 in silence, commands say so and exit 1", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const root = sb.pluginCopy();
  rmSync(join(root, "bin"), { recursive: true, force: true });
  mkdirSync(join(root, "bin"));
  const hook = await sb.exec([join(root, "scripts/run.sh"), "cc-status"], { stdin: prompt("s1") });
  expect([hook.exitCode, hook.stdout, hook.stderr]).toEqual([0, "", ""]);
  expect(sb.relay.requests).toEqual([]);
  const cmd = await sb.exec([join(root, "scripts/run.sh"), "status-cmd", "claude"]);
  expect(cmd.exitCode).toBe(1);
  expect(cmd.stdout).toMatch(/^Nomo has no engine for this system \(\S+ \S+\)\.\n$/);
});

spec("BS-NEW-14", "a panic writes one trace line and exits 0 with empty stdout", { entries: ["cc-status", "status-cmd"] }, async (sb) => {
  for (const entry of ["cc-status", "status-cmd"]) {
    const before = sb.trace("panic").length;
    const r = await sb.run(entry, { stdin: prompt("s1"), env: { NOMO_TEST_PANIC: entry } });
    expect([entry, r.exitCode, r.stdout]).toEqual([entry, 0, ""]);
    expect(sb.trace("panic").length - before).toBe(1);
  }
});

spec("BS-NEW-23", "status-cmd names the engine binary and its version; a binary that cannot run is reported with its fix", async (sb) => {
  const root = sb.pluginCopy();
  const bin = join(root, "bin", basename(rustBinary()));
  const ok = await sb.exec([join(root, "scripts/run.sh"), "status-cmd", "claude"]);
  // The engine row (M11): `Engine  <real path> <version> (sha256 <first 12 hex>…)`.
  const sha = spawnSync("/usr/bin/shasum", ["-a", "256", bin], { encoding: "utf8" }).stdout.slice(0, 12);
  expect(ok.stdout).toMatch(new RegExp(`^Engine +${esc(realpathSync(bin))} ${esc(PLUGIN_VERSION)} \\(sha256 ${sha}…\\)$`, "m"));
  chmodSync(bin, 0o644);
  const broken = await sb.exec([join(root, "scripts/run.sh"), "status-cmd", "claude"]);
  expect(broken.stdout).toMatch(/^! .+$/m); // the problem line
  expect(broken.stdout).toMatch(/^→ .+$/m); // and its fix
});
