// AG: Cursor skills (plugin/cursor-skills/*/SKILL.md) — the installed command lines and their fallback chain.
import { expect } from "bun:test";
import { copyFileSync, cpSync, existsSync, mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

function pluginRoot(sb: Sandbox, name = "plugin"): string {
  const root = join(sb.root, name);
  mkdirSync(join(root, "scripts"), { recursive: true });
  mkdirSync(join(root, "dist"), { recursive: true });
  copyFileSync(join(PLUGIN, "scripts", "cursor-install.mjs"), join(root, "scripts", "cursor-install.mjs"));
  cpSync(join(PLUGIN, "cursor-skills"), join(root, "cursor-skills"), { recursive: true });
  writeFileSync(join(root, "dist", "cursor-status.mjs"), "// stub bundle\n");
  writeFileSync(join(root, "scripts", "run.sh"), '#!/bin/sh\necho "$@"\n', { mode: 0o755 }); // echoes its argv
  return realpathSync(root);
}
const node = (sb: Sandbox) => (existsSync(join(sb.binDir, "node")) ? join(sb.binDir, "node") : join(sb.binDir, "bun"));

/** [entry, args] of each command, in skill order. */
const COMMANDS: [string, string][] = [
  ["cc-permission", "on"], ["cc-permission", "off"], ["cc-permission", "status"], // nomo-approvals (NOM-289)
  ["pair", ""], ["pair", "--show-code"], ["pair", "wait --timeout 60"], // nomo-pair
  ["reset", ""], ["status-cmd", "cursor"], ["unpair", ""],
  ["usage", "on"], ["usage", "off"], ["usage", "status"], // nomo-usage (NOM-337)
];

spec("BS-AG-155", "each installed skill command runs run.sh from the root, else the version-stable shim, else says to re-install", async (sb) => {
  const root = pluginRoot(sb);
  mkdirSync(sb.path("~/.cursor"));
  const inst = await sb.exec([node(sb), join(root, "scripts", "cursor-install.mjs")], { env: { CURSOR_CONFIG_DIR: sb.path("~/.cursor") } });
  expect(inst.exitCode).toBe(0);
  const lines = ["nomo-approvals", "nomo-pair", "nomo-reset", "nomo-status", "nomo-unpair", "nomo-usage"]
    .flatMap((n) => sb.file(`~/.cursor/skills/${n}/SKILL.md`).text.split("\n").filter((l) => l.startsWith("NOMOR=")));
  expect(lines).toHaveLength(COMMANDS.length);
  const runAll = () => Promise.all(lines.map((l) => sb.exec(["/bin/sh", "-c", l])));
  const joined = (...parts: string[]) => parts.filter(Boolean).join(" ") + "\n";

  // (a) the plugin root is there: its run.sh gets the bundle path and the args.
  for (const [i, r] of (await runAll()).entries()) {
    const [entry, args] = COMMANDS[i];
    expect([r.exitCode, r.stdout]).toEqual([0, joined(`${root}/dist/${entry}.mjs`, args)]);
  }

  // (b) the root is gone: the shim at $HOME/.config/cc-status gets `<entry> <args>`.
  rmSync(root, { recursive: true });
  sb.write("~/.config/cc-status/hook-shim.sh", '#!/bin/sh\necho "$@"\n', { mode: 0o755 });
  for (const [i, r] of (await runAll()).entries()) {
    const [entry, args] = COMMANDS[i];
    expect([r.exitCode, r.stdout]).toEqual([0, joined(entry, args)]);
  }

  // (c) neither.
  rmSync(sb.path("~/.config/cc-status/hook-shim.sh"));
  for (const r of await runAll()) {
    expect([r.exitCode, r.stdout]).toEqual([1, "Nomo could not find its installed files - re-run: bunx nomo-ai --cursor\n"]);
  }
});
