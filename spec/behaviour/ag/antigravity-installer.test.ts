// AG: Antigravity installer (`nomo setup antigravity-install`, engine/src/setup/antigravity.rs) — one "nomo" block in
// ~/.gemini/config/hooks.json plus the /nomo-* skills plugin, all inside the sandbox HOME.
import { expect } from "bun:test";
import { chmodSync, cpSync, lstatSync, mkdirSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, setupArgv, spec, type Sandbox } from "../../harness";

const MATCHER = "^(run_command|write_file|write_to_file|edit_file|replace_file_content|multi_replace_file_content)$";
const UNPAIRED_DONE = "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-pair.\n";
const PAIRED_DONE = "✅ Antigravity is connected to Nomo. Restart Antigravity, then type /nomo-status to check.\n";
const REMOVED = "✅ Nomo is removed from Antigravity. Restart Antigravity to finish. Your phone stays connected for your other coding apps.\n";
const NOTHING = "Nomo wasn't set up in Antigravity, so there was nothing to remove.\n";
const NOMO_CC_WARNING = "agy plugin uninstall nomo-cc";

/** A plugin copy (real path, as the engine resolves its own location) and Antigravity's config dir. */
function setup(sb: Sandbox, opts: { configDir?: boolean } = {}): string {
  if (opts.configDir !== false) mkdirSync(sb.path("~/.gemini/config"), { recursive: true });
  return realpathSync(sb.pluginCopy());
}
const install = (sb: Sandbox, root: string, ...args: string[]) => sb.exec(setupArgv(root, "antigravity-install", args));

/** The block AG-265 specifies for plugin root `root`. */
function nomoBlock(root: string) {
  const guarded = (script: string, args: string, fallback: string) => `[ -x '${script}' ] && exec '${script}'${args} || printf '%s\\n' '${fallback}'`;
  const hook = join(root, "scripts/antigravity-hook.sh");
  const handler = (event: string) => ({ type: "command", command: guarded(hook, ` ${event}`, "{}"), timeout: 10 });
  return {
    enabled: true,
    SessionStart: [handler("SessionStart")],
    PreInvocation: [handler("PreInvocation")],
    PostInvocation: [handler("PostInvocation")],
    Stop: [handler("Stop")],
    PostToolUse: [{ matcher: "*", hooks: [handler("PostToolUse")] }],
    PreToolUse: [{ matcher: MATCHER, hooks: [{ type: "command", command: guarded(join(root, "scripts/antigravity-approve.sh"), "", '{"decision":"allow"}'), timeout: 86400 }] }],
  };
}

spec("BS-AG-218", "install writes one exact 'nomo' block and the marked /nomo-* plugin, and says what to do next", { paired: false }, async (sb) => {
  const root = setup(sb);
  const r = await install(sb, root);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(UNPAIRED_DONE);
  expect(sb.file("~/.gemini/config/hooks.json").text).toBe(`${JSON.stringify({ nomo: nomoBlock(root) }, null, 2)}\n`);
  const dest = "~/.gemini/config/plugins/nomo";
  expect(sb.ls(dest)).toEqual([".installed-by-nomo", "assets", "plugin.json", "skills"]);
  // The logo agy 1.5.20+ asks for ("logo": "assets/icon.png", nomo #68) travels with the copy, byte for byte.
  expect(sb.ls(`${dest}/assets`)).toEqual(["icon.png"]);
  expect(Buffer.compare(readFileSync(sb.path(`${dest}/assets/icon.png`)), readFileSync(join(PLUGIN, "antigravity-plugin/assets/icon.png")))).toBe(0);
  expect(sb.file(`${dest}/plugin.json`).text).toBe(readFileSync(join(PLUGIN, "antigravity-plugin/plugin.json"), "utf8"));
  expect(sb.file(`${dest}/.installed-by-nomo`).text).toBe("Installed by Nomo (nomo setup antigravity-install). Remove with --uninstall.\n");
  expect(sb.ls(`${dest}/skills`)).toEqual(["nomo-approvals", "nomo-pair", "nomo-reset", "nomo-status", "nomo-unpair", "nomo-usage"]);
  for (const s of sb.ls(`${dest}/skills`)) {
    const text = sb.file(`${dest}/skills/${s}/SKILL.md`).text;
    expect([s, text.includes("{{nomo-command"), text.includes(`'${root}/scripts/run.sh'`)]).toEqual([s, false, true]);
  }
});

spec("BS-AG-219", "on a paired computer the closing line points at /nomo-status", { paired: false }, async (sb) => {
  const root = setup(sb);
  sb.write("config.json", { e2eKeyB64: "x" });
  const r = await install(sb, root);

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(PAIRED_DONE);
});

