// AG: Claude Code and Codex legs (`nomo setup`, engine/src/setup/agents.rs). The Claude leg's
// fresh install, missing CLI and update row are BS-AG-44, -53 and -64; "What's left" is BS-AG-75.
import { expect } from "bun:test";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

spec("BS-AG-74", "installer: a fresh Codex install adds the marketplace then the plugin; without `codex` it names the CLI version needed", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.codex/.keep", "");
  sb.fakeBin("codex");
  const r = await cli.run(["--codex", "-y", "--no-global"]);
  expect(r.exitCode).toBe(0);
  expect(sb.fakeCalls("codex")).toEqual([["plugin", "marketplace", "add", "KarrixLee/nomo"], ["plugin", "add", "nomo@nomo"]]);

  sb.fakeBin("codex", "[ \"$2\" = add ] && exit 1; exit 0");
  const failed = await cli.run(["--codex", "-y", "--no-global"]);
  expect(failed.exitCode).toBe(1);
  expect(failed.stderr).toContain("  Run that command by hand. Codex >= 0.142 is required for `codex plugin`.\n");

  rmSync(`${sb.binDir}/codex`);
  const missing = await cli.run(["--codex", "-y", "--no-global"]);
  expect(missing.exitCode).toBe(1);
  expect(missing.stderr).toContain("  `codex` is not on PATH\n  Install the Codex CLI (>= 0.142), then run:\n");
});

spec("BS-AG-830", "installer without Git (NOM-400): the Claude Code and Codex legs run nothing and say why and where to get Git, in the terminal and in --json (`needs: \"git\"`, which Nomo Desktop's menu shows as \"needs Git\"); a Git found only off PATH (an install folder) is handed to them at the end of their PATH", INSTALLER, async (sb) => {
  const cli = installer(sb);
  sb.write("~/.codex/.keep", "");
  // Each records the PATH it was given. Not covered here or anywhere: macOS's /usr/bin/git stub and its
  // `xcode-select -p` check (the sandbox never finds /usr/bin/git first, and a real case needs a Mac without
  // Apple's command line tools).
  const paths = join(sb.root, "agent-paths");
  sb.fakeBin("claude", `printf '%s\\n' "$PATH" >> ${JSON.stringify(paths)}`);
  sb.fakeBin("codex", `printf '%s\\n' "$PATH" >> ${JSON.stringify(paths)}`);
  rmSync(`${sb.binDir}/git`);
  const noGit = { env: { PATH: sb.binDir } }; // not /usr/bin either: no Git anywhere
  const error = (who: string) => `Git isn't installed on this computer, and setting up ${who} needs it`;
  const hint = process.platform === "darwin"
    ? "Install Apple's free command line tools, which include Git: run `xcode-select --install`\nand click Install, then run this again."
    : "Install Git (for example `sudo apt install git`), then run this again.";

  const json = await cli.run(["--json", "--claude", "--codex"], noGit);
  expect(json.exitCode).toBe(1);
  expect(json.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l))).toEqual([
    { agent: "claude", ok: false, action: "failed", error: error("Claude Code"), hint, needs: "git" },
    { agent: "codex", ok: false, action: "failed", error: error("Codex"), hint, needs: "git" },
  ]);

  const terminal = await cli.run(["--claude", "-y", "--no-global"], noGit);
  expect(terminal.exitCode).toBe(1);
  expect(terminal.stderr).toContain(`nomo-ai: Claude Code — FAILED\n  ${error("Claude Code")}\n  ${hint.replace("\n", "\n  ")}\n`);
  expect(sb.fakeCalls("claude")).toEqual([]);
  expect(sb.fakeCalls("codex")).toEqual([]);

  // Git installed where the install folders are searched (NOMO_TEST_INSTALL_DIRS stands in for Homebrew's; on
  // Windows, Git for Windows' own folders, which a Nomo Desktop started before the install has off its PATH).
  mkdirSync(sb.installBin, { recursive: true });
  writeFileSync(join(sb.installBin, "git"), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  const found = await cli.run(["--json", "--claude", "--codex"], noGit);
  expect(found.exitCode).toBe(0);
  expect(found.stdout.split("\n").filter(Boolean).map((l) => JSON.parse(l))).toEqual([
    { agent: "claude", ok: true, action: "installed" },
    { agent: "codex", ok: true, action: "installed" },
  ]);
  // Three Claude Code commands, two Codex ones: each got its PATH with Git's folder at the END.
  expect(readFileSync(paths, "utf8").split("\n").filter(Boolean)).toEqual(Array(5).fill(`${sb.binDir}:${sb.installBin}`));
});
