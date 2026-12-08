// AG: Installer: arguments, paths, preflight (plugin/scripts/cursor-install.mjs). Kept JS, run with node.
import { expect } from "bun:test";
import { copyFileSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

const EVENTS = ["sessionStart", "beforeSubmitPrompt", "postToolUse", "postToolUseFailure", "afterShellExecution", "afterFileEdit", "stop", "sessionEnd"];
const SKILLS = ["nomo-approvals", "nomo-pair", "nomo-reset", "nomo-status", "nomo-unpair", "nomo-usage"];
const MARK = "\n\n<!-- nomo-cursor-install -->\n";

/** A plugin root with the installer, the skills, a stub bundle and run.sh — real path (node resolves it). */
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
const install = (sb: Sandbox, root: string, args: string[] = [], env: Record<string, string> = {}) =>
  sb.exec([node(sb), join(root, "scripts", "cursor-install.mjs"), ...args], { env: { CURSOR_CONFIG_DIR: sb.path("~/.cursor"), ...env } });

spec("BS-AG-151", "--help prints the usage and writes nothing; an unknown argument is named on stderr, exit 1", async (sb) => {
  const root = pluginRoot(sb);
  mkdirSync(sb.path("~/.cursor"));
  const help = await install(sb, root, ["--help"]);
  expect([help.exitCode, help.stdout, help.stderr]).toEqual([0, "usage: cursor-install.mjs [--uninstall] [--force] [--approvals on|off]\n", ""]);
  const bogus = await install(sb, root, ["--bogus"]);
  expect([bogus.exitCode, bogus.stdout, bogus.stderr]).toEqual([1, "", "cursor-install: unknown argument: --bogus\n"]);
  expect(sb.ls("~/.cursor")).toEqual([]);
});

spec("BS-AG-139", "a fresh install writes hooks.json (8 events, our command, 2-space JSON) and the four /nomo-* skills", async (sb) => {
  const root = pluginRoot(sb);
  const dir = sb.path("~/.cursor");
  mkdirSync(dir);
  const r = await install(sb, root);

  expect([r.exitCode, r.stderr]).toEqual([0, ""]);
  const command = `if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; [ -x '${root}/bin/'"$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt '${root}/bin/'"$NOMOB" ] && exec '${root}/bin/'"$NOMOB" cursor-status; '${root}/scripts/run.sh' '${root}/dist/cursor-status.mjs'`;
  const doc = { version: 1, hooks: Object.fromEntries(EVENTS.map((e) => [e, [{ command, timeout: 10 }]])) };
  expect(sb.file(join(dir, "hooks.json")).text).toBe(`${JSON.stringify(doc, null, 2)}\n`);

  expect(readdirSync(join(dir, "skills")).sort()).toEqual(SKILLS); // nomo-approvals pauses the shared switch (NOM-289)
  for (const name of SKILLS) {
    const text = sb.file(join(dir, "skills", name, "SKILL.md")).text;
    const source = readFileSync(join(root, "cursor-skills", name, "SKILL.md"), "utf8");
    expect(text).toBe(source.replaceAll("__NOMO_ROOT__", () => root).trimEnd() + MARK);
    expect(text).toMatch(new RegExp(`^---\\nname: ${name}\\n[\\s\\S]*?disable-model-invocation: true\\n---`));
    expect(text).toContain(`NOMOR="${root}"`);
    expect(text).not.toContain("__NOMO_ROOT__");
  }
  expect(r.stdout).toBe([
    `cursor-install: hooks    -> ${dir}/hooks.json`,
    `cursor-install:             8 events run ${root}/dist/cursor-status.mjs`,
    "cursor-install: skills   -> /nomo-approvals /nomo-pair /nomo-reset /nomo-status /nomo-unpair /nomo-usage",
    `cursor-install:             in ${dir}/skills/`,
    "cursor-install: restart Cursor (and any open cursor-agent) so it re-reads hooks.json.",
    "cursor-install: then run /nomo-status — or /nomo-pair if this computer has never been paired.",
    "",
  ].join("\n"));
});

spec("BS-AG-149", "a plugin path that is not shell-safe is refused before anything is written", async (sb) => {
  const dir = sb.path("~/.cursor");
  mkdirSync(dir);
  for (const name of ["plug$(touch pwned)", "plug`touch pwned`", 'plug"q', "plug$&", "plug'q"]) {
    const r = await install(sb, pluginRoot(sb, name));
    expect([name, r.exitCode, r.stderr]).toEqual([name, 1, expect.stringContaining("cannot be written safely")]);
  }
  expect(sb.ls(dir)).toEqual([]);
  for (const where of [sb.home, sb.root, join(sb.root, "tmp")]) expect(existsSync(join(where, "pwned"))).toBe(false);
});

spec("BS-AG-150", "each missing piece is a named refusal and nothing is written", async (sb) => {
  const dir = sb.path("~/.cursor");
  const cases: [string, (root: string) => void, string][] = [
    ["no cursor dir", () => rmSync(dir, { recursive: true, force: true }), "does not exist"],
    ["no bundle", (root) => rmSync(join(root, "dist", "cursor-status.mjs")), "bun build.ts"],
    ["no run.sh", (root) => rmSync(join(root, "scripts", "run.sh")), "does not look like a nomo plugin directory"],
    ["no skills", (root) => { rmSync(join(root, "cursor-skills"), { recursive: true }); mkdirSync(join(root, "cursor-skills")); }, "no skills found"],
  ];
  for (const [what, breakIt, message] of cases) {
    mkdirSync(dir, { recursive: true });
    const root = pluginRoot(sb, what.replaceAll(" ", "-"));
    breakIt(root);
    const r = await install(sb, root);
    expect([what, r.exitCode, r.stderr]).toEqual([what, 1, expect.stringContaining(message)]);
    expect([what, sb.ls(dir)]).toEqual([what, []]);
  }
});
