// sandbox() — one throwaway machine per case (plan §6.2): a temp HOME with the state dir under it, a
// paired config.json with a fixed test key pointing at a fresh fake relay, a PATH with fake `codex` and
// `osascript` in front, and a ledger of every process it started (all killed in close()).
//
// Nothing here reads or writes the developer's real ~/.config/cc-status, plugins, or relay: the env given
// to every process is built from scratch, not inherited.

import { spawnSync } from "node:child_process";
import { chmodSync, closeSync, copyFileSync, cpSync, existsSync, linkSync, watch, mkdirSync, mkdtempSync, openSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join } from "node:path";
import { b64url, fromHex } from "./crypto";
import { entryArgv, PLUGIN, PLUGIN_VERSION, REPO, rustBinary } from "./engine";
import { FakePhone } from "./phone";
import { helpersOf, killHelpersOf, registerSandbox } from "./helpers";
import { FakeRelay } from "./relay";
import { newSpawner, type Spawner, writeStdinFrame } from "./spawner";

const WINDOWS = process.platform === "win32";

/** The fake Codex app-server's script (spec/harness/fake-codex.ts). */
export interface CodexScript {
  connections?: string[];
  loaded?: string[][];
  errors?: Record<string, { code: number; message: string }>;
  delays?: Record<string, number>;
}

export type Env = Record<string, string | undefined>;

/** The fixed test pairing. Key and id are the `lan` vector's (spec/fixtures/cc-e2e-test-vectors.json), so
 *  K_lan in a case equals `lan.lanKeyHex`. */
export const TEST_PAIRING = {
  pairingId: "0123456789abcdef0123456789abcdef",
  pcSecret: "test-pc-secret-0000000000000000",
  e2eKeyHex: "256a40ccc3cbb4c7338d5fe2bfbf7ae2f021d46a71a99c0d9a935f48e9a6fe22",
  machineName: "Test Mac",
} as const;

export interface SandboxOptions {
  /** Write a completed config.json for the test pairing (default true). */
  paired?: boolean;
  /** config.json `machineName` (default "Test Mac"); null leaves it out (the engine then uses the hostname). */
  machineName?: string | null;
  /** Let hooks spawn the real helper (default false: NOMO_SKIP_WATCHDOG=1, so no detached process escapes). */
  helper?: boolean;
  /** Extra environment for every process this sandbox starts. `undefined` removes a variable. */
  env?: Env;
  /** Pre-install `hook-shim.sh` + its stamp the way run.sh's upkeep would (default true), so a case sees
   *  only what the engine writes. Launch cases pass false to watch run.sh install it. */
  installShim?: boolean;
}

export interface RunOptions {
  /** Hook input: an object is sent as JSON, a string as-is. Omitted → stdin is /dev/null. */
  stdin?: unknown;
  /** Leave stdin open after writing (`proc.stdin` stays writable). */
  keepStdinOpen?: boolean;
  /** The harness's own test only (spec/harness/stdin-fifo.test.ts): with keepStdinOpen, the process that
   *  feeds the fifo to the child starts this much later, to prove nothing written before then is lost. */
  feedDelayMs?: number;
  args?: string[];
  env?: Env;
  cwd?: string;
  /** Kill the process (SIGKILL) after this long. Default 15 s. */
  timeoutMs?: number;
  /** Run from another plugin root (see `pluginCopy`). */
  pluginRoot?: string;
  /** The command line(s) of the process(es) that launch the entry, outermost first, as `ps -o args=`
   *  will show them (e.g. "claude -p --output-format stream-json"). The entry becomes their child, so
   *  guards that read the parent chain see exactly these, then `spec-sandbox`, then launchd. Without it
   *  the entry's parent is `spec-sandbox`, which lives until the sandbox closes (a live "agent" pid).
   *  `Proc.pid` is always the entry's own. */
  parentArgv?: string | string[];
  /** "closed": stdout is a pipe whose reader is already gone (a write gets EPIPE). Default: captured. */
  stdout?: "closed";
}

export interface RunResult {
  label: string;
  argv: string[];
  pid: number;
  /** Its parent: the innermost `parentArgv` process, or `spec-sandbox` (= `sb.parentPid`) without one. */
  ppid: number;
  /** The `parentArgv` processes' pids, outermost first ([] without `parentArgv`). */
  parentPids: number[];
  exitCode: number | null;
  signal: string | null;
  stdout: string;
  stderr: string;
  ms: number;
  timedOut: boolean;
  stdin?: string;
}

export interface Proc {
  pid: number;
  /** Its parent: the innermost `parentArgv` process, or `spec-sandbox` (= `sb.parentPid`) without one. */
  ppid: number;
  /** The `parentArgv` processes' pids, outermost first ([] without `parentArgv`). */
  parentPids: number[];
  /** Settles when the process exits (never rejects). */
  done: Promise<RunResult>;
  kill(signal?: NodeJS.Signals | number): void;
  stdin?: { write(s: string): void; end(): void };
}

/** A pty step (`sb.pty`): wait until `want` appears (exact text; "" = no wait), then send `keys`. `keys` may
 *  also be "@sleep <ms>", "@kill <SIG>" (to the program), "@cols <n>" (resize: the kernel sends SIGWINCH),
 *  "@stty" (print `<<stty:…>>` with the terminal's current settings), or "" (send nothing). */
export type PtyStep = [want: string, keys: string];
export interface PtyResult { exitCode: number | null; out: string; run: RunResult }

/** A process that lives until you kill it (or the sandbox closes). */
export interface LiveProcess { pid: number; kill(signal?: NodeJS.Signals): Promise<void> }

export interface FileView {
  path: string;
  exists: boolean;
  /** "" when missing. */
  text: string;
  /** "0600"-style permission bits, or null when missing. */
  mode: string | null;
  size: number;
  /** Parsed JSON; throws a readable error naming the file. */
  json<T = any>(): T;
}

export class Sandbox {
  readonly root: string;
  readonly home: string;
  readonly ccDir: string;
  readonly codexHome: string;
  readonly binDir: string;
  /** The fixed install folders' stand-in (NOMO_TEST_INSTALL_DIRS): not created until a case plants a program. */
  readonly installBin: string;
  readonly relay: FakeRelay;
  readonly phone: FakePhone;
  readonly pairing: { url: string; pairingId: string; pcSecret: string; e2eKeyB64: string; machineName?: string };
  readonly runs: RunResult[] = [];
  /** When each finished process was recorded (helper.start's grace for a claim seen only by the watch). */
  private readonly exitedAt = new Map<number, number>();
  private exitedFor(pid: number): number {
    const at = this.exitedAt.get(pid);
    return at === undefined ? 0 : Date.now() - at;
  }
  /** Everything this sandbox started; close() kills what is still alive. */
  private procs = new Set<{ pid: number; exited: Promise<unknown>; kill(sig?: NodeJS.Signals | number): void }>();
  private baseEnv: Env;
  /** The sandbox's process parent (see spawner.ts) and where its per-process files go. */
  private spawner: Spawner;
  /** Put in front of every stand-in's command line (NOMO_TEST_PROC_TAG): the sandbox's helpers see the
   *  stand-in as its argv says, a real helper on this Mac sees argv[0] = the tag and ignores it. */
  private get procTag(): string { return `nomo-spec:${this.spawner.pid}`; }
  private procDir: string;
  private seq = 0;
  /** Started and not yet exited, for the report. */
  private running = new Map<number, { label: string; argv: string[] }>();
  private sleeper?: number;
  private helperProc?: Proc;

