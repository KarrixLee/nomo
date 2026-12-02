// AG: Devin installer: CLI (plugin/scripts/devin-install.mjs) — usage and unknown arguments.
import { expect } from "bun:test";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

spec("BS-AG-279", "--help prints the usage line and exits 0; an unknown argument is named on stderr with exit 1", async (sb) => {
  const run = (arg: string) => sb.exec([join(sb.binDir, "node"), join(PLUGIN, "scripts/devin-install.mjs"), arg]);

  const help = await run("--help");
  expect([help.exitCode, help.stdout, help.stderr]).toEqual([0, "usage: devin-install.mjs [--uninstall] [--verbose]\n", ""]);
  const bogus = await run("--bogus");
  expect([bogus.exitCode, bogus.stdout, bogus.stderr]).toEqual([1, "", "devin-install: unknown argument: --bogus\n"]);
  expect(sb.file("~/.config/devin").exists).toBe(false);
});
