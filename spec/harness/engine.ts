// Which engine the suite drives, and the command line that starts an entry — exactly as a real hook does.
//
//   NOMO_ENGINE=ts   (default)  <plugin>/scripts/run.sh <plugin>/dist/<entry>.mjs [args]
//   NOMO_ENGINE=rust            <plugin>/scripts/run.sh <entry> [args]   (binary in <plugin>/bin/)
//
// Under rust, a case runs only once the binary exists and answers `nomo --entries` with the entry names it
// implements (one per line). Until then every case is skipped with one notice; afterwards a case that
// starts an entry the binary does not list fails with a clear message (a real gap, never a silent pass).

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
  return (readiness = names.length ? { entries: new Set(names) } : { entries: null, reason: `${bin} --entries lists no implemented entries yet` });
}

/** Why the current engine cannot run cases at all (rust before M2), or undefined when it can. */
export function engineSkipReason(): string | undefined {
  return ENGINE === "rust" ? rustReadiness().reason : undefined;
}

/** The argv that starts `entry` through run.sh, for the selected engine. */
export function entryArgv(entry: string, args: string[] = [], pluginRoot = PLUGIN): string[] {
  const runSh = join(pluginRoot, "scripts", "run.sh");
  if (ENGINE === "ts") return [runSh, join(pluginRoot, "dist", `${entry}.mjs`), ...args];
  const entries = rustReadiness().entries;
  if (entries && !entries.has(entry)) throw new Error(`NOMO_ENGINE=rust: the binary does not implement "${entry}" yet (not in \`nomo --entries\`)`);
  return [runSh, entry, ...args];
}

/** The plugin version every engine must report (x-cc-version, pluginVersion, pidfile). */
export const PLUGIN_VERSION: string = JSON.parse(readFileSync(join(PLUGIN, ".claude-plugin", "plugin.json"), "utf8")).version;