  private constructor(readonly opts: SandboxOptions) {
    // Under /tmp, not $TMPDIR (/var/folders/…/T on macOS): unix socket paths are capped at 104 bytes, and
    // Codex's control socket under $CODEX_HOME must fit (plain /tmp keeps it at ~80).
    // Windows (NOM-320): the user's temp folder, which lies inside the profile, as the state folder must
    // (README "State folder guard"); no unix socket path to keep short there.
    this.root = mkdtempSync(WINDOWS ? join(tmpdir(), "nomo-spec-") : "/tmp/nomo-spec-");
    registerSandbox(this.root);
    this.home = join(this.root, "home");
    this.ccDir = join(this.home, ".config", "cc-status");
    this.codexHome = join(this.home, ".codex"); // not created: an existing ~/.codex means "Codex is installed"
    this.binDir = join(this.root, "bin");
    this.installBin = join(this.root, "install-bin");
    this.procDir = join(this.root, "procs");
    for (const d of [join(this.ccDir, "sessions"), this.binDir, join(this.root, "tmp"), this.procDir]) mkdirSync(d, { recursive: true });
    chmodSync(this.ccDir, 0o700);
    this.spawner = newSpawner(this.procDir);
    this.relay = new FakeRelay();
    const key = fromHex(TEST_PAIRING.e2eKeyHex);
    this.pairing = {
      url: this.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, e2eKeyB64: b64url(key),
      ...(opts.machineName === null ? {} : { machineName: opts.machineName ?? TEST_PAIRING.machineName }),
    };
    this.phone = new FakePhone(key, TEST_PAIRING.pairingId, this.relay, this.ccDir);

    // Runtimes the launcher may pick, and fakes for tools the engine must never run for real here:
    // `codex` (the helper starts `codex app-server daemon`), `osascript` (focus-terminal), and a `git` that
    // runs the real one for local work but refuses anything that would reach a remote.
    // (Windows: bun.exe and node.exe sit outside the sandbox, on PATH after its bin; see windowsRuntime.)
    if (!WINDOWS) {
      const node = Bun.which("node");
      symlinkSync(process.execPath, join(this.binDir, "bun"));
      if (node) symlinkSync(node, join(this.binDir, "node"));
    }
    this.fakeBin("codex", "exit 1");
    this.fakeBin("osascript");
    this.fakeBin("git", GIT_GUARD);

    this.baseEnv = {
      HOME: this.home,
      USER: process.env.USER,
      PATH: WINDOWS ? windowsPath(this.binDir) : `${this.binDir}:/usr/bin:/bin:/usr/sbin:/sbin`,
      ...(WINDOWS ? windowsEnv(this.root, this.home) : {}),
      SHELL: "/bin/sh",
      TMPDIR: join(this.root, "tmp"),
      LANG: "en_US.UTF-8",
      TZ: "UTC",
      NOMO_CC_DIR: this.ccDir,
      CODEX_HOME: this.codexHome,
      XDG_CONFIG_HOME: join(this.home, ".config"),
      XDG_DATA_HOME: join(this.home, ".local", "share"),
      NOMO_WORKER_URL: this.relay.url,
      NOMO_NO_OPEN: "1",
      CLAUDE_CODE_ENTRYPOINT: "cli",
      NOMO_TEST_PROC_TAG: this.procTag,
      // A missing absolute path: no case ever finds the developer's real agy (in /opt/homebrew/bin or
      // /usr/local/bin, which the usage collector also searches). A case that wants an agy names its own.
      NOMO_AGY_BIN: join(this.root, "no-agy"),
      // The same for Muse Code's `muse`, which the usage collector also runs.
      NOMO_MUSE_BIN: join(this.root, "no-muse"),
      // Replaces the fixed install folders every program lookup searches after PATH (/opt/homebrew/bin,
      // /usr/local/bin; engine/src/base/program.rs, NOM-341) with a sandbox folder, empty unless a case plants a
      // program there: no case ever finds or runs the developer's or the runner's own codex, claude or git.
      NOMO_TEST_INSTALL_DIRS: this.installBin,
      // Stands in for /Applications where `nomo setup` looks for Nomo.app on a Mac (engine/src/setup/macos_app.rs,
      // NOM-341): no case ever reads or replaces the developer's own app. Not created until a case plants one.
      NOMO_TEST_SYSTEM_APPS: join(this.root, "Applications"),
      ...(opts.helper ? {} : { NOMO_SKIP_WATCHDOG: "1" }),
      ...opts.env,
    };
  }

