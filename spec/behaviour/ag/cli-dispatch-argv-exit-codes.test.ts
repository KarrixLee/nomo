// AG: CLI dispatch, argv and exit codes (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";
import { INSTALLER, INSTALLER_VERSION, installer } from "./cli-kit";

const USAGE_HEAD = `nomo-ai ${INSTALLER_VERSION} — install (or update) the Nomo plugin for your coding agents.`;

spec("BS-AG-41", "installer (engine-independent): an unknown command word fails with usage and installs nothing", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const r = await cli.run(["instal", "--claude"]);

  expect(r.exitCode).toBe(2);
  expect(r.stderr).toContain("nomo-ai: unknown command: instal\n");
  expect(r.stderr).toContain(USAGE_HEAD);
  expect(r.stdout).not.toContain("Nomo plugin installer");
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-42", "installer (engine-independent): `uninstall` is the --uninstall flag", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const bare = await cli.run(["uninstall"]);
  expect(bare.exitCode).toBe(2);
  expect(bare.stderr).toContain("--uninstall needs to know which agent");

  const claude = await cli.run(["uninstall", "--claude"]);
  expect(claude.exitCode).toBe(0);
  expect(claude.stdout).toContain("claude plugin uninstall nomo-cc@nomo");
});

spec("BS-AG-43", "installer (engine-independent): --help prints usage on stdout without a banner; an unknown flag exits 2", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const help = await cli.run(["--help"]);
  expect(help.exitCode).toBe(0);
  expect(help.stdout.startsWith(USAGE_HEAD)).toBe(true);
  expect(help.stdout).not.toContain("Nomo plugin installer");
  expect(help.stderr).toBe("");

  const bad = await cli.run(["--bogus"]);
  expect(bad.exitCode).toBe(2);
  expect(bad.stderr).toContain("nomo-ai: unknown argument: --bogus\n");
  expect(bad.stderr).toContain(USAGE_HEAD);
  expect(bad.stdout).toBe("");
});

spec("BS-AG-44", "installer (engine-independent): --global is a legacy no-op and --claude -y runs the two marketplace commands", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.fakeBin("npm");
  const r = await cli.run(["--claude", "--global", "-y"]);

  expect(r.exitCode).toBe(0);
  expect(r.stderr).not.toContain("unknown argument");
  expect(sb.fakeCalls("claude")).toEqual([
    ["plugin", "marketplace", "add", "KarrixLee/nomo"],
    ["plugin", "install", "nomo-cc@nomo", "-y"],
  ]);
});

spec("BS-AG-45", "installer (engine-independent): --ref without a value (or swallowing a flag) is a usage error", INSTALLER, async (sb) => {
  const cli = installer(sb);
  for (const args of [["--ref"], ["--ref", "--opencode"], ["--ref="]]) {
    const r = await cli.run(args);
    expect([args, r.exitCode]).toEqual([args, 2]);
    expect(r.stderr).toContain("nomo-ai: --ref needs a branch or tag name\n");
    expect(r.stderr).toContain(USAGE_HEAD);
  }
  expect(sb.fakeCalls("git")).toEqual([]);
});

spec("BS-AG-46", "installer (engine-independent): --version prints exactly the package version, and wins over later junk", INSTALLER, async (sb) => {
  const cli = installer(sb);
  for (const args of [["--version"], ["-v", "--bogus"]]) {
    const r = await cli.run(args);
    expect([args, r.exitCode, r.stdout, r.stderr]).toEqual([args, 0, `${INSTALLER_VERSION}\n`, ""]);
  }
});

spec("BS-AG-47", "installer (engine-independent): -y on a machine with no agent at all exits 1 naming every agent", INSTALLER, async (sb) => {
  const cli = installer(sb);
  const r = await cli.run(["-y"]);

  expect(r.exitCode).toBe(1);
  expect(r.stderr.startsWith("\nnomo-ai: found no Claude Code, Codex, OpenCode, Cursor, Antigravity or Devin install on this machine.\n")).toBe(true);
  expect(r.stderr.trimEnd().split("\n")).toHaveLength(4); // the blank line + three fixed lines
});

spec("BS-AG-48", "installer (engine-independent): no agent flag and no --yes off a terminal refuses to guess", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.write("~/.claude/.keep", "");
  const r = await cli.run([]);

  expect(r.exitCode).toBe(2);
  expect(r.stderr).toContain("\nnomo-ai: not a terminal, so there is nobody to ask.\n");
  expect(sb.fakeCalls("claude")).toEqual([]);
});

spec("BS-AG-49", "installer (engine-independent): --all skips Cursor, Antigravity and Devin when they are not on this machine", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.fakeBin("codex");
  const r = await cli.run(["--dry-run", "--all"]);

  expect(r.exitCode).toBe(0);
  for (const label of ["Cursor", "Antigravity", "Devin"]) {
    expect(r.stdout).toContain(`${label} was not found on this machine — skipped. Name it with --${label.toLowerCase()} to install it anyway.\n`);
  }
  for (const script of ["cursor-install.mjs", "antigravity-install.mjs", "devin-install.mjs"]) expect(r.stdout).not.toContain(script);
  expect(r.stdout).toContain("claude plugin install nomo-cc@nomo");
  expect(r.stdout).toContain("opencode-install.sh");
});

