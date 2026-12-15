// Shared setup for the launch cases (run.sh, hook-shim.sh, manifests, commands). Not a test file.
//
// A stand-in root holds the REAL plugin/scripts/run.sh and hook-shim.sh next to stand-in bundles: a
// bundle prints (and appends to `<sandbox>/ran.log`) one JSON line `{bundle, args, stdin}`, so a case can
// tell which version dir ran, with which argv and stdin, even when it ran in the background.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { basename } from "node:path";
import { PLUGIN, REPO, rustBinary, type Sandbox } from "../../harness";

export const RUN_SH = join(PLUGIN, "scripts", "run.sh");
export const HOOK_SHIM = join(PLUGIN, "scripts", "hook-shim.sh");
/** Claude Code's hook launcher on macOS and Linux (NOM-333), shipped as bin/nomo-hook. */
export const LAUNCHER = join(REPO, "engine", "nomo-hook.sh");
/** NOMO_SHIM_REV from run.sh (the stamp's first field). */
export const SHIM_REV = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(RUN_SH, "utf8"))![1]!;

export interface Ran { bundle: string; args: string[]; stdin: string }

const standinBundle = (log: string) => `import { appendFileSync, readFileSync } from "node:fs";
let stdin = ""; try { stdin = readFileSync(0, "utf8"); } catch {}
const line = JSON.stringify({ bundle: process.argv[1], args: process.argv.slice(2), stdin }) + "\\n";
appendFileSync(${JSON.stringify(log)}, line);
process.stdout.write(line);
`;

/** A plugin root at `dir` (absolute or `~/…`): real run.sh (+ hook-shim.sh unless `shim: false`) and a
 *  stand-in `dist/<entry>.mjs` per entry. Returns the absolute root. */
export function standinRoot(sb: Sandbox, dir: string, entries: string[] = ["cc-status"], opts: { shim?: boolean; binary?: boolean } = {}): string {
  const root = sb.path(dir);
  sb.write(join(root, "scripts", "run.sh"), readFileSync(RUN_SH), { mode: 0o755 });
  if (opts.shim !== false) sb.write(join(root, "scripts", "hook-shim.sh"), readFileSync(HOOK_SHIM), { mode: 0o755 });
  for (const e of entries) sb.write(join(root, "dist", `${e}.mjs`), standinBundle(join(sb.root, "ran.log")), { mode: 0o644 });
  // The engine layout (plan 4.1): a stand-in bin/nomo-<platform> that hands its entry to that entry's
  // stand-in bundle (on bun), so every launch path (hook line, shim, run.sh) that reaches the binary records
  // the same {bundle, args, stdin} line. `binary: false` makes an old-layout (2.5.4-or-older) root: only such
  // a root can lack an entry, since a binary serves every entry.
  if (opts.binary !== false) {
    // It answers what run.sh asks first (NOM-250): --version before anything execs it, --dev-build before
    // its upkeep installs the shim (a release build).
    sb.write(join(root, "bin", basename(rustBinary(root))), `#!/bin/sh\n[ "$1" = --version ] && { echo 2.5.5; exit 0; }\n[ "$1" = --dev-build ] && exit 1\ne=$1; shift\nexec bun "\${0%/bin/*}/dist/$e.mjs" "$@"\n`, { mode: 0o755 });
  }
  return root;
}

/** Every stand-in bundle run so far, in order. */
export function ran(sb: Sandbox): Ran[] {
  return sb.file(join(sb.root, "ran.log")).text.split("\n").filter(Boolean).map((l) => JSON.parse(l) as Ran);
}

/** A recording executable at `<sandbox>/<dir>/<name>` (never in the harness bin, whose bun/node are
 *  symlinks to the real runtimes). It appends its argv (and cwd) to a log, then runs `body`. */
export function recorder(sb: Sandbox, dir: string, name: string, body = "exit 0"): { path: string; dir: string; calls: () => { argv: string[]; cwd: string }[] } {
  const d = join(sb.root, dir);
  const log = join(d, `${name}.calls`);
  const path = sb.write(join(d, name),
    `#!/bin/sh\n{ printf '%s' "$(pwd)"; for a in "$@"; do printf '\\037%s' "$a"; done; printf '\\n'; } >> '${log}'\n${body}\n`, { mode: 0o755 });
  return {
    path, dir: d,
    calls: () => sb.file(log).text.split("\n").filter(Boolean).map((l) => { const [cwd, ...argv] = l.split("\x1f"); return { cwd: cwd!, argv }; }),
  };
}

/** Run a host manifest/command string the way the host does (`/bin/sh -c`). */
export function shell(sb: Sandbox, command: string, opts: Parameters<Sandbox["exec"]>[1] = {}) {
  return sb.exec(["/bin/sh", "-c", command], opts);
}

/** A plugin root at `dir` (absolute or `~/…`) that holds only Claude Code's launcher, bin/nomo-hook: its engine
 *  and run.sh are gone. Since NOM-333 that is how a stale root reaches our code at all: Claude Code spawns the
 *  launcher itself (exec form), so a root deleted whole fails to start in Claude Code and runs nothing of ours.
 *  Returns the absolute root. */
export function launcherOnly(sb: Sandbox, dir: string): string {
  const root = sb.path(dir);
  sb.write(join(root, "bin", "nomo-hook"), readFileSync(LAUNCHER), { mode: 0o755 });
  return root;
}