spec("BS-AG-220", "a second install leaves hooks.json untouched and says so under --verbose", { paired: false }, async (sb) => {
  const root = setup(sb);
  expect((await install(sb, root)).exitCode).toBe(0);
  const hooks = sb.path("~/.gemini/config/hooks.json");
  const before = { text: readFileSync(hooks, "utf8"), mtimeMs: statSync(hooks).mtimeMs };
  await Bun.sleep(20);
  const r = await install(sb, root, "--verbose");

  expect(r.exitCode).toBe(0);
  expect({ text: readFileSync(hooks, "utf8"), mtimeMs: statSync(hooks).mtimeMs }).toEqual(before);
  expect(r.stdout).toContain("(already up to date)");
  expect(r.stdout).toContain("antigravity-install: plugin ->");
});

spec("BS-AG-221", "foreign blocks survive install and uninstall; a stale nomo block is rewritten whole", { paired: false }, async (sb) => {
  const root = setup(sb);
  const foreign = { herdr: { enabled: true, Stop: [{ type: "command", command: "herdr stop", timeout: 5 }] }, other: { enabled: false } };
  sb.write("~/.gemini/config/hooks.json", { herdr: foreign.herdr, nomo: { enabled: true, Bogus: [1] }, other: foreign.other });
  sb.write("~/.gemini/config/plugins/someone-else/plugin.json", { name: "someone-else" });
  expect((await install(sb, root)).exitCode).toBe(0);
  const skill = "~/.gemini/config/plugins/nomo/skills/nomo-pair/SKILL.md";
  const before = sb.file(skill).text;
  expect((await install(sb, root)).exitCode).toBe(0); // a refresh leaves the same skill text
  expect(sb.file(skill).text).toBe(before);

  const doc = sb.file("~/.gemini/config/hooks.json").json();
  expect(Object.keys(doc)).toEqual(["herdr", "nomo", "other"]);
  expect(doc.herdr).toEqual(foreign.herdr);
  expect(doc.other).toEqual(foreign.other);
  expect(doc.nomo).toEqual(nomoBlock(root));

  const off = await install(sb, root, "--uninstall");
  expect([off.exitCode, off.stdout]).toEqual([0, REMOVED]);
  expect(sb.file("~/.gemini/config/hooks.json").json<any>()).toEqual(foreign);
  expect(sb.file("~/.gemini/config/plugins/nomo").exists).toBe(false);
  expect(sb.ls("~/.gemini/config/plugins")).toEqual(["someone-else"]);
  const again = await install(sb, root, "--uninstall");
  expect([again.exitCode, again.stdout]).toEqual([0, NOTHING]);
});

spec("BS-AG-222", "every refusal exits 1 with an antigravity-install: message and changes nothing", { paired: false }, async (sb) => {
  const good = setup(sb);
  const hooks = "~/.gemini/config/hooks.json";
  const refuse = async (what: string, root: string) => {
    const before = { hooks: sb.file(hooks).text, plugins: sb.ls("~/.gemini/config/plugins") };
    const r = await install(sb, root);
    expect([what, r.exitCode, r.stderr.startsWith("antigravity-install:")]).toEqual([what, 1, true]);
    expect([what, { hooks: sb.file(hooks).text, plugins: sb.ls("~/.gemini/config/plugins") }]).toEqual([what, before]);
    return r;
  };

  for (const text of ["{oops", "[1]"]) {
    sb.write(hooks, text);
    await refuse(`hooks.json ${text}`, good);
  }
  rmSync(sb.path(hooks));
  symlinkSync(sb.path("~/nowhere.json"), sb.path(hooks));
  await refuse("dangling symlink", good);
  rmSync(sb.path(hooks));
  mkdirSync(sb.path(hooks));
  await refuse("a directory", good);
  rmSync(sb.path(hooks), { recursive: true });

  for (const name of ["it's", "line\nbreak"]) {
    const odd = join(sb.root, name, "plugin");
    mkdirSync(join(sb.root, name), { recursive: true });
    cpSync(good, odd, { recursive: true });
    const r = await refuse(`root ${JSON.stringify(name)}`, odd);
    if (name.includes("\n")) expect(r.stderr).toContain("line break");
  }
  const noBundle = join(sb.root, "nobundle");
  cpSync(good, noBundle, { recursive: true });
  rmSync(join(noBundle, "dist/antigravity-approve.mjs"));
  expect((await refuse("missing bundle", noBundle)).stderr).toContain("run 'bun build.ts'");

  sb.write("~/.gemini/config/plugins/nomo/plugin.json", { name: "someone-else" });
  expect((await refuse("unmarked plugins/nomo", good)).stderr).toContain("was not installed by Nomo");
  expect((await install(sb, good, "--uninstall")).exitCode).toBe(0); // never removed either
  expect(sb.ls("~/.gemini/config/plugins/nomo")).toEqual(["plugin.json"]);
  rmSync(sb.path("~/.gemini/config/plugins"), { recursive: true });

  // A write that fails mid-way is reported, not thrown.
  sb.write(hooks, "{}");
  chmodSync(sb.path("~/.gemini/config"), 0o555);
  try {
    expect((await refuse("read-only config dir", good)).stderr).toStartWith("antigravity-install: could not finish — ");
  } finally {
    chmodSync(sb.path("~/.gemini/config"), 0o755);
  }

  rmSync(sb.path("~/.gemini"), { recursive: true });
  const r = await install(sb, good);
  expect(r.exitCode).toBe(1);
  expect(r.stderr).toStartWith("antigravity-install:");
  expect(r.stderr).toContain("open it once");
  expect(sb.file("~/.gemini").exists).toBe(false);
});