spec("BS-AG-50", "installer (engine-independent): an agent found by binary or by config dir, or named alongside --all, is never skipped", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  sb.fakeBin("codex");

  sb.fakeBin("devin");
  const byBinary = await cli.run(["--dry-run", "--all"]);
  expect(byBinary.stdout).toContain(`node ${sb.home}/.nomo/plugin/scripts/devin-install.mjs`);
  expect(byBinary.stdout).not.toContain("Devin was not found");
  rmSync(join(sb.binDir, "devin"));

  sb.write("~/.config/devin/.keep", "");
  const byDir = await cli.run(["--dry-run", "--all"]);
  expect(byDir.stdout).toContain(`node ${sb.home}/.nomo/plugin/scripts/devin-install.mjs`);

  const named = await cli.run(["--dry-run", "--all", "--cursor"]);
  expect(named.exitCode).toBe(0);
  expect(named.stdout).toContain(`node ${sb.home}/.nomo/plugin/scripts/cursor-install.mjs`);
  expect(named.stdout).not.toContain("Cursor was not found");
});

spec("BS-AG-51", "installer (engine-independent): a failed leg prints FAILED, the next agent still installs, and the failure is reported at the end", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude", `[ "$2" = marketplace ] && exit 3; exit 0`);
  sb.fakeBin("codex");
  const r = await cli.run(["--claude", "--codex", "--no-global"]);

  expect(r.exitCode).toBe(1);
  expect(r.stdout).toContain(
    "Claude Code\n  $ claude plugin marketplace add KarrixLee/nomo\n  FAILED\n\n" +
    "OpenAI Codex\n  $ codex plugin marketplace add KarrixLee/nomo\n  $ codex plugin add nomo@nomo\n  ok\n\n",
  );
  expect(r.stderr).toBe(
    "nomo-ai: Claude Code — FAILED\n" +
    "  claude plugin marketplace add KarrixLee/nomo\n    exited 3\n" +
    "  Run that command by hand, or from inside Claude Code:\n      /plugin marketplace add KarrixLee/nomo\n      /plugin install nomo-cc@nomo\n\n",
  );
  expect(sb.fakeCalls("claude")).toEqual([["plugin", "marketplace", "add", "KarrixLee/nomo"]]);
  expect(sb.fakeCalls("codex")).toHaveLength(2);
});

spec("BS-AG-52", "installer (engine-independent): --dry-run prints the plan and every command it would run, and runs and writes nothing", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.claude/.keep", "");
  sb.fakeBin("claude");
  sb.fakeBin("npm");
  sb.fakeBin("git"); // replaces the kit's refusing git: nothing may call it either
  const r = await cli.run(["--dry-run", "--claude", "--opencode"]);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain(
    "\n  1. [*] Claude Code\n         claude plugin marketplace add KarrixLee/nomo\n         claude plugin install nomo-cc@nomo -y\n" +
    "  2. [ ] OpenAI Codex  (not detected)\n  3. [*] OpenCode  (not detected)\n",
  );
  expect(r.stdout).toContain("dry run — nothing will be written\n\n");
  expect(r.stdout).toContain("  would run: claude plugin marketplace add KarrixLee/nomo\n");
  expect(r.stdout).toContain(`  would run: git clone --depth 1 https://github.com/KarrixLee/nomo.git ${sb.home}/.nomo\n`);
  expect(r.stdout).toContain(`  would run: ${sb.home}/.nomo/plugin/scripts/opencode-install.sh\n`);
  expect(r.stdout).toContain("  would run: npm install -g nomo-ai\n");
  expect(r.stdout).toContain("  ok (dry run)\n");
  expect(r.stdout).not.toContain("Pair your phone");
  expect(r.stdout).not.toContain("What's left");
  for (const tool of ["claude", "npm", "git"]) expect([tool, sb.fakeCalls(tool)]).toEqual([tool, []]);
  expect(sb.file("short-command").exists).toBe(false);
  expect(sb.file("~/.nomo").exists).toBe(false);
});

spec("BS-AG-53", "installer (engine-independent): Claude Code detected by its folder but `claude` not on PATH fails with the in-app commands", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.claude/.keep", "");
  const r = await cli.run(["--claude", "--no-global"]);

  expect(r.exitCode).toBe(1);
  expect(r.stderr).toContain("  `claude` is not on PATH\n");
  expect(r.stderr).toContain("      /plugin marketplace add KarrixLee/nomo\n");
});

spec("BS-AG-54", "installer (engine-independent): --ref says which agents it pins, and when it changes nothing", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.fakeBin("claude");
  const claude = await cli.run(["--dry-run", "--claude", "--ref", "dev"]);
  expect(claude.exitCode).toBe(0);
  expect(claude.stdout).toContain(`Note: --ref dev pins the ${sb.home}/.nomo checkout (OpenCode, Cursor, Antigravity, Devin) only.\n`);
  expect(claude.stdout).toContain("  Claude Code install through their own marketplace");
  expect(claude.stdout).toContain("  None of them is selected, so --ref changes nothing in this run.\n");

  const devin = await cli.run(["--dry-run", "--devin", "--ref", "dev"]);
  expect(devin.stdout).toContain("Note: --ref dev pins");
  expect(devin.stdout).not.toContain("None of them is selected");
});
