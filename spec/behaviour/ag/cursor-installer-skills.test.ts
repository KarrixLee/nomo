// AG: Installer: skills and main flow (plugin/scripts/cursor-install.mjs).
import { expect } from "bun:test";
import { copyFileSync, cpSync, existsSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

function pluginRoot(sb: Sandbox, name = "plugin"): string {
  const root = join(sb.root, name);
  mkdirSync(join(root, "scripts"), { recursive: true });
  mkdirSync(join(root, "dist"), { recursive: true });
  copyFileSync(join(PLUGIN, "scripts", "cursor-install.mjs"), join(root, "scripts", "cursor-install.mjs"));
  cpSync(join(PLUGIN, "cursor-skills"), join(root, "cursor-skills"), { recursive: true });
  writeFileSync(join(root, "dist", "cursor-status.mjs"), "// stub bundle\n");
  writeFileSync(join(root, "scripts", "run.sh"), '#!/bin/sh\necho "$@"\n', { mode: 0o755 });
  return realpathSync(root);
}
const node = (sb: Sandbox) => (existsSync(join(sb.binDir, "node")) ? join(sb.binDir, "node") : join(sb.binDir, "bun"));
const runInstaller = (sb: Sandbox, root: string, args: string[] = [], env: Record<string, string> = {}) =>
  sb.exec([node(sb), join(root, "scripts", "cursor-install.mjs"), ...args], { env: { CURSOR_CONFIG_DIR: env.CURSOR_CONFIG_DIR ?? sb.path("~/.cursor"), ...env } });

spec("BS-AG-147", "a same-named skill we did not write is refused before hooks.json is touched; --force overwrites it", async (sb) => {
  const root = pluginRoot(sb);
  const mine = sb.write("~/.cursor/skills/nomo-pair/SKILL.md", "mine\n", { mode: 0o644 });

  const r = await runInstaller(sb, root);
  expect([r.exitCode, r.stderr]).toEqual([1, expect.stringContaining("already exists and was not written by this script")]);
  expect(sb.file(mine).text).toBe("mine\n");
  expect(sb.file("~/.cursor/hooks.json").exists).toBe(false);

  expect((await runInstaller(sb, root, ["--force"])).exitCode).toBe(0);
  expect(sb.file(mine).text).toContain("nomo-cursor-install");
});

spec("BS-AG-154", "uninstall removes only the skills it wrote (keeping a folder with user files) and says what it did", async (sb) => {
  const root = pluginRoot(sb);
  const dir = sb.path("~/.cursor");
  mkdirSync(dir);
  await runInstaller(sb, root);
  sb.write("~/.cursor/skills/nomo-pair/extra.txt", "notes\n");
  sb.write("~/.cursor/skills/someone-elses/SKILL.md", "theirs\n");

  const r = await runInstaller(sb, root, ["--uninstall"]);
  expect([r.exitCode, r.stderr]).toEqual([0, ""]);
  expect(r.stdout).toBe([
    `cursor-install: hooks    -> removed Nomo's entries from ${dir}/hooks.json`,
    "cursor-install: skills   -> removed /nomo-approvals /nomo-pair /nomo-reset /nomo-status /nomo-unpair /nomo-usage",
    "cursor-install: pairing is untouched (it is shared with your other agents) — run /nomo-unpair there to drop it.",
    "",
  ].join("\n"));
  expect(sb.ls("~/.cursor/skills")).toEqual(["nomo-pair", "someone-elses"]);
  expect(sb.ls("~/.cursor/skills/nomo-pair")).toEqual(["extra.txt"]);
  expect(sb.file("~/.cursor/skills/someone-elses/SKILL.md").text).toBe("theirs\n");
  expect(sb.file("~/.cursor/hooks.json").json<object>()).toEqual({ version: 1, hooks: {} }); // version and hooks stay

  // Nothing to remove: no hooks.json, or a dangling link.
  for (const what of ["no hooks.json", "dangling link"]) {
    const empty = sb.path(`~/cursor-${what.replaceAll(" ", "-")}`);
    mkdirSync(empty);
    if (what === "dangling link") symlinkSync(join(empty, "gone.json"), join(empty, "hooks.json"));
    const un = await runInstaller(sb, root, ["--uninstall"], { CURSOR_CONFIG_DIR: empty });
    expect([what, un.exitCode, un.stdout.split("\n")[0]]).toEqual([what, 0, "cursor-install: hooks    -> no Nomo entries found"]);
  }
});
