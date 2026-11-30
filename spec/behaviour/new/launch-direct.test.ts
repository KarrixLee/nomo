// NEW: launch rows added by NOM-245 (plan 4.1): the engine keeps the hook shim current now that hook lines
// skip run.sh, a downgrade to the TypeScript line keeps working through the rev-6 shim, and the forwarding
// dist/<entry>.mjs files hand a direct `node dist/x.mjs` to the engine.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, readFileSync, renameSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, REPO, rebuildPluginCopy, type Sandbox, spec } from "../../harness";

const quiet = { NOMO_OUTBOX: "0" };
/** The suite's engine is a developer's build (tools/dev-bin.sh), which skips shim upkeep unless asked
 *  (plan 4.1). Cases about the upkeep itself ask; BS-NEW-105/106 pin the gate both ways. */
const upkeep = { ...quiet, NOMO_DEV_UPKEEP: "1" };
const SHIM_REV = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(PLUGIN, "scripts", "run.sh"), "utf8"))![1]!;
const claudeLine = (JSON.parse(readFileSync(join(PLUGIN, "hooks", "hooks.json"), "utf8")) as { hooks: Record<string, { hooks: { command: string }[] }[]> })
  .hooks.UserPromptSubmit![0]!.hooks[0]!.command;
const codexLine = (JSON.parse(readFileSync(join(PLUGIN, "hooks", "codex-hooks.json"), "utf8")) as { hooks: Record<string, { hooks: { command: string }[] }[]> })
  .hooks.UserPromptSubmit![0]!.hooks[0]!.command;