spec("BS-AG-223", "a symlinked hooks.json is written through: the link stays, the target keeps its mode", { paired: false }, async (sb) => {
  const root = setup(sb);
  const target = sb.write("~/dotfiles-hooks.json", "{}", { mode: 0o640 });
  symlinkSync(target, sb.path("~/.gemini/config/hooks.json"));
  expect((await install(sb, root)).exitCode).toBe(0);

  expect(lstatSync(sb.path("~/.gemini/config/hooks.json")).isSymbolicLink()).toBe(true);
  expect(sb.file(target).json<any>()).toEqual({ nomo: nomoBlock(root) });
  expect(sb.file(target).mode).toBe("0640");
});

spec("BS-AG-224", "after the checkout's scripts are deleted, every registered command still answers and exits 0", { paired: false }, async (sb) => {
  const root = setup(sb);
  expect((await install(sb, root)).exitCode).toBe(0);
  const block = sb.file("~/.gemini/config/hooks.json").json().nomo;
  rmSync(join(root, "scripts"), { recursive: true });

  const commands: [string, string][] = [
    ...["SessionStart", "PreInvocation", "PostInvocation", "Stop"].map((e) => [e, block[e][0].command] as [string, string]),
    ["PostToolUse", block.PostToolUse[0].hooks[0].command],
    ["PreToolUse", block.PreToolUse[0].hooks[0].command],
  ];
  for (const [event, command] of commands) {
    const r = await sb.exec(["/bin/sh", "-c", command], { stdin: "{}" });
    expect([event, r.exitCode, r.stdout]).toEqual([event, 0, event === "PreToolUse" ? '{"decision":"allow"}\n' : "{}\n"]);
  }
});

spec("BS-AG-225", "an imported Claude Code plugin (nomo-cc) gets one warning line and is never deleted", { paired: false }, async (sb) => {
  const root = setup(sb);
  const clean = await install(sb, root);
  expect(clean.stdout).not.toContain(NOMO_CC_WARNING);

  const byName = "~/.gemini/antigravity-cli/plugins/nomo-cc";
  sb.write(`${byName}/README`, "x");
  const r = await install(sb, root);
  expect(r.exitCode).toBe(0);
  expect(r.stdout.split("\n").filter((l) => l.endsWith(NOMO_CC_WARNING))).toHaveLength(1);
  expect(sb.file(byName).exists).toBe(true);
  rmSync(sb.path(byName), { recursive: true });

  const byManifest = "~/.gemini/antigravity/plugins/imported";
  sb.write(`${byManifest}/.claude-plugin/plugin.json`, { name: "nomo-cc" });
  const off = await install(sb, root, "--uninstall");
  expect(off.exitCode).toBe(0);
  expect(off.stdout).toContain(NOMO_CC_WARNING);
  expect(sb.file(byManifest).exists).toBe(true);
  rmSync(sb.path(byManifest), { recursive: true });

  // The other places and manifest spellings an import can take.
  for (const [dir, manifest] of [["~/.gemini/config/plugins/imported-x", ".claude-plugin/plugin.json"], ["~/.gemini/antigravity-cli/plugins/y", "plugin.json"]]) {
    sb.write(`${dir}/${manifest}`, { name: "nomo-cc" });
    const w = await install(sb, root);
    expect([dir, w.exitCode, w.stdout.includes(NOMO_CC_WARNING), sb.file(dir).exists]).toEqual([dir, 0, true, true]);
    rmSync(sb.path(dir), { recursive: true });
  }
});

spec("BS-AG-226", "an unknown argument is refused; -h prints the usage", { paired: false }, async (sb) => {
  const root = setup(sb);
  const bad = await install(sb, root, "--bogus");
  expect([bad.exitCode, bad.stderr, bad.stdout]).toEqual([1, "antigravity-install: unknown argument: --bogus\n", ""]);
  const help = await install(sb, root, "-h");
  expect([help.exitCode, help.stdout]).toEqual([0, "usage: nomo setup antigravity-install [--uninstall] [--verbose]\n"]);
  expect(sb.ls("~/.gemini/config")).toEqual([]);
});