  static async create(opts: SandboxOptions = {}): Promise<Sandbox> {
    const sb = new Sandbox(opts);
    await sb.relay.addPairing(TEST_PAIRING.pairingId, TEST_PAIRING.pcSecret);
    if (opts.paired !== false) sb.write("config.json", sb.pairing);
    // Windows: no shell shim exists there until the Claude Code hook path does (NOM-333); the engine removes a
    // leftover one (hook/shim_upkeep.rs), so none is pre-installed.
    if (opts.installShim !== false && !WINDOWS) {
      const rev = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(PLUGIN, "scripts", "run.sh"), "utf8"))![1];
      sb.write("hook-shim.sh", readFileSync(join(PLUGIN, "scripts", "hook-shim.sh")), { mode: 0o700 });
      sb.write("hook-shim.stamp", `${rev} ${PLUGIN}\n`);
    }
    // The repo engine has run on this machine before, as on any machine after its first hook: run.sh has
    // seen it answer --version (NOM-250). A case's own launches then write only what the case is about;
    // the stamp itself is BS-NEW-250's subject, on a plugin copy of its own.
    sb.proveEngine(PLUGIN);
    return sb;
  }

  // ── processes ────────────────────────────────────────────────────────────────────────────────
  /** The parent of every process started without `parentArgv`: the sandbox's `spec-sandbox` process, alive
   *  until close. A hook's `process.ppid`, so the pid a Claude record stores. */
  get parentPid(): number { return this.spawner.pid; }

  // Every process a case starts is a child of this sandbox's `spec-sandbox` process (spawner.ts), never of
  // the test runner: a guard walking the parent chain sees only what the case put there. Stand-ins
  // (liveProcess(argv), tty) carry the sandbox's NOMO_TEST_PROC_TAG in front of their command line: the
  // engine's process-table scans in this sandbox see exactly them (tag removed) and nothing else on the Mac,
  // and a real helper never mistakes a fake `codex` TUI for a real one.

  /** Run an engine entry through run.sh, like a real hook, and wait for it to exit. */
  run(entry: string, opts: RunOptions = {}): Promise<RunResult> {
    return this.start(entry, opts).done;
  }
  /** Start an engine entry without waiting (holds, the helper). */
  start(entry: string, opts: RunOptions = {}): Proc {
    return this.spawn(entry, entryArgv(entry, opts.args ?? [], opts.pluginRoot ?? PLUGIN), opts);
  }
  /** Run any command line in the sandbox env (run.sh, hook-shim.sh, node <dist>…). */
  exec(argv: string[], opts: RunOptions = {}): Promise<RunResult> {
    return this.startExec(argv, opts).done;
  }
  /** `exec` without waiting. */
  startExec(argv: string[], opts: RunOptions = {}): Proc {
    return this.spawn(argv.map((a) => a.split("/").pop()).join(" "), argv, opts);
  }

  private spawn(label: string, argv: string[], opts: RunOptions): Proc {
    const stdinText = opts.stdin === undefined ? undefined : typeof opts.stdin === "string" ? opts.stdin : JSON.stringify(opts.stdin);
    const env = Object.fromEntries(Object.entries({ ...this.baseEnv, ...opts.env }).filter(([, v]) => v !== undefined)) as Record<string, string>;
    const f = join(this.procDir, String(++this.seq));
    let stdin: string | null = null;
    let stdinFd: number | undefined;
    if (opts.keepStdinOpen && !WINDOWS) { // Windows: the spawner refuses a stdin kept open
      const mk = spawnSync("/usr/bin/mkfifo", [(stdin = `${f}.in`)]);
      if (mk.status !== 0) throw new Error(`mkfifo ${stdin}: ${mk.stderr}`);
      stdinFd = openSync(stdin, "r+"); // read-write: opens at once, and holds what is written until the feeder reads it
      if (stdinText !== undefined) writeStdinFrame(stdinFd, stdinText);
    } else if (stdinText !== undefined) {
      writeFileSync((stdin = `${f}.in`), stdinText);
    }
    const t0 = performance.now();
    const { pid, ppid, parents: parentPids } = this.spawner.spawn({
      argv, env, cwd: opts.cwd ?? this.home, stdin, stdinFifo: !!opts.keepStdinOpen, feedDelayMs: opts.feedDelayMs, stdout: opts.stdout === "closed" ? "closed" : `${f}.out`, stderr: `${f}.err`,
      parents: opts.parentArgv === undefined ? [] : [opts.parentArgv].flat(), pidfile: `${f}.pid`, status: `${f}.status`,
    }, `${f}.json`);
    const closeStdin = () => { if (stdinFd !== undefined) try { closeSync(stdinFd); } catch { /* closed */ } stdinFd = undefined; };
    // The child sees EOF on the end frame, not on the fifo's close (NOM-344: macOS can lose that wakeup).
    const endStdin = () => { if (stdinFd !== undefined) writeStdinFrame(stdinFd, null); closeStdin(); };
    this.running.set(pid, { label, argv });
    let timedOut = false;
    const kill = (sig: NodeJS.Signals | number = "SIGTERM") => { try { process.kill(pid, sig); } catch { /* gone */ } };
    const timer = setTimeout(() => { timedOut = true; kill("SIGKILL"); }, opts.timeoutMs ?? 15_000);
    const done = (async () => {
      const status = await this.spawner.waitStatus(`${f}.status`);
      clearTimeout(timer);
      closeStdin();
      this.running.delete(pid);
      const read = (p: string) => (existsSync(p) ? readFileSync(p, "utf8") : "");
      const r: RunResult = {
        label, argv, pid, ppid, parentPids, exitCode: status.exitCode, signal: status.signal, stdout: read(`${f}.out`), stderr: read(`${f}.err`),
        ms: Math.round(performance.now() - t0), timedOut, ...(stdinText !== undefined ? { stdin: stdinText } : {}),
      };
      this.runs.push(r);
      this.exitedAt.set(r.pid, Date.now());
      return r;
    })();
    const tracked = { pid, exited: done, kill };
    this.procs.add(tracked);
    void done.then(() => this.procs.delete(tracked));
    return {
      pid, ppid, parentPids, done, kill,
      ...(opts.keepStdinOpen ? { stdin: { write: (s: string) => { writeStdinFrame(stdinFd!, s); }, end: endStdin } } : {}),
    };
  }

  /** A pid that stays alive until the sandbox closes (a `sleep`). Cached: every call returns the same one. */
  livePid(): number {
    return (this.sleeper ??= this.liveProcess().pid);
  }
  /** A fresh live process you may kill; returns a handle. With `argv`, the engine in this sandbox sees its
   *  command line as exactly that (e.g. "/opt/bin/codex" for discovery, "bun /x/cc-watchdog.mjs" for a
   *  stand-in helper); `ps` itself shows it behind the sandbox's tag (see procTag). `parents`: the
   *  command lines above it, outermost first (default none: its parent is `spec-sandbox`). */
  liveProcess(argv?: string, opts: { parents?: string[]; cwd?: string } = {}): LiveProcess {
    if (WINDOWS && argv !== undefined) throw new Error(`liveProcess("${argv}"): a stand-in's command line needs perl's $0 rewrite; not on Windows (spec/windows-skip.txt)`);
    const cmd = argv === undefined ? (WINDOWS ? [join(process.env.SystemRoot ?? "C:\\Windows", "System32", "PING.EXE"), "-n", "3601", "127.0.0.1"] : ["/bin/sleep", "3600"]) : ["/usr/bin/env", "-i", "/usr/bin/perl", "-e", "$0 = shift; sleep 3600", `${this.procTag} ${argv}`];
    if (opts.cwd) mkdirSync(opts.cwd, { recursive: true });
    const p = this.spawn(argv ?? "sleep", cmd, { parentArgv: opts.parents, cwd: opts.cwd, timeoutMs: 3_600_000 });
    return { pid: p.pid, kill: async (signal = "SIGKILL") => { p.kill(signal); await p.done; } };
  }
  /** A live process with a REAL controlling terminal (a pty) whose command line is `argv` (behind the tag, as
   *  for liveProcess), started in
   *  `cwd` — what discovery sees for an interactive TUI (`ps -axo pid=,tty=,args=`, the cwd via the kernel).
   *  No fake `ps`/`lsof` needed, so the same case works for the Rust engine (plan D2). The pty is script(1)'s,
   *  so its parent is `script`; `parents` go above that, outermost first. */
  async tty(argv: string, opts: { cwd?: string; parents?: string[] } = {}): Promise<LiveProcess & { tty: string }> {
    const cwd = opts.cwd ?? this.home;
    mkdirSync(cwd, { recursive: true });
    const leafPid = join(this.procDir, `tty-${++this.seq}.pid`);
    const leaf = ["/usr/bin/env", "-i", "/usr/bin/perl", "-e", 'open(F, ">", shift) or die; print F $$; close F; $0 = shift; sleep 3600', leafPid, `${this.procTag} ${argv}`];
    const script = process.platform === "darwin"
      ? ["/usr/bin/script", "-q", "/dev/null", ...leaf]
      : ["/usr/bin/script", "-qfec", leaf.map(shq).join(" "), "/dev/null"]; // util-linux takes one shell command
    const p = this.spawn(`tty ${argv}`, script, { cwd, parentArgv: opts.parents, timeoutMs: 3_600_000 });
    const pid = Number(await this.waitFor(() => this.file(leafPid).text.trim(), { what: `"${argv}" to start under script(1)`, timeoutMs: 5000, unless: () => !this.running.has(p.pid) }));
    const tty = await this.waitFor(() => {
      const t = spawnSync("/bin/ps", ["-o", "tty=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim();
      return t && t !== "??" && t !== "?" ? t : null;
    }, { what: `a controlling tty for "${argv}"`, timeoutMs: 5000 });
    return { pid, tty, kill: async (signal = "SIGKILL") => { try { process.kill(pid, signal); } catch { /* gone */ } await p.done; } };
  }

  /** `argv` on a real terminal (stdin and stdout a pty of `cols`×`rows`, default 160×50) driven by expect(1):
   *  each step waits for its `want` text, then sends its keys (see PtyStep). `out` is everything the terminal
   *  showed (\r\n line ends, ANSI kept). Needs /usr/bin/expect (macOS has it; a Linux runner must install
   *  it). Keep `want` short and ASCII where you can: macOS expect 5.45 dies (SIGBUS) on some long -exact
   *  patterns holding multi-byte characters. */
  async pty(argv: string[], steps: PtyStep[] = [], opts: { env?: Env; cols?: number; rows?: number; waitS?: number } = {}): Promise<PtyResult> {
    const script = join(this.root, "tmp", "pty.exp");
    writeFileSync(script, PTY_EXP);
    const waitS = opts.waitS ?? 15;
    const run = await this.exec(["/usr/bin/expect", "-f", script, String(waitS), String(opts.rows ?? 50), String(opts.cols ?? 160), String(steps.length), ...steps.flat(), "--", ...argv],
      { env: opts.env, timeoutMs: (waitS + 10) * 1000 });
    return { exitCode: run.exitCode, out: run.stdout.replace(PTY_EXIT, ""), run };
  }

  /** A pid that has exited and been reaped. */
  async deadPid(): Promise<number> {
    const p = Bun.spawn(WINDOWS ? [join(process.env.SystemRoot ?? "C:\\Windows", "System32", "cmd.exe"), "/d", "/c", "exit"] : ["/usr/bin/true"]);
    await p.exited;
    return p.pid;
  }

  // ── the helper (cc-watchdog) ───────────────────────────────────────────────────────────────
  readonly helper = {
    /** Start the helper in the background. Resolves once it holds the pidfile — or once it has exited after
     *  claiming it: a helper with nothing to do (a teardown at its first sweep) can write watchdog.pid and
     *  remove it again in ~20 ms, faster than any poll. Its claim is still seen: the pidfile is written
     *  atomically through `watchdog.pid.<pid>.<n>.tmp` (both engines), and a watch on the state dir, armed
     *  before the spawn, records that name even when the file is long gone. A helper that exits without
     *  ever claiming fails here as before. */
    start: async (opts: RunOptions = {}): Promise<Proc> => {
      const claimed = new Set<number>();
      const note = (name: string | null): void => {
        const m = name ? /^watchdog\.pid\.(\d+)\.\d+\.tmp$/.exec(name) : null;
        if (m) claimed.add(Number(m[1]));
      };
      const watcher = watch(this.ccDir, (_event, name) => note(typeof name === "string" ? name : null));
      try {
        const proc = this.start("cc-watchdog", { timeoutMs: 120_000, ...opts });
        this.helperProc = proc;
        const exited = (): boolean => this.runs.some((r) => r.pid === proc.pid);
        await this.waitFor(() => this.file("watchdog.pid").text.startsWith(`${proc.pid} `) || (exited() && claimed.has(proc.pid)) || null, {
          what: `the helper (pid ${proc.pid}) to write watchdog.pid`,
          timeoutMs: 10_000,
          // Exited: give the watch a moment to deliver the claim's event before calling it a failure.
          unless: () => exited() && !claimed.has(proc.pid) && this.exitedFor(proc.pid) > 500,
        });
        return proc;
      } finally {
        watcher.close();
      }
    },
    /** SIGTERM the helper started by `start` and wait for it to exit. */
    stop: async (): Promise<RunResult | undefined> => {
      const proc = this.helperProc;
      if (!proc) return undefined;
      proc.kill("SIGTERM");
      this.helperProc = undefined;
      return proc.done;
    },
    /** `cc-watchdog --sweep-once`: one loop iteration, outbox drained, exit. */
    sweepOnce: (opts: RunOptions = {}): Promise<RunResult> =>
      this.run("cc-watchdog", { ...opts, args: ["--sweep-once", ...(opts.args ?? [])] }),
    /** `start`, then wait until the helper's FIRST SWEEP is over, for a case that writes a row the first
     *  sweep must not see (a dead-pid record the next sweep, far away, would reap). Neither `watchdog.pid`
     *  nor `lan.json` (both written before the first sweep) nor a LAN ping (keyed at the cycle's start)
     *  proves that. The barrier: a dead-pid probe row is written first, and a phone command for it is
     *  queued on the relay; the first sweep reaps the probe, its watchdog POST carries the command back,
     *  and the helper drains commands only after the sweep, tracing the command by its id. Leaves one
     *  probe end POST and one `focus-terminal` trace line (id `first-sweep-<n>`, result for a session that
     *  no longer exists) behind. */
    startPastFirstSweep: async (opts: RunOptions = {}): Promise<Proc> => {
      const id = `first-sweep-${++this.seq}`;
      this.record(id, { pid: await this.deadPid() });
      this.relay.queueCommand(await this.phone.command({ kind: "focus-terminal", sessionId: id }), id);
      const proc = await this.helper.start(opts);
      await this.waitFor(() => this.trace("focus-terminal").some((t) => t.id === id), { what: "the helper's first sweep to finish (its piggybacked command drained)" });
      return proc;
    },
  };

  // ── files ────────────────────────────────────────────────────────────────────────────────────
  /** Resolve a path: absolute as-is, "~/x" under the sandbox HOME, anything else under the state dir. */
  path(rel: string): string {
    if (isAbsolute(rel)) return rel;
    if (rel.startsWith("~/")) return join(this.home, rel.slice(2));
    return join(this.ccDir, rel);
  }
  file(rel: string): FileView {
    const path = this.path(rel);
    let st: ReturnType<typeof statSync> | undefined;
    try { st = statSync(path); } catch { st = undefined; }
    // The engine may remove the file between the stat and the read (a retire deleting a record a case is
    // polling): that is "gone", not a harness crash, so the view reads as absent (BS-TR-96 under load).
    let text = "";
    if (st?.isFile()) {
      try { text = readFileSync(path, "utf8"); } catch (e) {
        if ((e as NodeJS.ErrnoException).code !== "ENOENT") throw e;
        st = undefined;
      }
    }
    return {
      path, exists: !!st, text, size: st?.size ?? 0,
      mode: st ? (st.mode & 0o777).toString(8).padStart(4, "0") : null,
      json<T>(): T {
        if (!st) throw new Error(`${path}: file does not exist`);
        try { return JSON.parse(text) as T; } catch { throw new Error(`${path}: not JSON:\n${text.slice(0, 500)}`); }
      },
    };
  }
  /** Write a file (object → JSON). Creates parent dirs. Default mode 0600. `mtimeMs` back-dates it. */
  write(rel: string, content: unknown, opts: { mode?: number; mtimeMs?: number } = {}): string {
    const path = this.path(rel);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, typeof content === "string" || content instanceof Uint8Array ? content : JSON.stringify(content), { mode: opts.mode ?? 0o600 });
    chmodSync(path, opts.mode ?? 0o600);
    if (opts.mtimeMs !== undefined) utimesSync(path, opts.mtimeMs / 1000, opts.mtimeMs / 1000);
    return path;
  }
  /** Names in a directory (sorted), [] when missing. */
  ls(rel = ""): string[] {
    try { return readdirSync(this.path(rel)).sort(); } catch { return []; }
  }
  /** session-trace.log lines, parsed; optionally only one `event`. */
  trace(event?: string, file = "session-trace.log"): Record<string, any>[] {
    const lines = this.file(file).text.split("\n").filter(Boolean).map((l) => { try { return JSON.parse(l); } catch { return { unparsed: l }; } });
    return event ? lines.filter((l) => l.event === event) : lines;
  }
  /** Write `sessions/<id>.json`. Defaults give a live, paired, working Claude record; `fields` override
   *  and their order is kept after the defaults' (pass full objects when key order matters). Written
   *  atomically: a running helper's sweep deletes a record it reads half-written (see `writeAtomic`). */
  record(id: string, fields: Record<string, unknown> = {}): string {
    return this.writeAtomic(`sessions/${id}.json`, {
      pid: this.livePid(), machine: TEST_PAIRING.machineName, label: "proj", ts: Date.now(), transcript: "",
      lastEvent: "working", sentDone: false, op: "update", prio: 0, pluginVersion: PLUGIN_VERSION,
      pairingId: TEST_PAIRING.pairingId, ...fields,
    });
  }
  /** `write`, but staged in tmp/ and renamed into place, as every engine writer does (fsx::atomic_write), so
   *  a running helper never reads the file half-written. `write` alone leaves it empty for a moment: a sweep
   *  that reads a record then deletes it as corrupt, and `write`'s chmod fails ENOENT (BS-WDA-44, NOM-360).
   *  Windows refuses a rename over a file another process has open at that instant (EPERM), and the helper
   *  re-reads records on every change and sweep: the replace is tried again for about a second, as the
   *  engine's own writer does (fsx.rs `replace`, NOM-358). */
  writeAtomic(rel: string, content: unknown): string {
    const path = this.path(rel);
    const tmp = this.write(join(this.root, "tmp", `atomic-${++this.seq}`), content);
    mkdirSync(dirname(path), { recursive: true });
    for (let pause = 10; ; pause *= 2) {
      try {
        renameSync(tmp, path);
        return path;
      } catch (e) {
        const code = (e as NodeJS.ErrnoException).code ?? "";
        if (process.platform !== "win32" || pause > 640 || !["EPERM", "EBUSY", "EACCES"].includes(code)) throw e;
        Bun.sleepSync(pause);
      }
    }
  }

  // ── fake tools on PATH ───────────────────────────────────────────────────────────────────────
  /** Put a fake executable first on PATH. It logs each call (see `fakeCalls`) then runs `body` (sh). An
   *  existing file or symlink of that name is replaced, never written through (bin/bun is a symlink to the
   *  real runtime). */
  fakeBin(name: string, body = "exit 0"): string {
    const path = join(this.binDir, name);
    const log = join(this.root, "fake-calls.log");
    rmSync(path, { force: true });
    // One record per call: name and args joined by \x1f, ended by \x1e (args may hold newlines), in one write.
    writeFileSync(path, `#!/bin/sh\n__r=${shq(name)}; for __a in "$@"; do __r="$__r$(printf '\\037')$__a"; done; printf '%s\\036' "$__r" >> ${shq(log)}\n${body}\n`, { mode: 0o755 });
    return path;
  }
  /** Argv of every call to a fake tool, in order (an arg may span lines). */
  fakeCalls(name: string): string[][] {
    return fakeCallRecords(this.root).filter((p) => p[0] === name).map((p) => p.slice(1));
  }

  /** A stand-in Codex app-server (fake-codex.ts): its daemon listening on $CODEX_HOME's control socket and
   *  a fake `codex` whose `app-server proxy` speaks the websocket JSON-RPC on stdio. `script`:
   *  `{connections?: ("ok"|"bad-accept"|"exit")[], loaded?: string[][], errors?: {[method]: {code, message}},
   *  delays?: {[method]: ms}}` (see fake-codex.ts; re-read per request, so `setScript` changes it mid-connection). Returns the
   *  log of what the helper did to it, the JSON-RPC messages it received, `send(msg)` (to every connected
   *  proxy; `{$raw: b64}` raw bytes, `{$endStdout: true}` closes the proxy's stdout) and `stop()`. */
  async codexAppServer(script: CodexScript = {}) {
    const dir = join(this.root, "fake-codex");
    const fake = join(import.meta.dir, "fake-codex.ts");
    const sock = join(this.codexHome, "app-server-control", "app-server-control.sock");
    if (Buffer.byteLength(sock) >= 104) throw new Error(`codexAppServer: ${sock} is over the 104-byte unix socket limit`);
    this.write(join(dir, "script.json"), script);
    this.fakeBin("codex", `[ "$1 $2" = "app-server proxy" ] && NOMO_SPEC_FAKE_CODEX=${shq(dir)} exec ${shq(process.execPath)} ${shq(fake)} proxy\nexit 1`);
    const daemon = this.startExec([process.execPath, fake, "daemon", this.codexHome], { env: { NOMO_SPEC_FAKE_CODEX: dir }, timeoutMs: 3_600_000 });
    await this.waitFor(() => existsSync(sock), { what: "the fake app-server socket", unless: () => !this.running.has(daemon.pid) });
    const log = (): Record<string, any>[] => this.file(join(dir, "log.jsonl")).text.split("\n").filter(Boolean).map((l) => JSON.parse(l));
    const received = (): any[] => log().filter((e) => e.kind === "recv").map((e) => e.msg);
    let sent = 0;
    return {
      log, received,
      // Written beside the inbox, then renamed in: the proxy polls send/ every 20 ms and reads, deletes and
      // forwards whatever it finds, so a file written in place could be read half-written or deleted
      // between the write and its chmod.
      send: (msg: unknown): void => {
        const name = `${String(++sent).padStart(4, "0")}.json`;
        mkdirSync(join(dir, "send"), { recursive: true });
        renameSync(this.write(join(dir, `send-${name}.tmp`), msg), join(dir, "send", name));
      },
      waitFor: (what: string, pred: (msg: any) => boolean): Promise<any> =>
        this.waitFor(() => received().find(pred), { what: `the app-server to receive ${what}`, timeoutMs: 15_000 }),
      /** Replace script.json (atomically); connected proxies read it on their next request. */
      setScript: (next: CodexScript): void => { renameSync(this.write(join(dir, "script.json.tmp"), next), join(dir, "script.json")); },
      /** Stop the daemon: its socket goes away (connected proxies stay until you `send({$endStdout: true})`). */
      stop: async (): Promise<void> => { daemon.kill("SIGTERM"); await daemon.done; },
    };
  }

  /** One OpenCode scenario against the BUILT plugin (`dist/opencode.js`), played by a stand-in OpenCode
   *  server (opencode-driver.mjs: its header documents the scenario — mode, steps, scripted client/ctx).
   *  `dist`, `log` and `directory` (`<root>/work/api`, created) are filled in unless the scenario sets
   *  them; `argv` lands in the driver's process.argv (e.g. "serve"). Returns its exit, every host call the
   *  plugin made, in order, and the directory. */
  async opencode(scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}): Promise<{ r: RunResult; calls: any[]; directory: string }> {
    const n = ++this.seq;
    const log = join(this.root, "tmp", `oc-${n}.calls.jsonl`);
    const directory = join(this.root, "work", "api");
    mkdirSync(directory, { recursive: true });
    const file = this.write(join(this.root, "tmp", `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
    // The plugin starts its bridge itself: `<plugin>/bin/nomo-<platform> opencode-bridge` (NOM-245).
    const r = await this.exec([process.execPath, join(import.meta.dir, "opencode-driver.mjs"), file, ...(opts.argv ?? [])],
      { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
    const calls = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
    return { r, calls, directory };
  }

  // ── agent data ───────────────────────────────────────────────────────────────────────────────
  /** A Claude transcript under ~/.claude/projects/proj/<name>.jsonl. Returns its path. */
  claudeTranscript(lines: unknown[], name = "transcript"): string {
    return this.write(`~/.claude/projects/proj/${name}.jsonl`, jsonl(lines));
  }
  /** A Codex rollout under $CODEX_HOME/sessions/YYYY/MM/DD/rollout-<date>-<id>.jsonl. Returns its path. */
  codexRollout(id: string, lines: unknown[], date = new Date()): string {
    const d = date.toISOString();
    return this.write(join(this.codexHome, "sessions", d.slice(0, 4), d.slice(5, 7), d.slice(8, 10), `rollout-${d.slice(0, 19).replace(/:/g, "-")}-${id}.jsonl`), jsonl(lines));
  }

  /** A released TypeScript plugin vendored under spec/fixtures/<version>/ (e.g. "2.5.3"), for mixed-version
   *  cases. Its entries run as `run.sh <root>/dist/<entry>.mjs`, the TypeScript engine that release shipped. */
  legacy(version: string): { root: string; version: string; run(entry: string, opts?: RunOptions): Promise<RunResult>; start(entry: string, opts?: RunOptions): Proc } {
    const root = join(REPO, "spec", "fixtures", version);
    if (!existsSync(join(root, "dist"))) throw new Error(`no vendored plugin at spec/fixtures/${version} (see spec/fixtures/2.5.3/SOURCE for how to add one)`);
    const argv = (entry: string, opts: RunOptions) => [join(root, "scripts", "run.sh"), join(root, "dist", `${entry}.mjs`), ...(opts.args ?? [])];
    const start = (entry: string, opts: RunOptions = {}) => this.spawn(`${version}:${entry}`, argv(entry, opts), opts);
    return { root, version, start, run: (entry, opts = {}) => start(entry, opts).done };
  }

  /** Helper processes (`cc-watchdog`) of THIS sandbox (see helpers.ts): never the developer's own helper,
   *  nor another case's. */
  helperProcesses(): { pid: number; args: string }[] {
    return helpersOf([this.root]).map(({ pid, args }) => ({ pid, args }));
  }

  /** A copy of the plugin at <root>/plugins/<host>/nomo/<version>/ for launch cases: the tree that ships
   *  (plan 4.1), scripts + bin/ (the developer's build) + the committed forwarding dist/<entry>.mjs files. */
  pluginCopy(version = PLUGIN_VERSION, host = "cache"): string {
    const dest = join(this.root, "plugins", host, "nomo", version);
    mkdirSync(dirname(dest), { recursive: true });
    if (WINDOWS) cpSync(PLUGIN, dest, { recursive: true });
    else {
      const r = spawnSync("/bin/cp", ["-R", PLUGIN, dest]);
      if (r.status !== 0) throw new Error(`pluginCopy: cp failed: ${r.stderr}`);
    }
    return dest;
  }

  /** The state run.sh leaves once a root's binary has answered --version (NOM-250): the stamp
   *  `~/.config/cc-status/engine-ok<root>/bin/<name>`, dated ahead so it is newer than the binary at any
   *  timestamp resolution. Hook lines and the shim then exec the binary directly; without it they go
   *  through run.sh, which asks first. */
  proveEngine(root: string, bin = rustBinary(root)): void {
    if (WINDOWS) return; // run.sh's stamp: the suite starts the binary directly on Windows (engine.ts entryArgv)
    const stamp = join(this.home, ".config", "cc-status", `engine-ok${root}`, "bin", bin.slice(dirname(bin).length + 1));
    mkdirSync(dirname(stamp), { recursive: true, mode: 0o700 });
    writeFileSync(stamp, "ok\n", { mode: 0o600 });
    const t = Date.now() / 1000 + 5;
    utimesSync(stamp, t, t);
  }

  // ── waiting ──────────────────────────────────────────────────────────────────────────────────
  /** Poll `fn` until it returns something truthy (returned). Fails after `timeoutMs` naming `what`;
   *  `unless` ends the wait early (e.g. the process it waits on already exited). */
  async waitFor<T>(fn: () => T | null | undefined | false | Promise<T | null | undefined | false>, o: { what: string; timeoutMs?: number; intervalMs?: number; unless?: () => boolean }): Promise<T> {
    const deadline = Date.now() + (o.timeoutMs ?? 10_000);
    for (;;) {
      const v = await fn();
      if (v) return v;
      if (o.unless?.()) throw new Error(`gave up waiting for ${o.what}: the process it depends on exited`);
      if (Date.now() > deadline) throw new Error(`timed out after ${o.timeoutMs ?? 10_000} ms waiting for ${o.what}`);
      await Bun.sleep(o.intervalMs ?? 20);
    }
  }

  /** Wait until the helper's LAN listener answers a sealed ping with 200. `lan.json` alone is not enough:
   *  the listener writes it when it binds, but learns the pairing key only on the helper's first sweep
   *  (after the courier scan and the Codex bridge sync), and until then answers every request 400. Use it
   *  before a case's first LAN request whose success the case asserts. The ping is one extra
   *  authenticated request (its own nonce, a `lan` trace line). */
  async lanReady(o: { timeoutMs?: number } = {}): Promise<void> {
    await this.waitFor(async () => this.file("lan.json").exists && (await this.phone.lan("ping").catch(() => undefined))?.status === 200,
      { what: "the LAN listener to answer a ping (lan.json written and the pairing key loaded)", timeoutMs: o.timeoutMs });
  }

  // ── debugging ────────────────────────────────────────────────────────────────────────────────
  /** Everything a failing case needs to be read without re-running it. */
  async report(): Promise<string> {
    const out: string[] = [`── sandbox  ${this.root}${process.env.NOMO_SPEC_KEEP ? "  [kept]" : "  (NOMO_SPEC_KEEP=1 keeps it)"}`];
    out.push(`   env:  HOME=${this.home} NOMO_CC_DIR=${this.ccDir} CODEX_HOME=${this.codexHome} NOMO_WORKER_URL=${this.relay.url}${this.opts.helper ? "" : " NOMO_SKIP_WATCHDOG=1"}`);
    out.push(`── processes (${this.runs.length})`);
    for (const r of this.runs) {
      out.push(`  ${r.label}  pid ${r.pid}  exit ${r.exitCode ?? r.signal}${r.timedOut ? " TIMED OUT" : ""}  ${r.ms} ms`);
      out.push(`    argv:   ${r.argv.map((a) => (/[\s"'$]/.test(a) ? shq(a) : a)).join(" ")}`);
      if (r.stdin !== undefined) out.push(`    stdin:  ${clip(r.stdin)}`);
      out.push(`    stdout: ${r.stdout ? clip(r.stdout) : "(empty)"}`);
      out.push(`    stderr: ${r.stderr ? clip(r.stderr) : "(empty)"}`);
    }
    for (const [pid, r] of this.running) out.push(`  ${r.label}  pid ${pid}  STILL RUNNING`, `    argv:   ${r.argv.join(" ")}`);
    out.push(`── relay (${this.relay.requests.length} requests)`);
    for (const q of this.relay.requests) {
      const hdr = ["x-cc-version", "x-cc-approvals", "x-cc-role"].filter((h) => q.headers[h] !== undefined).map((h) => `${h}=${q.headers[h]}`).join(" ");
      out.push(`  #${q.n} ${q.route} → ${q.dropped ? "(dropped)" : q.status ?? "(no answer)"}${q.abortedAt ? " (client aborted)" : ""}  ${hdr}`);
      if (q.text) out.push(`    body:  ${clip(await this.openBlobs(q.json ?? q.text))}`);
      if (q.reply !== undefined) out.push(`    reply: ${clip(JSON.stringify(q.reply))}`);
      if (q.violation) out.push(`    ! contract violation: ${q.violation}`);
    }
    out.push("── state dir");
    for (const f of walk(this.ccDir)) {
      const st = statSync(join(this.ccDir, f));
      out.push(`  ${(st.mode & 0o777).toString(8).padStart(4, "0")} ${String(st.size).padStart(7)}  ${f}`);
    }
    for (const name of ["session-trace.log", "permission-trace.log"]) {
      const lines = this.file(name).text.trim().split("\n").filter(Boolean);
      if (lines.length) out.push(`── ${name} (last ${Math.min(lines.length, 15)} of ${lines.length})`, ...lines.slice(-15).map((l) => `  ${clip(l)}`));
    }
    const fakes = fakeCallRecords(this.root);
    if (fakes.length) out.push("── fake tool calls", ...fakes.map((r) => `  ${clip(r.join(" "))}`));
    return out.join("\n");
  }

  /** A body with each sealed `blob`-like field shown opened, for the report. */
  private async openBlobs(body: unknown): Promise<string> {
    if (typeof body !== "object" || body === null) return String(body);
    const copy: Record<string, unknown> = { ...(body as Record<string, unknown>) };
    for (const k of ["blob", "fallbackBlob", "answerBlob", "lanHint"]) {
      if (typeof copy[k] === "string") copy[k] = await this.phone.openText(copy[k] as string).then((t) => `⟨sealed ${t}⟩`, () => copy[k]);
    }
    return JSON.stringify(copy);
  }

  /** Kill everything the case started, including helpers that hooks spawned (they detach themselves), and
   *  remove the sandbox. Throws if a helper of this sandbox is still alive afterwards (spec() fails the case). */
  async close(): Promise<void> {
    const live = [...this.procs];
    for (const p of live) p.kill("SIGTERM");
    await Promise.all(live.map((p) => Promise.race([p.exited, Bun.sleep(500).then(() => { p.kill("SIGKILL"); return Promise.race([p.exited, Bun.sleep(500)]); })])));
    await this.spawner.stop();
    const leaked = await killHelpersOf([this.root]); // after the hooks are gone, so none can spawn another
    await this.relay.stop();
    if (!process.env.NOMO_SPEC_KEEP) rmSync(this.root, { recursive: true, force: true });
    if (leaked.length) throw new Error(`the sandbox left helper processes that SIGKILL did not end:\n  ${leaked.map((h) => `${h.pid} ${h.args}`).join("\n  ")}`);
  }


}

/** JSONL text from objects (one JSON line each, trailing newline). Strings are written verbatim. */
export function jsonl(lines: unknown[]): string {
  return lines.map((l) => (typeof l === "string" ? l : JSON.stringify(l))).join("\n") + "\n";
}

// expect(1) holds the pty: argv = timeout rows cols nsteps want1 keys1 … -- cmd…
//
// The program does not lead the pty's session: a small sh does (PTY_WRAP), runs the program as its child,
// and after the program exits prints the PTY_EXIT marker and stays (exec sleep) until the script is done.
// On macOS a session leader that exits revokes its controlling terminal, and every descriptor still open on
// it goes dead: "@stty" right after the program's last output opened the tty, the program exited, and
// stty's stdin was no longer a terminal (BS-AG-69 on macos-15 arm64, 2 of 3 full-suite runs). With the
// session kept, the terminal reads exactly as the program left it, before or after its exit. The program
// is still in the terminal's foreground process group (the wrapper's own, no job control), so a resize
// still signals it, and its exit code still comes back as the script's.
const PTY_EXP = `
set timeout [lindex $argv 0]
set stty_init "rows [lindex $argv 1] columns [lindex $argv 2]"
set n [lindex $argv 3]
set steps [lrange $argv 4 [expr {3 + 2*$n}]]
set cmd [lrange $argv [expr {5 + 2*$n}] end]
log_user 1
spawn -noecho /bin/sh -c {trap : INT; "$@"; printf '<<pty-exit:%s>>' "$?"; exec sleep 86400} pty-wrap {*}$cmd
set tty $spawn_out(slave,name)
set exited {<<pty-exit:([0-9]+)>>}
# Closing the master hangs the session up: the wrapper (or its sleep) and anything still running go with it.
proc finish {code} { catch {close}; catch {wait}; exit $code }
foreach {want keys} $steps {
  if {$want ne ""} {
    expect {
      -exact $want {}
      -re $exited { puts "\\n<<pty: the program exited before: $want>>"; finish 97 }
      timeout { puts "\\n<<pty: timed out waiting for: $want>>"; finish 98 }
      eof { puts "\\n<<pty: the program exited before: $want>>"; finish 97 }
    }
  }
  if {[string match "@sleep *" $keys]} { after [lindex $keys 1]
  } elseif {[string match "@kill *" $keys]} { exec pkill -[lindex $keys 1] -P [exp_pid]
  } elseif {[string match "@cols *" $keys]} { exec stty columns [lindex $keys 1] < $tty
  } elseif {$keys eq "@stty"} { puts "<<stty:[exec stty -a < $tty]>>"
  } elseif {$keys ne ""} { send -- $keys }
}
expect {
  -re $exited { finish $expect_out(1,string) }
  timeout { puts "\\n<<pty: still running at the end>>"; finish 96 }
  eof { puts "\\n<<pty: the wrapper died>>"; finish 95 }
}
`;
/** What PTY_EXP's wrapper prints when the program exits (stripped from `out`). */
const PTY_EXIT = /<<pty-exit:\d+>>/;

/** fakeBin body: the real git, except subcommands that talk to a remote (the sandbox never leaves the Mac). */
const GIT_GUARD = `sub=; skip=
for a in "$@"; do
  if [ -n "$skip" ]; then skip=; continue; fi
  case "$a" in -C|-c|--git-dir|--work-tree|--namespace) skip=1 ;; -*) ;; *) sub=$a; break ;; esac
done
case "$sub" in clone|fetch|pull|push|ls-remote|submodule) echo "spec sandbox: git $sub would reach a remote" >&2; exit 128 ;; esac
exec /usr/bin/git "$@"`;

/** The fake-calls log as records (see fakeBin). */
function fakeCallRecords(root: string): string[][] {
  const log = join(root, "fake-calls.log");
  if (!existsSync(log)) return [];
  return readFileSync(log, "utf8").split("\x1e").filter(Boolean).map((r) => r.split("\x1f"));
}

/** Windows PATH (`;`): the sandbox bin, the shared runtime folder (bun.exe, node.exe), then the system folders. */
function windowsPath(binDir: string): string {
  const sys = process.env.SystemRoot ?? "C:\\Windows";
  return [binDir, windowsRuntime(), join(sys, "System32"), sys, join(sys, "System32", "Wbem")].join(";");
}

/** Windows (NOM-352): one folder per machine and runtime, outside every sandbox, holding bun.exe and node.exe (a
 *  hard link, else a copy; a symbolic link needs a privilege there). They used to be linked into each sandbox's
 *  bin, and the windows-latest image's provjobd (not ours) opened the sandbox's node.exe when it ran and held it
 *  for seconds after node exited, without delete-sharing: close()'s rmSync then failed EBUSY (handle64 at
 *  teardown, spec-pick run 48009970785). Nothing in the current folder is deleted, so nothing races provjobd;
 *  the first run from a new path was also the slow one there (0.4 s, at times 13 s), now once per machine, not
 *  once per case.
 *  One folder per runtime build, named after its size and mtime. A hard link costs no space while it shares the
 *  runtime's file; the copy fallback (another volume) and a link left behind by a runtime upgrade cost the full
 *  size, so folders of other builds are removed when a new one is made (best effort: one in use stays). */
let runtimeDir: string | undefined;
function windowsRuntime(): string {
  if (runtimeDir) return runtimeDir;
  const node = Bun.which("node");
  const sources: [from: string, name: string][] = [[process.execPath, "bun.exe"], ...(node ? [[node, "node.exe"] as [string, string]] : [])];
  const key = sources.map(([p]) => { const st = statSync(p); return `${p}|${st.size}|${st.mtimeMs}`; }).join("|");
  const base = join(tmpdir(), "nomo-spec-runtime");
  const build = Bun.hash(key).toString(36);
  const dir = join(base, build);
  if (!existsSync(dir)) {
    let olds: string[] = [];
    try { olds = readdirSync(base).filter((n) => n !== build); } catch { /* no folder yet */ }
    for (const old of olds) {
      try { rmSync(join(base, old), { recursive: true, force: true }); } catch { /* in use (another run, provjobd): it stays */ }
    }
  }
  mkdirSync(dir, { recursive: true });
  for (const [from, name] of sources) {
    const to = join(dir, name);
    if (existsSync(to)) continue;
    // Staged and renamed into place: parallel test processes never run a half-copied one.
    const tmp = `${to}.${process.pid}.tmp`;
    try { linkSync(from, tmp); } catch { copyFileSync(from, tmp); }
    try { renameSync(tmp, to); } catch (e) {
      if (!existsSync(to)) throw e; // else another process won the race
    }
    // Left behind when another process won (a rename between two links to one file is a no-op on POSIX).
    try { rmSync(tmp, { force: true }); } catch { /* a link to a runtime provjobd holds: a harmless leftover */ }
  }
  return (runtimeDir = dir);
}

/** What a Windows process needs beyond the POSIX names (Winsock and TLS read SystemRoot), with the profile
 *  and temp folders pointed into the sandbox: the engine's profile (USERPROFILE) holds the state folder, as
 *  its privacy rule wants (README "State folder guard", NOM-326). */
function windowsEnv(root: string, home: string): Env {
  const keep = ["SystemRoot", "windir", "ComSpec", "PATHEXT", "SystemDrive", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "USERNAME", "COMPUTERNAME", "OS"];
  return {
    ...Object.fromEntries(keep.map((k) => [k, process.env[k]])),
    USERPROFILE: home,
    APPDATA: join(home, "AppData", "Roaming"),
    LOCALAPPDATA: join(home, "AppData", "Local"),
    TEMP: join(root, "tmp"),
    TMP: join(root, "tmp"),
    // The helper here runs from the checkout, not as the installed engine, which alone opens the LAN socket.
    NOMO_TEST_LAN_ANY_EXE: "1",
  };
}

const shq = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
const clip = (s: string, n = 700) => (s.length > n ? `${s.slice(0, n)}… (${s.length} chars)` : s).replace(/\n/g, "⏎");
function walk(dir: string, base = ""): string[] {
  let names: string[];
  try { names = readdirSync(join(dir, base)).sort(); } catch { return []; }
  return names.flatMap((n) => {
    const rel = base ? `${base}/${n}` : n;
    return statSync(join(dir, rel)).isDirectory() ? walk(dir, rel) : [rel];
  });
}
