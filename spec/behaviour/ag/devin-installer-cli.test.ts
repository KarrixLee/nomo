// AG: Devin installer: CLI (`nomo setup devin-install`, engine/src/setup/devin.rs) — usage and unknown arguments.
import { expect } from "bun:test";
import { PLUGIN, setupArgv, spec } from "../../harness";

spec("BS-AG-279", "--help prints the usage line and exits 0; an unknown argument is named on stderr with exit 1", async (sb) => {
  const run = (arg: string) => sb.exec(setupArgv(PLUGIN, "devin-install", [arg]));

  const help = await run("--help");
  expect([help.exitCode, help.stdout, help.stderr]).toEqual([0, "usage: nomo setup devin-install [--uninstall] [--verbose]\n", ""]);
  const bogus = await run("--bogus");
  expect([bogus.exitCode, bogus.stdout, bogus.stderr]).toEqual([1, "", "devin-install: unknown argument: --bogus\n"]);
  expect(sb.file("~/.config/devin").exists).toBe(false);
});
