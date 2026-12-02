// AG: Claude Code and Codex legs (bin/nomo-ai.mjs). Engine-independent: the installer stays JS. The Claude leg's
// fresh install, missing CLI and update row are BS-AG-44, -53 and -64; "What's left" is BS-AG-75.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
import { spec } from "../../harness";
import { INSTALLER, installer } from "./cli-kit";

spec("BS-AG-74", "installer (engine-independent): a fresh Codex install adds the marketplace then the plugin; without `codex` it names the CLI version needed", INSTALLER, async (sb) => {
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
