// Shared setup for the installer cases: `nomo setup` (engine/src/setup/, NOM-340; bin/nomo-ai.mjs until 2.5.7,
// now only a bootstrap that downloads the engine and runs `nomo setup "$@"`). Black box: the cases run this
// checkout's engine as `<plugin>/bin/nomo-<platform> setup <args>`. Not a test file; imported by cli-*.test.ts.
//
//   spec("BS-AG-41", "…", INSTALLER, async (sb) => {
//     const cli = installer(sb);              // once, first: clears the sandbox bin (see bareBin)
//     sb.fakeBin("claude");                   // fakes AFTER installer(sb)
//     const r = await cli.run(["--claude"]);  // NO_COLOR=1, PATH = sandbox bin + /usr/bin:/bin, stdin /dev/null
//     const t = await cli.pty(["--dry-run"], [["enter install", "\r"]]);   // a real terminal (sb.pty)
//   });
//
// The engine finds its plugin folder from its own path, so a ~/.nomo checkout whose legs must really run holds a
// copy of it (pluginCopy / pluginCopySh); fakeEngine stands in where the real one would reach github.com.

import { copyFileSync, cpSync, mkdirSync, rmSync } from "node:fs";
import { basename, join } from "node:path";
import { PLUGIN, PLUGIN_VERSION, type PtyResult, type PtyStep, type RunOptions, type RunResult, rustBinary, type Sandbox } from "../../harness";

export type { PtyStep } from "../../harness";

/** The version `--version` prints and the banner shows: the engine's own (the plugin's). */
export const INSTALLER_VERSION: string = PLUGIN_VERSION;
/** The engine file's name on this computer (`nomo-darwin`, `nomo-linux-…`). */
export const ENGINE = basename(rustBinary());

/** Sandbox options for an installer case: nothing paired, no shim stamp (the stamp would point the
 *  installer's commands at this checkout's real plugin). */
export const INSTALLER = { paired: false, installShim: false } as const;

/** PATH holds only what the case adds: the sandbox's runtimes and stock fakes go, and `git` refuses every
 *  call (the installer must neither reach github.com nor run local git the case did not script). */
function bareBin(sb: Sandbox): void {
  for (const n of ["bun", "node", "codex", "osascript"]) rmSync(join(sb.binDir, n), { force: true });
  sb.fakeBin("git", "echo 'fake git: not scripted in this case' >&2; exit 1");
}

export function installer(sb: Sandbox) {
  bareBin(sb);
  const env = (extra?: RunOptions["env"]) => ({ NO_COLOR: "1", PATH: `${sb.binDir}:/usr/bin:/bin`, ...extra });
  return {
    /** `nomo setup <args>`, not a terminal (stdin /dev/null unless given, stdout piped). `argv0`: the name the
     *  npm bootstrap was run by (`nomo` or `nomo-ai`), which it hands on as NOMO_AI_INVOKED. */
    run: (args: string[], opts: RunOptions & { argv0?: "nomo" | "nomo-ai" } = {}): Promise<RunResult> => {
      const { argv0, ...rest } = opts;
      return sb.exec([rustBinary(), "setup", ...args], { ...rest, env: env({ ...(argv0 ? { NOMO_AI_INVOKED: argv0 } : {}), ...opts.env }) });
    },
    /** The installer on a real terminal (`sb.pty`), driven by `steps`. */
    pty: (args: string[], steps: PtyStep[] = [], opts: { env?: RunOptions["env"]; cols?: number; rows?: number; waitS?: number } = {}): Promise<PtyResult> =>
      sb.pty([rustBinary(), "setup", ...args], steps, { ...opts, env: env(opts.env) }),
  };
}

/** The command line a checkout leg runs: `~/.nomo/plugin/bin/<engine> setup <leg>` (`<agent>-install.mjs` on
 *  node, or `opencode-install.sh`, before 2.5.7). */
export const legLine = (sb: Sandbox, leg: string): string => `${sb.home}/.nomo/plugin/bin/${ENGINE} setup ${leg}`;

/** A real plugin folder at `root` (absolute, e.g. `~/.nomo/plugin`): this checkout's plugin/ with this build's
 *  engine as `bin/<engine>`, what a ~/.nomo checkout must hold for its legs to run (`<engine> setup
 *  <agent>-install`, whose engine must list `setup` in `--entries`). Returns `root`. */
