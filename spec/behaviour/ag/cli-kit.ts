// Shared setup for the installer cases (bin/nomo-ai.mjs, engine-independent: the installer stays JS
// after the rewrite but is part of the release gate). Not a test file; imported by cli-*.test.ts.
//
//   spec("BS-AG-41", "…", INSTALLER, async (sb) => {
//     const cli = installer(sb);              // once, first: clears the sandbox bin (see bareBin)
//     sb.fakeBin("claude");                   // fakes AFTER installer(sb)
//     const r = await cli.run(["--claude"]);  // NO_COLOR=1, PATH = sandbox bin + /usr/bin:/bin, stdin /dev/null
//     const t = await cli.pty(["--dry-run"], [["enter install", "\r"]]);   // a real terminal (expect)
//   });

import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { REPO, type RunOptions, type RunResult, type Sandbox } from "../../harness";

export const NOMO_AI = join(REPO, "bin", "nomo-ai.mjs");
/** The installer's own version (package.json), what `--version` prints and the banner shows. */
export const INSTALLER_VERSION: string = JSON.parse(readFileSync(join(REPO, "package.json"), "utf8")).version;
/** The installer runs on node (how `npx nomo-ai` runs it); `process.execPath` launches its .mjs legs. */
export const NODE = Bun.which("node") ?? "/usr/bin/env";

/** Sandbox options for an installer case: nothing paired, no shim stamp (the stamp would point the
 *  installer's commands at this checkout's real plugin). */
export const INSTALLER = { paired: false, installShim: false } as const;

/** The harness bin holds symlinks to the REAL bun and node: `sb.fakeBin("bun")` over one would write
 *  through into the real runtime. Remove them (and the stock fake codex/osascript) so PATH holds only
 *  what the case adds, and put a refusing `git` first (the real /usr/bin/git would reach github.com).
 *  The sandbox's empty ~/.codex goes too: to the installer it means "Codex is here". */
function bareBin(sb: Sandbox): void {
  for (const n of ["bun", "node", "codex", "osascript"]) rmSync(join(sb.binDir, n), { force: true });
  rmSync(sb.codexHome, { recursive: true, force: true });
  sb.fakeBin("git", "echo 'fake git: not scripted in this case' >&2; exit 1");
}

export interface PtyResult { exitCode: number | null; out: string; run: RunResult }
/** A pty step: wait until `want` appears (exact text; "" = no wait), then send `keys`. `keys` may also be
 *  "@sleep <ms>", "@kill <SIG>" (to the installer), "@cols <n>" (resize: the kernel sends SIGWINCH),
 *  "@stty" (print `<<stty:…>>` with the terminal's current settings), or "" (send nothing).
 *  Keep `want` short and ASCII where you can: macOS expect 5.45 dies (SIGBUS) on some long -exact patterns
 *  holding multi-byte characters (the picker's whole hint line is one). */
export type PtyStep = [want: string, keys: string];

// expect(1) holds the pty: argv = timeout rows cols nsteps want1 keys1 … -- cmd…
const PTY_EXP = `
set timeout [lindex $argv 0]
set stty_init "rows [lindex $argv 1] columns [lindex $argv 2]"
set n [lindex $argv 3]
set steps [lrange $argv 4 [expr {3 + 2*$n}]]
set cmd [lrange $argv [expr {5 + 2*$n}] end]
log_user 1
spawn -noecho {*}$cmd
set tty $spawn_out(slave,name)
foreach {want keys} $steps {
  if {$want ne ""} {
    expect {
      -exact $want {}
      timeout { puts "\\n<<pty: timed out waiting for: $want>>"; exit 98 }
      eof { puts "\\n<<pty: the program exited before: $want>>"; catch wait r; exit 97 }
    }
  }
  if {[string match "@sleep *" $keys]} { after [lindex $keys 1]
  } elseif {[string match "@kill *" $keys]} { exec kill -[lindex $keys 1] [exp_pid]
  } elseif {[string match "@cols *" $keys]} { exec stty columns [lindex $keys 1] < $tty
  } elseif {$keys eq "@stty"} { puts "<<stty:[exec stty -a < $tty]>>"
  } elseif {$keys ne ""} { send -- $keys }
}
expect { eof {} timeout { puts "\\n<<pty: still running at the end>>"; exit 96 } }
set r [wait]
exit [lindex $r 3]
`;

export function installer(sb: Sandbox) {
  bareBin(sb);
  const env = (extra?: RunOptions["env"]) => ({ NO_COLOR: "1", PATH: `${sb.binDir}:/usr/bin:/bin`, ...extra });
  return {
    /** `node bin/nomo-ai.mjs <args>`, not a terminal (stdin /dev/null unless given, stdout piped). */
    run: (args: string[], opts: RunOptions & { argv0?: string } = {}): Promise<RunResult> =>
      sb.exec([NODE, opts.argv0 ?? NOMO_AI, ...args], { ...opts, env: env(opts.env) }),
    /** The installer on a real terminal (stdin and stdout a pty of `cols`×`rows`), driven by `steps`.
     *  `out` is everything the terminal showed (\\r\\n line ends, ANSI kept). */
    pty: async (args: string[], steps: PtyStep[] = [], opts: { env?: RunOptions["env"]; cols?: number; rows?: number; waitS?: number } = {}): Promise<PtyResult> => {
      const script = join(sb.root, "tmp", "pty.exp");
      writeFileSync(script, PTY_EXP);
      const argv = ["/usr/bin/expect", "-f", script, String(opts.waitS ?? 15), String(opts.rows ?? 50), String(opts.cols ?? 160), String(steps.length), ...steps.flat(), "--", NODE, NOMO_AI, ...args];
      const run = await sb.exec(argv, { env: env(opts.env), timeoutMs: ((opts.waitS ?? 15) + 10) * 1000 });
      return { exitCode: run.exitCode, out: run.stdout, run };
    },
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
