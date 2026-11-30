// Which engine the suite drives, and the command line that starts an entry — exactly as a real hook does.
//
//   NOMO_ENGINE=ts   (default)  <plugin>/scripts/run.sh <plugin>/dist/<entry>.mjs [args]
//   NOMO_ENGINE=rust            <plugin>/scripts/run.sh <entry> [args]   (binary in <plugin>/bin/)
//
// THE M2 CONTRACT (plan §6.2): `nomo --entries` prints the entry names the binary implements, one per
// line. Under rust a case runs only when every entry it uses is listed (see `entriesUsed` in index.ts);
// otherwise it is skipped and its title says which entry is missing. No binary, or an empty list (the M0
// spike), skips everything with one notice. A case that still reaches an unlisted entry at run time
// fails loudly (declare it with `{ entries: [...] }`), never passes silently.
//
// Until run.sh learns entry names (M11) the launcher execs the binary directly; once run.sh mentions
// `bin/nomo-` it goes through run.sh like a real hook.

import { AsyncLocalStorage } from "node:async_hooks";
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

export type Engine = "ts" | "rust";
export const REPO = resolve(import.meta.dir, "../..");
export const PLUGIN = join(REPO, "plugin");

const raw = process.env.NOMO_ENGINE ?? "ts";
if (raw !== "ts" && raw !== "rust") throw new Error(`NOMO_ENGINE must be "ts" or "rust" (got "${raw}")`);
export const ENGINE: Engine = raw;

/** The platform binary run.sh will exec (plan §4.1). */
export function rustBinary(pluginRoot = PLUGIN): string {
  return process.platform === "darwin" ? join(pluginRoot, "bin", "nomo-darwin") : join(pluginRoot, "bin", `nomo-linux-${process.arch === "arm64" ? "aarch64" : "x86_64"}`);
}

let readiness: { entries: Set<string> | null; reason?: string } | undefined;
/** The entries the Rust binary implements, or null with the reason it cannot run yet. Probed once. */
export function rustReadiness(): { entries: Set<string> | null; reason?: string } {
  if (readiness) return readiness;
  const bin = rustBinary();
  if (!existsSync(bin)) return (readiness = { entries: null, reason: `${bin} is not built yet` });
  const out = spawnSync(bin, ["--entries"], { encoding: "utf8", timeout: 5000 });
  const names = out.status === 0 ? out.stdout.split("\n").map((s) => s.trim()).filter(Boolean) : [];
  names.push(...forcedEntries());
  return (readiness = names.length ? { entries: new Set(names) } : { entries: null, reason: `${bin} --entries lists no implemented entries yet` });
}

/** `NOMO_SPEC_FORCE_ENTRIES=cc-watchdog[,…]`: treat the named entries as implemented although
 *  `nomo --entries` does not list them yet. FOR A BUILDER'S LOCAL RUNS ONLY, while an entry is still being
 *  ported (M6-M8 share `cc-watchdog`, which joins `--entries` only once every case that uses it passes).
 *  Never set it for a gate run: a forced entry runs cases the binary has not been declared ready for. */
export function forcedEntries(): string[] {
  return (process.env.NOMO_SPEC_FORCE_ENTRIES ?? "").split(",").map((s) => s.trim()).filter((s) => (ENTRIES as readonly string[]).includes(s));
}

/** Every entry name the engines know (plan §3.1). */
export const ENTRIES = [
  "cc-status", "cc-permission", "codex-status", "codex-permission", "codex-notify", "cursor-status",
  "antigravity-status", "antigravity-approve", "devin-status", "devin-approve", "cc-watchdog",
  "pair", "unpair", "reset", "status-cmd", "opencode-update", "opencode-bridge",
] as const;

/** Under rust, the entries in `used` the binary does not implement yet ([] under ts). */
export function missingEntries(used: readonly string[]): string[] {
  if (ENGINE !== "rust") return [];
  const listed = rustReadiness().entries;
  return listed ? used.filter((e) => !listed.has(e)) : [...used];
}

/** Why the current engine cannot run cases at all (rust before M2), or undefined when it can. */
export function engineSkipReason(): string | undefined {
  return ENGINE === "rust" ? rustReadiness().reason : undefined;
}

/** The entries the running case actually starts (index.ts checks them against its declared/scanned set
 *  under ts, so a case that only works because TypeScript never asks fails before rust trips on it). */
export const startedEntries = new AsyncLocalStorage<Set<string>>();

/** The argv that starts `entry` through run.sh, for the selected engine. */
export function entryArgv(entry: string, args: string[] = [], pluginRoot = PLUGIN): string[] {
  startedEntries.getStore()?.add(entry);
  const runSh = join(pluginRoot, "scripts", "run.sh");
  if (ENGINE === "ts") return [runSh, join(pluginRoot, "dist", `${entry}.mjs`), ...args];
  const entries = rustReadiness().entries;
  if (entries && !entries.has(entry)) throw new Error(`NOMO_ENGINE=rust: the binary does not implement "${entry}" yet (not in \`nomo --entries\`); declare it in the case's { entries } so it is skipped instead`);
  const viaRunSh = readFileSync(runSh, "utf8").includes("bin/nomo-");
  return viaRunSh ? [runSh, entry, ...args] : [rustBinary(pluginRoot), entry, ...args];
}

/** The plugin version every engine must report (x-cc-version, pluginVersion, pidfile). */
export const PLUGIN_VERSION: string = JSON.parse(readFileSync(join(PLUGIN, ".claude-plugin", "plugin.json"), "utf8")).version;