export function pluginCopy(root: string): string {
  cpSync(PLUGIN, root, { recursive: true, filter: (src) => src !== join(PLUGIN, "bin") });
  mkdirSync(join(root, "bin"), { recursive: true });
  copyFileSync(rustBinary(), join(root, "bin", ENGINE));
  return root;
}

/** The shell lines that do what pluginCopy does, into `<dir>/plugin` (`dir` a shell word, e.g. `"$d"`): for a
 *  fake `git clone` that leaves a real checkout behind. */
export const pluginCopySh = (dir: string): string =>
  `mkdir -p ${dir}/plugin/bin && for f in '${PLUGIN}'/* '${PLUGIN}'/.claude-plugin; do [ "$f" = '${join(PLUGIN, "bin")}' ] || cp -R "$f" ${dir}/plugin/; done && cp '${rustBinary()}' ${dir}/plugin/bin/${ENGINE}`;

/** A stand-in engine at `<root>/bin/<engine>` (`root` absolute): `--entries` lists `setup` and `opencode-update`;
 *  any other call appends its argv and (resolved) cwd to `<root>/engine.log`, then runs `body` (default exit 0). */
export function fakeEngine(sb: Sandbox, root: string, body = "exit 0"): { calls: () => { argv: string[]; cwd: string }[] } {
  const log = join(root, "engine.log");
  sb.write(join(root, "bin", ENGINE),
    `#!/bin/sh\n[ "$1" = --entries ] && { echo setup; echo opencode-update; exit 0; }\nprintf '%s|%s\\n' "$*" "$(pwd -P)" >> '${log}'\n${body}\n`, { mode: 0o755 });
  return {
    calls: () => sb.file(log).text.split("\n").filter(Boolean).map((l) => {
      const [args = "", cwd = ""] = l.split("|");
      return { argv: args.split(" ").filter(Boolean), cwd };
    }),
  };
}

/** The npm package `nomo-ai` (this run's version unless given) installed at `<sb.root>/pkg-<version>`: its bin
 *  `bin/nomo-ai.mjs` beside a package.json named nomo-ai, the file a global `nomo` resolves to. Returns the bin. */
export function npmPackage(sb: Sandbox, version = INSTALLER_VERSION): string {
  const dir = join(sb.root, `pkg-${version}`);
  sb.write(join(dir, "package.json"), { name: "nomo-ai", version });
  sb.write(join(dir, "bin", "nomo-ai.mjs"), "#!/usr/bin/env node\n", { mode: 0o755 });
  return join(dir, "bin", "nomo-ai.mjs");
}

/** A fake installed plugin copy at `root` (absolute): `dist/<entry>.mjs` for each entry and a run.sh that
 *  appends `<entry> <args>` to `<root>/calls.log`, prints `from-<entry>`, then runs `body` (default exit 0). */
export function fakeCopy(sb: Sandbox, root: string, opts: { entries?: string[]; body?: string; version?: string } = {}): { root: string; calls: () => string } {
  for (const e of opts.entries ?? ["pair", "reset", "status-cmd", "unpair"]) sb.write(join(root, "dist", `${e}.mjs`), "");
  if (opts.version) sb.write(join(root, ".claude-plugin", "plugin.json"), { name: "nomo-cc", version: opts.version });
  sb.write(join(root, "scripts", "run.sh"),
    `#!/bin/sh\ne=$(basename "$1" .mjs); shift; echo "$e $*" >> '${join(root, "calls.log")}'; echo "from-$e"\n${opts.body ?? "exit 0"}\n`, { mode: 0o755 });
  return { root, calls: () => sb.file(join(root, "calls.log")).text };
}

/** The shell lines a fake host CLI runs to leave a fake plugin copy behind (see fakeCopy). */
export function fakeCopySh(root: string): string {
  const log = join(root, "calls.log");
  return `mkdir -p '${root}/scripts' '${root}/dist' && : > '${root}/dist/pair.mjs' && ` +
    `printf '#!/bin/sh\\ne=$(basename "$1" .mjs); shift; echo "$e $*" >> "%s"\\n' '${log}' > '${root}/scripts/run.sh' && chmod +x '${root}/scripts/run.sh'`;
}

/** Visible text of terminal output: ANSI sequences removed, \\r\\n → \\n. */
export const plain = (s: string): string => s.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "").replace(/\r\n/g, "\n");