const prompt = (id: string) => ({ session_id: id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
const codexPrompt = (sb: Sandbox, id: string) => ({
  session_id: id, turn_id: "u1", hook_event_name: "UserPromptSubmit", prompt: "Fix the bug", cwd: "/tmp/p",
  transcript_path: sb.codexRollout(id, [{ type: "session_meta", payload: { id } }]),
});
const ENGINE_FILE = process.platform === "darwin" ? "nomo-darwin" : `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`;
const mtime = (sb: Sandbox, p: string) => statSync(sb.file(p).path).mtimeMs;

spec("BS-NEW-100", "a hook started straight from its line installs the version-stable shim and stamp itself (run.sh's rev, its modes); a second start writes nothing", { engines: ["rust"], installShim: false, env: upkeep, entries: ["cc-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  rmSync(join(root, "scripts", "run.sh")); // only the engine can have done it
  const first = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  expect([first.exitCode, first.stdout]).toEqual([0, ""]);
  const shim = sb.file("hook-shim.sh");
  expect(shim.mode).toBe("0700");
  expect(shim.text).toBe(readFileSync(join(root, "scripts", "hook-shim.sh"), "utf8"));
  const stamp = sb.file("hook-shim.stamp");
  expect([stamp.text, stamp.mode]).toEqual([`${SHIM_REV} ${root}\n`, "0600"]);
  expect(sb.file("").mode).toBe("0700");
  expect(sb.relay.events()).toHaveLength(1);

  const [shimAt, stampAt] = [mtime(sb, "hook-shim.sh"), mtime(sb, "hook-shim.stamp")];
  await Bun.sleep(20);
  const again = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  expect(again.exitCode).toBe(0);
  expect([mtime(sb, "hook-shim.sh"), mtime(sb, "hook-shim.stamp")]).toEqual([shimAt, stampAt]);
});

spec("BS-NEW-101", "the engine moves the shim only forward and takes the stamp only from a gone or older root, like run.sh", { engines: ["rust"], installShim: false, env: upkeep, entries: ["cc-status"] }, async (sb) => {
  const root = sb.pluginCopy("2.5.5", "a");
  const older = sb.pluginCopy("2.5.4", "b");
  const newer = sb.pluginCopy("2.5.6", "c");
  const theirs = "#!/bin/sh\n# someone else's shim\nexit 0\n";
  const hook = () => sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  const cases: [stamp: string, replaced: boolean][] = [
    [`${Number(SHIM_REV) + 1} ${newer}\n`, false], // a newer rev: never moved backwards
    [`${Number(SHIM_REV) - 1} ${newer}\n`, true], // an older rev: upgraded
    [`junk ${newer}\n`, true],
    [`${SHIM_REV} ${newer}\n`, false], // the same rev, a newer live root: the incumbent keeps it
    [`${SHIM_REV} ${older}\n`, true], // an older live root: ours is strictly newer
    [`${SHIM_REV} ${sb.root}/gone/9.9.9\n`, true], // a root that is gone
  ];
  for (const [stamp, replaced] of cases) {
    sb.write("hook-shim.sh", theirs, { mode: 0o700 });
    sb.write("hook-shim.stamp", stamp);
    expect((await hook()).exitCode).toBe(0);
    const got = [sb.file("hook-shim.sh").text === theirs, sb.file("hook-shim.stamp").text];
    expect([stamp, ...got]).toEqual([stamp, !replaced, replaced ? `${SHIM_REV} ${root}\n` : stamp]);
  }
});

spec("BS-NEW-102", "downgrade to the TypeScript line: its run.sh leaves the rev-6 shim alone, and with the new copy deleted the shim starts the old one", { installShim: false, env: upkeep, entries: ["codex-status"] }, async (sb) => {
  // 2.5.5 in Codex's cache: its first hook installs the rev-6 shim (run.sh under ts, the engine under rust).
  const cache = sb.path("~/.codex/plugins/cache/nomo/nomo");
  mkdirSync(cache, { recursive: true });
  const current = join(cache, PLUGIN_VERSION);
  renameSync(sb.pluginCopy(PLUGIN_VERSION, "x"), current);
  expect((await sb.exec(["/bin/sh", "-c", codexLine], { env: { PLUGIN_ROOT: current }, stdin: codexPrompt(sb, "t1") })).exitCode).toBe(0);
  expect(sb.file("hook-shim.stamp").text).toBe(`${SHIM_REV} ${current}\n`);
  const shim = sb.file("hook-shim.sh").text;

  // The user goes back to the released TypeScript plugin (shim rev 4); Codex deletes the 2.5.5 folder.
  const old = join(cache, "2.5.3");
  cpSync(join(REPO, "spec", "fixtures", "2.5.3"), old, { recursive: true });
  const legacy = await sb.exec([join(old, "scripts", "run.sh"), join(old, "dist", "codex-status.mjs")], { stdin: codexPrompt(sb, "t2") });
  expect(legacy.exitCode).toBe(0);
  expect(sb.file("hook-shim.sh").text).toBe(shim); // rev only moves forward
  rmSync(current, { recursive: true, force: true });

  // A daemon still holding the 2.5.5 line and root: binary gone, run.sh gone, the shim finds 2.5.3.
  const r = await sb.exec(["/bin/sh", "-c", codexLine], { env: { PLUGIN_ROOT: current }, stdin: codexPrompt(sb, "t3") });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const t3 = sb.relay.find("POST /v1/cc/event").filter((q) => q.json.sessionId === "t3");
  expect(t3.map((q) => q.headers["x-cc-version"])).toEqual(["2.5.3"]);
});

spec("BS-NEW-103", "a hook run as `node dist/<entry>.mjs` or `bun dist/<entry>.mjs` delivers exactly like the hook line, stdin and all", { env: quiet, entries: ["cc-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  for (const [runtime, id] of [["node", "n1"], ["bun", "b1"]] as const) {
    const r = await sb.exec([runtime, join(root, "dist", "cc-status.mjs")], { stdin: prompt(id) });
    expect([runtime, r.exitCode, r.stdout, r.stderr]).toEqual([runtime, 0, "", ""]);
  }
  const viaLine = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("l1") });
  expect(viaLine.exitCode).toBe(0);
  expect(sb.relay.events().map((e) => e.sessionId)).toEqual(["n1", "b1", "l1"]);
  const keys = (id: string) => Object.keys(sb.file(`sessions/${id}.json`).json());
  expect(keys("n1")).toEqual(keys("l1"));
  expect(keys("b1")).toEqual(keys("l1"));
});

spec("BS-NEW-104", "the forwarding files are generated, one per entry, and carry no engine code", { engines: ["rust"] }, async (sb) => {
  const root = sb.pluginCopy();
  const names = spawnSync("/bin/ls", [join(root, "dist")], { encoding: "utf8" }).stdout.split("\n").filter((f) => f.endsWith(".mjs"));
  expect(names.length).toBe(17); // 16 entries + opencode-bridge (M10)
  for (const f of names) {
    const text = readFileSync(join(root, "dist", f), "utf8");
    expect([f, text.split("\n").length <= 8, text.includes(`["${f.replace(/\.mjs$/, "")}", ...process.argv.slice(2)]`), text.includes("../scripts/run.sh")]).toEqual([f, true, true, true]);
  }
});

spec("BS-NEW-105", "a developer's build run straight from its line never writes the shim or stamp (no NOMO_DEV_UPKEEP)", { engines: ["rust"], installShim: false, env: quiet, entries: ["cc-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  expect((await sb.exec([join(root, "bin", ENGINE_FILE), "--dev-build"])).exitCode).toBe(0); // the suite's binary is a dev build
  const r = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.events()).toHaveLength(1); // the hook itself ran
  expect([sb.file("hook-shim.sh").exists, sb.file("hook-shim.stamp").exists]).toEqual([false, false]);
});

spec("BS-NEW-106", "a release build (no dev flag) keeps the shim current with no opt-in", { engines: ["rust"], installShim: false, env: quiet, entries: ["cc-status"], timeoutMs: 600_000 }, async (sb) => {
  const root = sb.pluginCopy();
  rebuildPluginCopy(root); // a second binary, built without NOMO_DEV_BUILD (spec/harness/rebuild.ts)
  const bin = join(root, "bin", ENGINE_FILE);
  expect((await sb.exec([bin, "--dev-build"])).exitCode).toBe(1);
  const r = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  expect(r.exitCode).toBe(0);
  expect([sb.file("hook-shim.stamp").text, sb.file("hook-shim.sh").mode]).toEqual([`${SHIM_REV} ${root}\n`, "0700"]);
});

spec("BS-NEW-107", "a stray rev-5 shim (an unreleased dev build's) is replaced by the first hook, whichever engine runs it", { installShim: false, env: upkeep, entries: ["cc-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  const live = sb.pluginCopy("2.3.53", "stray"); // the root the stray stamp names is still installed
  sb.write("hook-shim.sh", "#!/bin/sh\n# a rev-5 shim from omg-cloud-box (06505d4)\nexit 0\n", { mode: 0o700 });
  sb.write("hook-shim.stamp", `5 ${live}\n`);
  expect(Number(SHIM_REV)).toBeGreaterThan(5);
  const r = await sb.exec(["/bin/sh", "-c", claudeLine], { env: { CLAUDE_PLUGIN_ROOT: root }, stdin: prompt("s1") });
  expect(r.exitCode).toBe(0);
  expect(sb.file("hook-shim.stamp").text).toBe(`${SHIM_REV} ${root}\n`);
  expect(sb.file("hook-shim.sh").text).toBe(readFileSync(join(root, "scripts", "hook-shim.sh"), "utf8"));
});

spec("BS-NEW-108", "an engine tree with no binary for this system: a forwarding file answers once (a command says so, a hook is silent) and never loops", { engines: ["rust"], env: { ...quiet, NOMO_ENGINE: undefined }, entries: ["status-cmd", "cc-status"] }, async (sb) => {
  const root = sb.pluginCopy();
  rmSync(join(root, "bin"), { recursive: true, force: true });
  // NOMO_ENGINE unset, as on a user's machine: run.sh's transition block must not run the forwarding file.
  const cmd = await sb.exec(["node", join(root, "dist", "status-cmd.mjs"), "claude"], { timeoutMs: 10_000 });
  expect([cmd.timedOut, cmd.exitCode]).toEqual([false, 1]);
  expect(cmd.stdout).toMatch(/^Nomo has no engine for this system \(\S+ \S+\)\.\n$/);
  const hook = await sb.exec(["node", join(root, "dist", "cc-status.mjs")], { stdin: prompt("s1"), timeoutMs: 10_000 });
  expect([hook.timedOut, hook.exitCode, hook.stdout, hook.stderr]).toEqual([false, 0, "", ""]);
  expect(sb.relay.requests).toEqual([]);
});
