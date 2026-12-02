// AG: Uninstall (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
import { expect } from "bun:test";
import { chmodSync, existsSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";
import { INSTALLER, installer, NOMO_AI } from "./cli-kit";

spec("BS-AG-83", "installer (engine-independent): --uninstall without an agent is a usage error, even with -y", INSTALLER, async (sb) => {
  const cli = installer(sb);
  for (const args of [["--uninstall"], ["--uninstall", "-y"]]) {
    const r = await cli.run(args);
    expect([args, r.exitCode]).toEqual([args, 2]);
    expect(r.stderr).toContain("nomo-ai: --uninstall needs to know which agent — name it, e.g.:\n");
  }
  const dry = await cli.run(["--uninstall", "--claude", "--dry-run"]);
  expect(dry.stdout).toContain("dry run — nothing will be removed\n\n");
});

spec("BS-AG-84", "installer (engine-independent): Claude Code and Codex uninstalls are the hosts' own; the command is printed and nothing runs", INSTALLER, async (sb) => {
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

spec("BS-AG-85", "installer (engine-independent): --uninstall --antigravity runs ~/.nomo's antigravity-install.mjs --uninstall", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const log = join(sb.root, "uninstall.log");
  sb.write("~/.nomo/plugin/scripts/antigravity-install.mjs", `(await import("node:fs")).appendFileSync(${JSON.stringify(log)}, process.argv.slice(2).join(" ") + "\\n");\n`);
  const r = await cli.run(["--uninstall", "--antigravity", "-y"]);

  expect(r.exitCode).toBe(0);
  expect(sb.file(log).text).toBe("--uninstall\n");
});

spec("BS-AG-86", "installer (engine-independent): without the ~/.nomo checkout a checkout-leg uninstall fails loudly with the manual command", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const r = await cli.run(["--uninstall", "--cursor"]);
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toContain(`  ${sb.home}/.nomo/plugin/scripts/cursor-install.mjs is missing — Nomo was not installed from ${sb.home}/.nomo.\n`);
  expect(r.stderr).toContain("  Installed from another checkout? Run: node <checkout>/plugin/scripts/cursor-install.mjs --uninstall\n");

  const dry = await cli.run(["--uninstall", "--cursor", "--dry-run"]);
  expect(dry.exitCode).toBe(0);
  expect(dry.stdout).toMatch(new RegExp(`  would run: \\S*node ${sb.home.replace(/[.]/g, "\\.")}/\\.nomo/plugin/scripts/cursor-install\\.mjs --uninstall\\n`));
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

spec("BS-AG-87", "installer (engine-independent): --uninstall --opencode removes only Nomo's stubs and marked commands, then the empty legacy folder", INSTALLER, async (sb) => {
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

spec("BS-AG-88", "installer (engine-independent): the OpenCode uninstall dry run lists, an empty config says so, and an unremovable file fails", INSTALLER, async (sb) => {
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

spec("BS-AG-89", "installer (engine-independent): uninstall leaves the short `nomo` command and says how to remove it", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const gbin = join(sb.root, "gbin");
  sb.write(join(gbin, ".keep"), "");
  symlinkSync(NOMO_AI, join(gbin, "nomo"));
  sb.fakeBin("npm");
  const r = await cli.run(["uninstall", "--claude"], { env: { PATH: `${sb.binDir}:${gbin}:/usr/bin:/bin` } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("The short `nomo` command stays. To remove it too: npm uninstall -g nomo-ai\n");
  expect(sb.fakeCalls("npm")).toEqual([]);
});
