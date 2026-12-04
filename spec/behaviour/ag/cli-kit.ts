// Shared setup for the installer cases (bin/nomo-ai.mjs, engine-independent: the installer stays JS
// after the rewrite but is part of the release gate). Not a test file; imported by cli-*.test.ts.
//
//   spec("BS-AG-41", "…", INSTALLER, async (sb) => {
//     const cli = installer(sb);              // once, first: clears the sandbox bin (see bareBin)
//     sb.fakeBin("claude");                   // fakes AFTER installer(sb)
//     const r = await cli.run(["--claude"]);  // NO_COLOR=1, PATH = sandbox bin + /usr/bin:/bin, stdin /dev/null
//     const t = await cli.pty(["--dry-run"], [["enter install", "\r"]]);   // a real terminal (sb.pty)
//   });

import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type PtyResult, type PtyStep, REPO, type RunOptions, type RunResult, type Sandbox } from "../../harness";

export type { PtyStep } from "../../harness";

export const NOMO_AI = join(REPO, "bin", "nomo-ai.mjs");
/** The installer's own version (package.json), what `--version` prints and the banner shows. */
export const INSTALLER_VERSION: string = JSON.parse(readFileSync(join(REPO, "package.json"), "utf8")).version;
/** The installer runs on node (how `npx nomo-ai` runs it); `process.execPath` launches its .mjs legs. */
export const NODE = Bun.which("node") ?? "/usr/bin/env";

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
    /** `node bin/nomo-ai.mjs <args>`, not a terminal (stdin /dev/null unless given, stdout piped). */
    run: (args: string[], opts: RunOptions & { argv0?: string } = {}): Promise<RunResult> =>
      sb.exec([NODE, opts.argv0 ?? NOMO_AI, ...args], { ...opts, env: env(opts.env) }),
    /** The installer on a real terminal (`sb.pty`), driven by `steps`. */
    pty: (args: string[], steps: PtyStep[] = [], opts: { env?: RunOptions["env"]; cols?: number; rows?: number; waitS?: number } = {}): Promise<PtyResult> =>
      sb.pty([NODE, NOMO_AI, ...args], steps, { ...opts, env: env(opts.env) }),
  };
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
