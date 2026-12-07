// AG: Native Devin plugin and skills (.devin-plugin/plugin.json, hooks.json, plugin/devin-skills) — each
// skill command finds the plugin cache, else the hook shim, else says how to reinstall.
import { expect } from "bun:test";
import { readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";

/** Every fenced command line of the plugin's Devin skills, by skill. */
const commands = Object.fromEntries(readdirSync(join(PLUGIN, "devin-skills")).map((n) => [
  n, readFileSync(join(PLUGIN, "devin-skills", n, "SKILL.md"), "utf8").split("\n").filter((l) => l.startsWith("/bin/sh -c '")),
]));

spec("BS-AG-282", "the /nomo:status skill runs the plugin cache's run.sh, else the hook shim, else prints how to reinstall", { installShim: false }, async (sb) => {
  expect(Object.keys(commands).sort()).toEqual(["approvals", "pair", "reset", "status", "unpair", "usage"]);
  expect(Object.values(commands).flat()).toHaveLength(12);
  const [status] = commands.status!;
  const log = join(sb.root, "calls.log");
  const recorder = `#!/bin/sh\nprintf '%s\\n' "$0 $*" >> '${log}'\n`;

  const dir = join(sb.home, ".local/share/devin/cli/plugins/cache/x-nomo/1/plugin");
  sb.write(join(dir, "scripts/run.sh"), recorder, { mode: 0o755 });
  sb.write(join(dir, "dist/status-cmd.mjs"), "");
  sb.write("hook-shim.sh", recorder, { mode: 0o755 });
  let r = await sb.exec(["/bin/sh", "-c", status!]);
  expect(r.exitCode).toBe(0);
  expect(sb.file(log).text).toBe(`${dir}/scripts/run.sh ${dir}/dist/status-cmd.mjs devin\n`);

  rmSync(join(sb.home, ".local/share/devin/cli/plugins/cache"), { recursive: true });
  rmSync(log);
  r = await sb.exec(["/bin/sh", "-c", status!]);
  expect(sb.file(log).text).toBe(`${sb.path("hook-shim.sh")} status-cmd devin\n`);

  rmSync(sb.path("hook-shim.sh"));
  r = await sb.exec(["/bin/sh", "-c", status!]);
  expect([r.exitCode, r.stdout]).toEqual([1, "Nomo could not find its installed files - reinstall: devin plugins install KarrixLee/nomo\n"]);
});
