// AG: Launcher: plugin/scripts/run.sh (hook-shim upkeep). Engine-independent shell (kept under option A).
// BS-AG-09 (the fresh install) is the exemplar in launch-and-agents.test.ts.
import { expect } from "bun:test";
import { copyFileSync, readFileSync, rmSync, statSync, utimesSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";
import { HOOK_SHIM, ran, SHIM_REV, standinRoot } from "./launch-kit";

const CLAUDE = "~/.claude/plugins/cache/nomo/nomo-cc";
const CODEX = "~/.codex/plugins/cache/nomo/nomo";
const runFrom = (sb: Parameters<typeof standinRoot>[0], root: string, env?: Record<string, string>) =>
  sb.exec([join(root, "scripts", "run.sh"), join(root, "dist", "cc-status.mjs")], { env });
const mtime = (path: string) => statSync(path).mtimeMs;

spec("BS-AG-10", "run.sh invoked by a relative path or under another name writes no shim and no stamp", { installShim: false }, async (sb) => {
  const root = standinRoot(sb, `${CLAUDE}/2.5.4`);
  const relative = await sb.exec(["/bin/sh", "-c", "./scripts/run.sh dist/cc-status.mjs"], { cwd: root });
  copyFileSync(join(root, "scripts", "run.sh"), join(root, "scripts", "launch.sh"));
  const renamed = await sb.exec([join(root, "scripts", "launch.sh"), join(root, "dist", "cc-status.mjs")]);

  expect([relative.exitCode, renamed.exitCode]).toEqual([0, 0]);
  expect(ran(sb)).toHaveLength(2); // the bundle still ran both times
  expect(sb.file("hook-shim.sh").exists).toBe(false);
  expect(sb.file("hook-shim.stamp").exists).toBe(false);
});

spec("BS-AG-11", "a shim that goes missing is reinstalled on the next hook; the stamp content stays", { installShim: false }, async (sb) => {
  const root = standinRoot(sb, `${CLAUDE}/2.5.4`);
  await runFrom(sb, root);
  const stamp = sb.file("hook-shim.stamp").text;
  expect(stamp).toBe(`${SHIM_REV} ${root}\n`);

  rmSync(sb.path("hook-shim.sh"));
  await runFrom(sb, root);
  expect(sb.file("hook-shim.sh").mode).toBe("0700");
  expect(sb.file("hook-shim.sh").text).toBe(sb.file(HOOK_SHIM).text);
  expect(sb.file("hook-shim.stamp").text).toBe(stamp);
});

spec("BS-AG-12", "the shim rev only moves forward: a newer recorded rev is left alone, an older or junk one is replaced", { installShim: false }, async (sb) => {
  const root = standinRoot(sb, `${CLAUDE}/2.5.4`);
  const OLD_SHIM = "#!/bin/sh\n# an older shim\nexit 0\n";

  sb.write("hook-shim.sh", OLD_SHIM, { mode: 0o700 });
  sb.write("hook-shim.stamp", `9 ${root}\n`);
  await runFrom(sb, root);
  expect(sb.file("hook-shim.sh").text).toBe(OLD_SHIM);
  expect(sb.file("hook-shim.stamp").text).toBe(`9 ${root}\n`);

  for (const rev of ["x", String(Number(SHIM_REV) - 1)]) {
    sb.write("hook-shim.sh", OLD_SHIM, { mode: 0o700 });
    sb.write("hook-shim.stamp", `${rev} ${root}\n`);
    await runFrom(sb, root);
    expect([rev, sb.file("hook-shim.stamp").text]).toEqual([rev, `${SHIM_REV} ${root}\n`]);
    expect(sb.file("hook-shim.sh").text).toBe(sb.file(HOOK_SHIM).text);
  }
});

spec("BS-AG-13", "two installs of the same version (Claude and Codex caches) never ping-pong the stamp", { installShim: false }, async (sb) => {
  const claude = standinRoot(sb, `${CLAUDE}/2.5.4`);
  const codex = standinRoot(sb, `${CODEX}/2.5.4`);
  await runFrom(sb, claude);
  const stamp = sb.path("hook-shim.stamp");
  utimesSync(stamp, 1_000_000, 1_000_000); // any rewrite would move it
  for (let i = 0; i < 3; i++) {
    await runFrom(sb, codex);
    await runFrom(sb, claude);
  }
  expect(sb.file(stamp).text).toBe(`${SHIM_REV} ${claude}\n`);
  expect(mtime(stamp)).toBe(1_000_000_000);
});

spec("BS-AG-14", "a strictly newer version takes the stamp over, an older one never takes it back, a deleted one is replaced", { installShim: false }, async (sb) => {
  const v253 = standinRoot(sb, `${CODEX}/2.5.3`);
  const v254 = standinRoot(sb, `${CLAUDE}/2.5.4`);
  const stamp = () => sb.file("hook-shim.stamp").text;

  await runFrom(sb, v253);
  expect(stamp()).toBe(`${SHIM_REV} ${v253}\n`);
  await runFrom(sb, v254);
  expect(stamp()).toBe(`${SHIM_REV} ${v254}\n`);
  await runFrom(sb, v253);
  expect(stamp()).toBe(`${SHIM_REV} ${v254}\n`);
  rmSync(join(v254, "scripts", "run.sh"));
  await runFrom(sb, v253);
  expect(stamp()).toBe(`${SHIM_REV} ${v253}\n`);
});

spec("BS-AG-15", "a hook with nothing to change writes nothing (the stamp's mtime survives)", { installShim: false }, async (sb) => {
  const root = standinRoot(sb, `${CLAUDE}/2.5.4`);
  await runFrom(sb, root);
  const stamp = sb.path("hook-shim.stamp");
  const shim = sb.path("hook-shim.sh");
  utimesSync(stamp, 1_000_000, 1_000_000);
  utimesSync(shim, 1_000_000, 1_000_000);
  await runFrom(sb, root);
  await runFrom(sb, root);

  expect([mtime(stamp), mtime(shim)]).toEqual([1_000_000_000, 1_000_000_000]);
  expect(ran(sb)).toHaveLength(3);
});

spec("BS-AG-18", "under NOMO_CC_DIR run.sh writes the shim there, so a manifest's $HOME/.config/cc-status fallback finds none", { installShim: false }, async (sb) => {
  const cc = join(sb.root, "cc");
  const root = standinRoot(sb, `${CLAUDE}/2.5.4`);
  await runFrom(sb, root, { NOMO_CC_DIR: cc });
  expect(sb.file(join(cc, "hook-shim.sh")).mode).toBe("0700");
  expect(sb.file(join(cc, "hook-shim.stamp")).text).toBe(`${SHIM_REV} ${root}\n`);
  expect(sb.file("~/.config/cc-status/hook-shim.sh").exists).toBe(false);

  // The Claude manifest's command with a root that has since been deleted: its shim fallback looks only
  // at $HOME/.config/cc-status, so nothing runs (even though the cache holds a complete version).
  const manifest = JSON.parse(sb.file(join(PLUGIN, "hooks", "hooks.json")).text);
  const cmd: string = manifest.hooks.UserPromptSubmit[0].hooks[0].command;
  const before = ran(sb).length;
  const r = await sb.exec(["/bin/sh", "-c", cmd], { env: { NOMO_CC_DIR: cc, CLAUDE_PLUGIN_ROOT: join(sb.root, "deleted", "2.5.3") }, stdin: "{}" });
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(ran(sb)).toHaveLength(before);
});

// The suite's engine is a developer's build, which takes no shim unless asked (run.sh's gate since NOM-250,
// the engine's since NOM-245): this case is about a release install, so it asks.
spec("BS-AG-09", "the first hook from a fresh plugin root installs the version-stable shim", { installShim: false, env: { NOMO_OUTBOX: "0", NOMO_DEV_UPKEEP: "1" } }, async (sb) => {
  const root = sb.pluginCopy();
  const r = await sb.exec([join(root, "scripts/run.sh"), join(root, "dist/cc-status.mjs")], { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });

  expect(r.exitCode).toBe(0);
  const shim = sb.file("hook-shim.sh");
  expect(shim.mode).toBe("0700");
  expect(shim.text).toBe(readFileSync(join(root, "scripts/hook-shim.sh"), "utf8"));
  const stamp = sb.file("hook-shim.stamp");
  expect(stamp.text).toBe(`${SHIM_REV} ${root}\n`);
  expect(stamp.mode).toBe("0600");
  expect(sb.file("").mode).toBe("0700");
  expect(sb.relay.events()).toHaveLength(1); // the bundle ran
});
