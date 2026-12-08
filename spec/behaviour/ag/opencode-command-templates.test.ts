// AG: OpenCode command templates (plugin/opencode-commands/*.md): the one shell line each installed command
// runs, executed as OpenCode's agent would (sh -c), against a root whose run.sh and shim are stand-ins.
import { expect } from "bun:test";
import { readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { spec } from "../../harness";

/** <file> → every `NOMOR=…` shell line in it, with the approvals placeholder filled in as the agent would. */
function shellLines(dir: string): [string, string][] {
  return readdirSync(dir).sort().flatMap((n) => readFileSync(join(dir, n), "utf8").split("\n")
    .filter((l) => l.startsWith("NOMOR=")).map((l) => [n, l.replaceAll("<on|off|status>", "status")] as [string, string]));
}

spec("BS-AG-331", "each installed command runs run.sh with its bundle, else the version-stable shim, else says it cannot find its files", async (sb) => {
  const copy = sb.pluginCopy("cmds");
  const root = realpathSync(copy);
  expect((await sb.exec([join(copy, "scripts", "opencode-install.sh")])).exitCode).toBe(0);
  const lines = shellLines(sb.path("~/.config/opencode/commands"));
  const calls = join(sb.root, "tmp", "calls.log");
  const recorder = `#!/bin/sh\nprintf '%s\\n' "$*" >> '${calls}'\n`;
  const runAll = async () => {
    rmSync(calls, { force: true });
    const results = [];
    for (const [, line] of lines) results.push(await sb.exec(["/bin/sh", "-c", line]));
    return { results, log: readFileSync(calls, "utf8").trim().split("\n") };
  };
  const entries = [
    ["cc-permission", "status"], ["pair", ""], ["pair", "--show-code"], ["pair", "wait --timeout 100"],
    ["reset", ""], ["status-cmd", "opencode"], ["unpair", ""], ["opencode-update", ""], ["usage", "status"],
  ];
  expect(lines.map(([n]) => n)).toEqual(["nomo-approvals.md", "nomo-pair.md", "nomo-pair.md", "nomo-pair.md", "nomo-reset.md", "nomo-status.md", "nomo-unpair.md", "nomo-update.md", "nomo-usage.md"]);

  sb.write(join(copy, "scripts", "run.sh"), recorder, { mode: 0o755 });
  let { log } = await runAll();
  expect(log).toEqual(entries.map(([e, a]) => `${root}/dist/${e}.mjs${a ? ` ${a}` : ""}`));

  rmSync(join(copy, "scripts", "run.sh"));
  sb.write("hook-shim.sh", recorder, { mode: 0o755 });
  ({ log } = await runAll());
  expect(log).toEqual(entries.map(([e, a]) => `${e}${a ? ` ${a}` : ""}`));

  rmSync(sb.path("hook-shim.sh"));
  for (const [n, line] of lines) {
    const r = await sb.exec(["/bin/sh", "-c", line]);
    expect([n, r.exitCode, r.stdout]).toEqual([n, 1, "Nomo could not find its installed files - re-run plugin/scripts/opencode-install.sh.\n"]);
  }
});
