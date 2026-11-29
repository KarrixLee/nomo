// AG: CLI dispatch, argv and exit codes (bin/nomo-ai.mjs). Engine-independent: the installer stays JS.
import { expect } from "bun:test";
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
