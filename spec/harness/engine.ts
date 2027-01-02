// The engine the suite drives, and the command line that starts an entry — exactly as a real hook does:
//
//   <plugin>/scripts/run.sh <entry> [args]   (run.sh execs <plugin>/bin/nomo-<platform>, built by tools/dev-bin.sh)
//
// The TypeScript engine was deleted in the M13 switch-over (plan §8), so the Rust engine is the only one.
// `NOMO_ENGINE` may still be set to `rust` (the gate's spelling); any other value is refused.
//
// THE M2 CONTRACT (plan §6.2): `nomo --entries` prints the entry names the binary implements, one per line.
// A case runs only when every entry it uses is listed (see `entriesUsed` in index.ts); otherwise it is
// skipped and its title says which entry is missing. No binary skips everything with one notice. A case
// that still reaches an unlisted entry at run time fails loudly (declare it with `{ entries: [...] }`).

import { spawnSync } from "node:child_process";
import { chmodSync, constants, copyFileSync, existsSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { basename, join, resolve } from "node:path";

export const REPO = resolve(import.meta.dir, "../..");
export const PLUGIN = join(REPO, "plugin");

const raw = process.env.NOMO_ENGINE;
if (raw !== undefined && raw !== "" && raw !== "rust") {
  throw new Error(`NOMO_ENGINE="${raw}": the TypeScript engine is gone since the M13 switch-over; the suite runs the Rust engine only (leave NOMO_ENGINE unset, or "rust")`);
}

/** The platform binary run.sh will exec (plan §4.1). Windows: the file the release builds (NOM-320); run.sh has
 *  no Windows pick yet, so the suite starts it directly there (see entryArgv). */
export function rustBinary(pluginRoot = PLUGIN): string {
  if (process.platform === "win32") return join(pluginRoot, "bin", "nomo-windows-x86_64.exe");
  return process.platform === "darwin" ? join(pluginRoot, "bin", "nomo-darwin") : join(pluginRoot, "bin", `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`);
}

let readiness: { entries: Set<string> | null; reason?: string } | undefined;
/** The entries the binary implements, or null with the reason it cannot run. Probed once. */
export function rustReadiness(): { entries: Set<string> | null; reason?: string } {
  if (readiness) return readiness;
  const bin = rustBinary();
  if (!existsSync(bin)) return (readiness = { entries: null, reason: `${bin} is not built (run tools/dev-bin.sh)` });
  // NOM-389: the sandbox steers the engine with test seams (the fake relay, no browser, its own install folders),
  // which a release build ignores: it would pair with api.nomo.gg, open a browser and install outside the
  // sandbox. A release binary (release/* commits them to plugin/bin) is refused, not run. Probed once, here.
  const dev = spawnSync(bin, ["--dev-build"], { timeout: 5000 });
  if (dev.status !== 0) {
    throw new Error(`${bin} is not a developer's build (\`--dev-build\` exited ${dev.status ?? dev.signal}): run tools/dev-bin.sh first; a release engine ignores the suite's test seams (NOM-389)`);
  }
  const out = spawnSync(bin, ["--entries"], { encoding: "utf8", timeout: 5000 });
  const names = out.status === 0 ? out.stdout.split("\n").map((s) => s.trim()).filter(Boolean) : [];
  return (readiness = names.length ? { entries: new Set(names) } : { entries: null, reason: `${bin} --entries lists no entries` });
}

/** Every entry name the engine knows (plan §3.1). */
export const ENTRIES = [
  "cc-status", "cc-permission", "codex-status", "codex-permission", "codex-notify", "cursor-status", "cursor-approve",
  "antigravity-status", "antigravity-approve", "devin-status", "devin-approve", "muse-status", "muse-ask", "muse-approve", "cc-watchdog",
  "pair", "unpair", "reset", "status-cmd", "opencode-update", "opencode-bridge", "setup", "usage",
] as const;

/** The entries in `used` the binary does not implement. */
export function missingEntries(used: readonly string[]): string[] {
  const listed = rustReadiness().entries;
  return listed ? used.filter((e) => !listed.has(e)) : [...used];
}

/** Why no case can run (no binary), or undefined when they can. */
export function engineSkipReason(): string | undefined {
  return rustReadiness().reason;
}

/** The argv that starts `entry` through run.sh. On Windows the binary itself: the plugin launcher picks no
 *  Windows binary yet (a later slice), so a case that is about run.sh is listed in spec/windows-skip.txt. */
export function entryArgv(entry: string, args: string[] = [], pluginRoot = PLUGIN): string[] {
  const entries = rustReadiness().entries;
  if (entries && !entries.has(entry)) throw new Error(`the binary does not implement "${entry}" (not in \`nomo --entries\`); declare it in the case's { entries } so it is skipped instead`);
  if (process.platform === "win32") return [rustBinary(pluginRoot), entry, ...args];
  return [join(pluginRoot, "scripts", "run.sh"), entry, ...args];
}

/** The argv of `nomo setup <leg> [args]` for the plugin folder `pluginRoot` (NOM-340). The engine takes its plugin
 *  root from its own canonical location (`<root>/bin/<binary>`), so the developer's build is COPIED (a symlink
 *  would resolve back to plugin/) into `<pluginRoot>/bin/` under its own name, unless a same-size one is there. */
export function setupArgv(pluginRoot: string, leg: string, args: string[] = []): string[] {
  const entries = rustReadiness().entries;
  if (entries && !entries.has("setup")) throw new Error(`the binary does not implement "setup" (not in \`nomo --entries\`)`);
  const src = rustBinary();
  const dest = join(pluginRoot, "bin", basename(src));
  if (resolve(dest) !== resolve(src) && !(existsSync(dest) && statSync(dest).size === statSync(src).size)) {
    mkdirSync(join(pluginRoot, "bin"), { recursive: true });
    copyFileSync(src, dest, constants.COPYFILE_FICLONE); // a clone where the file system has them
    chmodSync(dest, 0o755);
  }
  return [dest, "setup", leg, ...args];
}

/** The plugin version the engine must report (x-cc-version, pluginVersion, pidfile). */
export const PLUGIN_VERSION: string = JSON.parse(readFileSync(join(PLUGIN, ".claude-plugin", "plugin.json"), "utf8")).version;
/** The `x-cc-os` tag the engine must send (NOM-318): Rust's `std::env::consts` OS-ARCH for this machine. */
const RUST_OS: Record<string, string> = { darwin: "macos", win32: "windows" };
const RUST_ARCH: Record<string, string> = { arm64: "aarch64", x64: "x86_64" };
/** The bootstrap as the engine names it when no package manager says which (`NOMO_AI`, engine/src/commands/mod.rs). */
export const NOMO_AI = process.platform === "win32" ? "npx nomo-ai" : "bunx nomo-ai";
/** How status and reset name a terminal command (`terminal_command`, engine/src/commands/mod.rs) for an installer
 *  `record` in `short-command`: "1" `nomo`, "0" `bunx nomo-ai`, else both. Windows has no short command and always
 *  names `npx nomo-ai`. */
export function terminalCommand(cmd: string, record?: string): string {
  if (process.platform === "win32") return `${NOMO_AI} ${cmd}`;
  return record === "1" ? `nomo ${cmd}` : record === "0" ? `bunx nomo-ai ${cmd}` : `nomo ${cmd} (or bunx nomo-ai ${cmd})`;
}
export const OS_TAG = `${RUST_OS[process.platform] ?? process.platform}-${RUST_ARCH[process.arch] ?? process.arch}`;

/** One hook of Claude Code's plugin/hooks/hooks.json: exec form since NOM-333, `command` + `args`. */
export interface ClaudeHook { type: string; command: string; args: string[]; timeout?: number }
/** The hook Claude Code runs for `event`. */
export function claudeHook(event: string): ClaudeHook {
  const doc = JSON.parse(readFileSync(join(PLUGIN, "hooks", "hooks.json"), "utf8")) as { hooks: Record<string, { hooks: ClaudeHook[] }[]> };
  return doc.hooks[event]![0]!.hooks[0]!;
}
/** The argv Claude Code spawns for `event` under the plugin root `root` (verified on Claude Code 2.1.341): exec
 *  form, `${CLAUDE_PLUGIN_ROOT}` substituted into `command` and every `args` element as plain text, no shell.
 *  `<root>/bin/nomo-hook` is the sh launcher on macOS and Linux; Windows completes the name with .exe, the engine
 *  (bin/nomo-hook.exe, which tools/dev-bin.sh copies there). Pass CLAUDE_PLUGIN_ROOT in the env too, as Claude
 *  Code exports it. */
export function claudeHookArgv(event: string, root: string): string[] {
  const { command, args } = claudeHook(event);
  return [command, ...args].map((a) => a.replaceAll("${CLAUDE_PLUGIN_ROOT}", root));
}
