// AG: Uninstall (`nomo setup uninstall`, engine/src/setup/flow.rs). Cursor, Antigravity and Devin run their
// leg's --uninstall in-process, so removal works with no ~/.nomo checkout.
import { expect } from "bun:test";
import { chmodSync, existsSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { INSTALLER, installer, npmPackage } from "./cli-kit";

spec("BS-AG-83", "installer: --uninstall without an agent is a usage error, even with -y", INSTALLER, async (sb) => {
  const cli = installer(sb);
  for (const args of [["--uninstall"], ["--uninstall", "-y"]]) {
    const r = await cli.run(args);
    expect([args, r.exitCode]).toEqual([args, 2]);
    expect(r.stderr).toContain("nomo-ai: --uninstall needs to know which agent — name it, e.g.:\n");
  }
  const dry = await cli.run(["--uninstall", "--claude", "--dry-run"]);
  expect(dry.stdout).toContain("dry run — nothing will be removed\n\n");
});

spec("BS-AG-84", "installer: Claude Code and Codex uninstalls are the hosts' own; the command is printed and nothing runs", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.fakeBin("codex");
  const r = await cli.run(["--uninstall", "--claude", "--codex"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Claude Code\n  not covered by nomo-ai — remove it with:\n    claude plugin uninstall nomo-cc@nomo\n");
  expect(r.stdout).toContain("OpenAI Codex\n  not covered by nomo-ai — remove it with:\n    codex plugin remove nomo@nomo\n");
  expect(r.stdout).not.toContain("$ claude");
  expect([sb.fakeCalls("claude"), sb.fakeCalls("codex")]).toEqual([[], []]);
});

spec("BS-AG-85", "installer: --uninstall --antigravity runs the antigravity leg's --uninstall in-process (no checkout needed)", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.gemini/config/hooks.json", { theirs: { PreInvocation: [{ command: "/mine.sh" }] }, nomo: { PreInvocation: [{ command: "/x/antigravity-hook.sh" }] } });
  const r = await cli.run(["--uninstall", "--antigravity", "-y"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Antigravity\n  $ nomo setup antigravity-install --uninstall\n");
  expect(sb.file("~/.gemini/config/hooks.json").json() as unknown).toEqual({ theirs: { PreInvocation: [{ command: "/mine.sh" }] } });
  expect(sb.file("~/.nomo").exists).toBe(false);
});

spec("BS-AG-86", "installer: a checkout-leg uninstall needs no ~/.nomo checkout: it removes Nomo's lines, and --dry-run only names the leg", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const ours = { command: "'/x/.nomo/plugin/scripts/run.sh' '/x/.nomo/plugin/dist/cursor-status.mjs'" };
  sb.write("~/.cursor/hooks.json", { version: 1, hooks: { stop: [ours, { command: "my-own-hook" }] } });

  const dry = await cli.run(["--uninstall", "--cursor", "--dry-run"]);
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain("Cursor\n  would run: nomo setup cursor-install --uninstall\n");
  expect(sb.file("~/.cursor/hooks.json").json().hooks.stop).toEqual([ours, { command: "my-own-hook" }]);

  const r = await cli.run(["--uninstall", "--cursor"]);
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("Cursor\n  $ nomo setup cursor-install --uninstall\n");
  expect(sb.file("~/.cursor/hooks.json").json().hooks.stop).toEqual([{ command: "my-own-hook" }]);
  expect(sb.file("~/.nomo").exists).toBe(false);
});

const STUB = `// written by nomo-opencode-install\nexport { default } from "/x/.nomo/plugin/dist/opencode.js";\n`;
/** An OpenCode config with two Nomo stubs, two Nomo commands, and the user's own files around them. */
function opencodeConfig(sb: Sandbox): string {
  const dir = sb.path("~/.config/opencode");
  sb.write(join(dir, "plugins", "nomo.js"), STUB);
  sb.write(join(dir, "plugin", "nomo.js"), `export { default } from "/old/dist/opencode.js";\n`); // legacy, re-export only
  sb.write(join(dir, "plugins", "theirs.js"), "export default {};\n");
  sb.write(join(dir, "commands", "nomo-pair.md"), "<!-- nomo-opencode-install -->\nPair.\n");
  sb.write(join(dir, "commands", "nomo-status.md"), "<!-- nomo-opencode-install -->\nStatus.\n");
  sb.write(join(dir, "commands", "nomo-mine.md"), "The user's own command.\n");
  sb.write(join(dir, "commands", "deploy.md"), "Deploy.\n");
  sb.write(join(dir, "opencode.json"), "{}");
  return dir;
}

spec("BS-AG-87", "installer: --uninstall --opencode removes only Nomo's stubs and marked commands, then the empty legacy folder", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const dir = opencodeConfig(sb);
  const r = await cli.run(["--uninstall", "--opencode"]);

  expect(r.exitCode).toBe(0);
  for (const gone of ["plugins/nomo.js", "plugin/nomo.js", "commands/nomo-pair.md", "commands/nomo-status.md"]) {
    expect([gone, existsSync(join(dir, gone))]).toEqual([gone, false]);
    expect(r.stdout).toContain(`  removed ${join(dir, gone)}\n`);
  }
  expect(existsSync(join(dir, "plugin"))).toBe(false);
  for (const kept of ["plugins/theirs.js", "commands/nomo-mine.md", "commands/deploy.md", "opencode.json"]) expect([kept, existsSync(join(dir, kept))]).toEqual([kept, true]);
  expect(r.stdout).toContain("  Restart OpenCode to unload it. OpenCode 2.x background service: opencode service restart\n");
});

spec("BS-AG-88", "installer: the OpenCode uninstall dry run lists, an empty config says so, and an unremovable file fails", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const dir = opencodeConfig(sb);
  const dry = await cli.run(["--uninstall", "--opencode", "--dry-run"]);
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toContain(`  would remove: ${join(dir, "plugins", "nomo.js")}\n`);
  expect(dry.stdout).toContain(`  would remove: ${join(dir, "commands", "nomo-pair.md")}\n`);
  expect(dry.stdout).not.toContain("nomo-mine.md");
  expect(existsSync(join(dir, "plugins", "nomo.js"))).toBe(true);

  const elsewhere = join(sb.root, "xdg");
  sb.write(join(elsewhere, "opencode", "opencode.json"), "{}"); // XDG_CONFIG_HOME is honoured
  const empty = await cli.run(["--uninstall", "--opencode"], { env: { XDG_CONFIG_HOME: elsewhere } });
  expect(empty.exitCode).toBe(0);
  expect(empty.stdout).toContain(`  nothing of Nomo's in ${join(elsewhere, "opencode")}\n`);

  chmodSync(join(dir, "plugins"), 0o555);
  try {
    const locked = await cli.run(["--uninstall", "--opencode"]);
    expect(locked.exitCode).toBe(1);
    expect(locked.stderr).toContain(`  FAILED: could not remove ${join(dir, "plugins", "nomo.js")}: `);
  } finally {
    chmodSync(join(dir, "plugins"), 0o755);
  }
});

spec("BS-AG-89", "installer: uninstall leaves the short `nomo` command and says how to remove it", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const gbin = join(sb.root, "gbin");
  sb.write(join(gbin, ".keep"), "");
  symlinkSync(npmPackage(sb), join(gbin, "nomo"));
  sb.fakeBin("npm");
  const r = await cli.run(["uninstall", "--claude"], { env: { PATH: `${sb.binDir}:${gbin}:/usr/bin:/bin` } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("The short `nomo` command stays. To remove it too: npm uninstall -g nomo-ai\n");
  expect(sb.fakeCalls("npm")).toEqual([]);
});
