// AG: Devin installer: hook definitions (plugin/scripts/devin-install.mjs) — exactly what lands in
// ~/.config/devin/config.json, and the native plugin's repo-root hooks.json.
import { expect } from "bun:test";
import { cpSync, readFileSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, REPO, spec } from "../../harness";
import type { Sandbox } from "../../harness";

/** A plugin checkout the installer can run from: the real script and skills, stub bundles. */
function checkout(sb: Sandbox, dir = "nomo/plugin"): { root: string; install: (...args: string[]) => ReturnType<Sandbox["exec"]> } {
  const at = join(sb.root, dir);
  cpSync(join(PLUGIN, "scripts/devin-install.mjs"), join(at, "scripts/devin-install.mjs"));
  cpSync(join(PLUGIN, "devin-skills"), join(at, "devin-skills"), { recursive: true });
  sb.write(join(at, "scripts/run.sh"), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  for (const b of ["devin-status", "devin-approve"]) sb.write(join(at, `dist/${b}.mjs`), "", { mode: 0o644 });
  const root = realpathSync(at); // node reports the script's resolved path (TMPDIR /var is a symlink on macOS)
  return { root, install: (...args) => sb.exec([join(sb.binDir, "node"), join(root, "scripts/devin-install.mjs"), ...args]) };
}
/** The platform pick every hook line starts with (plan 4.1, NOM-245). */
const PICK = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";
/** devinHooks(root), spelled out: the engine binary first (the approval keeps its shell, no exec), then
 *  2.5.4's command byte for byte. */
function devinHooks(root: string) {
  const bin = `'${root}/bin/'"$NOMOB"`;
  const ok = `[ -x ${bin} ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt ${bin} ] && `; // NOM-250
  const S = { type: "command", command: `${PICK}${ok}exec ${bin} devin-status; '${root}/scripts/run.sh' '${root}/dist/devin-status.mjs'`, timeout: 10 };
  const A = { type: "command", command: `${PICK}${ok}{ ${bin} devin-approve; exit 0; }; '${root}/scripts/run.sh' '${root}/dist/devin-approve.mjs'; exit 0`, timeout: 86400 };
  return {
    UserPromptSubmit: [{ hooks: [S] }], PreToolUse: [{ matcher: "^ask_user_question$", hooks: [A] }], PostToolUse: [{ hooks: [S] }],
    Stop: [{ hooks: [S] }], SessionEnd: [{ hooks: [S] }], PermissionRequest: [{ hooks: [A] }],
  };
}
const CONFIG = "~/.config/devin/config.json";

spec("BS-AG-269", "a fresh install writes exactly Nomo's hooks (2-space JSON, 0600 in a 0700 dir), the approval command ending in `; exit 0`", async (sb) => {
  const { root, install } = checkout(sb);
  const r = await install();

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toContain("restart devin");
  const file = sb.file(CONFIG);
  expect(file.text).toBe(`${JSON.stringify({ hooks: devinHooks(root) }, null, 2)}\n`);
  expect(file.mode).toBe("0600");
  expect(sb.file("~/.config/devin").mode).toBe("0700");
  const hooks = file.json<any>().hooks;
  expect(hooks.PermissionRequest[0].hooks[0]).toEqual(devinHooks(root).PermissionRequest[0]!.hooks[0]);
  expect(hooks.PermissionRequest[0].hooks[0].command).toEndWith(`'${root}/scripts/run.sh' '${root}/dist/devin-approve.mjs'; exit 0`);
  expect(hooks.PreToolUse[0]).toEqual({ matcher: "^ask_user_question$", hooks: hooks.PermissionRequest[0].hooks });
});

spec("BS-AG-270", "install keeps the user's keys, order, mode and foreign hooks; uninstall gives the seed back; a mixed entry is never ours", async (sb) => {
  const { root, install } = checkout(sb);
  const ours = `'${root}/scripts/run.sh' '${root}/dist/devin-status.mjs'`;
  const seed = {
    version: 1, devin: { org_id: "org_1" }, shell: "zsh",
    hooks: {
      PreToolUse: [{ matcher: "^exec$", hooks: [{ type: "command", command: "./guard.sh" }] }],
      PostCompaction: [{ hooks: [{ type: "command", command: "./compact.sh" }] }],
      Stop: [{ hooks: [{ type: "command", command: ours }, { type: "command", command: "./x.sh" }] }],
    },
    theme_mode: "dark",
  };
  sb.write(CONFIG, JSON.stringify(seed, null, 2), { mode: 0o644 });
  expect((await install()).exitCode).toBe(0);

  const doc = sb.file(CONFIG).json<any>();
  expect(Object.keys(doc)).toEqual(["version", "devin", "shell", "hooks", "theme_mode"]);
  expect(doc.hooks.PreToolUse).toEqual([seed.hooks.PreToolUse[0], devinHooks(root).PreToolUse[0]]);
  expect(doc.hooks.PostCompaction).toEqual(seed.hooks.PostCompaction);
  expect(doc.hooks.Stop).toEqual([seed.hooks.Stop[0], devinHooks(root).Stop[0]]); // the mixed entry is foreign
  expect(sb.file(CONFIG).mode).toBe("0644");

  expect((await install("--uninstall")).exitCode).toBe(0);
  expect(sb.file(CONFIG).json<object>()).toEqual(seed);
});

spec("BS-AG-281", "the native plugin: root hooks.json runs the bundles through --via=devin-plugin, and the manifest is local-only with no hooks key", async () => {
  // The engine binary first (NOM-245), then 2.5.4's clause byte for byte (`-f` + /bin/sh: no exec bit needed).
  const r = 'R="${DEVIN_PLUGIN_ROOT:-${PLUGIN_ROOT:-}}"; ';
  const at = '[ -n "$R" ] && [ -f "$R/plugin/scripts/run.sh" ] && ';
  const bin = '[ -n "$R" ] && [ -x "$R/plugin/bin/$NOMOB" ] && [ "$HOME/.config/cc-status/engine-ok$R/plugin/bin/$NOMOB" -nt "$R/plugin/bin/$NOMOB" ] && '; // NOM-250
  const S = { type: "command", command: `${r}${PICK}${bin}exec "$R/plugin/bin/$NOMOB" devin-status --via=devin-plugin; ${at}exec /bin/sh "$R/plugin/scripts/run.sh" "$R/plugin/dist/devin-status.mjs" --via=devin-plugin; exit 0`, timeout: 10 };
  const A = { type: "command", command: `${r}${PICK}${bin}{ "$R/plugin/bin/$NOMOB" devin-approve --via=devin-plugin; exit 0; }; ${at}/bin/sh "$R/plugin/scripts/run.sh" "$R/plugin/dist/devin-approve.mjs" --via=devin-plugin; exit 0`, timeout: 86400 };
  expect(JSON.parse(readFileSync(join(REPO, "hooks.json"), "utf8"))).toEqual({
    UserPromptSubmit: [{ hooks: [S] }], PreToolUse: [{ matcher: "^ask_user_question$", hooks: [A] }], PostToolUse: [{ hooks: [S] }],
    Stop: [{ hooks: [S] }], SessionEnd: [{ hooks: [S] }], PermissionRequest: [{ hooks: [A] }],
  });

  const manifest = JSON.parse(readFileSync(join(REPO, ".devin-plugin/plugin.json"), "utf8"));
  expect(manifest).toMatchObject({ name: "nomo", version: PLUGIN_VERSION, platforms: ["local"], skills: "plugin/devin-skills", logo: "plugin/assets/icon.png" });
  expect(manifest).not.toHaveProperty("hooks");
});
