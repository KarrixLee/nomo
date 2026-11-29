// sandbox() — one throwaway machine per case (plan §6.2): a temp HOME with the state dir under it, a
// paired config.json with a fixed test key pointing at a fresh fake relay, a PATH with fake `codex` and
// `osascript` in front, and a ledger of every process it started (all killed in close()).
//
// Nothing here reads or writes the developer's real ~/.config/cc-status, plugins, or relay: the env given
// to every process is built from scratch, not inherited.

import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join } from "node:path";
import { b64url, fromHex } from "./crypto";
import { ENGINE, entryArgv, PLUGIN, PLUGIN_VERSION, REPO } from "./engine";
import { FakePhone } from "./phone";
import { FakeRelay } from "./relay";

export type Env = Record<string, string | undefined>;

/** The fixed test pairing. Key and id are the `lan` vector's (src/core/cc-e2e-test-vectors.json), so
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
  args?: string[];
  env?: Env;
  cwd?: string;
  /** Kill the process (SIGKILL) after this long. Default 15 s. */
  timeoutMs?: number;
  /** Run from another plugin root (see `pluginCopy`). */
  pluginRoot?: string;
  /** The command line(s) of the process(es) that launch the entry, outermost first, as `ps -o args=`
   *  will show them (e.g. "claude -p --output-format stream-json"). The entry becomes their child, so
   *  guards that read the parent chain see exactly these. `Proc.pid` is then the outermost wrapper's. */
  parentArgv?: string | string[];
}

export interface RunResult {
  label: string;
  argv: string[];
  pid: number;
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
  /** Settles when the process exits (never rejects). */
  done: Promise<RunResult>;
  kill(signal?: NodeJS.Signals | number): void;
  stdin?: { write(s: string): void; end(): void };
}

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
  readonly relay: FakeRelay;
  readonly phone: FakePhone;
  readonly pairing: { url: string; pairingId: string; pcSecret: string; e2eKeyB64: string; machineName?: string };
  readonly runs: RunResult[] = [];
  /** Everything this sandbox started; close() kills what is still alive. */
  private procs = new Set<{ pid: number; exited: Promise<unknown>; kill(sig?: NodeJS.Signals | number): void }>();
  private baseEnv: Env;
  /** Started and not yet exited, for the report. */
  private running = new Map<number, { label: string; argv: string[] }>();
  private sleeper?: number;
  private helperProc?: Proc;

  private constructor(readonly opts: SandboxOptions) {
    this.root = mkdtempSync(join(tmpdir(), "nomo-spec-"));
    this.home = join(this.root, "home");
    this.ccDir = join(this.home, ".config", "cc-status");
    this.codexHome = join(this.home, ".codex");
    this.binDir = join(this.root, "bin");
    for (const d of [join(this.ccDir, "sessions"), this.codexHome, this.binDir, join(this.root, "tmp")]) mkdirSync(d, { recursive: true });
    chmodSync(this.ccDir, 0o700);
    this.relay = new FakeRelay();
    const key = fromHex(TEST_PAIRING.e2eKeyHex);
    this.pairing = {
      url: this.relay.url, pairingId: TEST_PAIRING.pairingId, pcSecret: TEST_PAIRING.pcSecret, e2eKeyB64: b64url(key),
      ...(opts.machineName === null ? {} : { machineName: opts.machineName ?? TEST_PAIRING.machineName }),
    };
    this.phone = new FakePhone(key, TEST_PAIRING.pairingId, this.relay, this.ccDir);

    // Runtimes the launcher may pick, and fakes for tools the engine must never run for real here:
    // `codex` (the helper starts `codex app-server daemon`), `osascript` (focus-terminal).
    symlinkSync(process.execPath, join(this.binDir, "bun"));
    const node = Bun.which("node");
    if (node) symlinkSync(node, join(this.binDir, "node"));
    this.fakeBin("codex", "exit 1");
    this.fakeBin("osascript");

    this.baseEnv = {
      HOME: this.home,
      USER: process.env.USER,
      PATH: `${this.binDir}:/usr/bin:/bin:/usr/sbin:/sbin`,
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
      ...(opts.helper ? {} : { NOMO_SKIP_WATCHDOG: "1" }),
      ...opts.env,
    };
  }

  static async create(opts: SandboxOptions = {}): Promise<Sandbox> {
    const sb = new Sandbox(opts);
    await sb.relay.addPairing(TEST_PAIRING.pairingId, TEST_PAIRING.pcSecret);
    if (opts.paired !== false) sb.write("config.json", sb.pairing);
    if (opts.installShim !== false) {
      const rev = /^NOMO_SHIM_REV=(\d+)$/m.exec(readFileSync(join(PLUGIN, "scripts", "run.sh"), "utf8"))![1];
      sb.write("hook-shim.sh", readFileSync(join(PLUGIN, "scripts", "hook-shim.sh")), { mode: 0o700 });
      sb.write("hook-shim.stamp", `${rev} ${PLUGIN}\n`);
    }
    return sb;
  }

  // ── processes ────────────────────────────────────────────────────────────────────────────────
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
    return this.spawn(argv.map((a) => a.split("/").pop()).join(" "), argv, opts).done;
  }

  private spawn(label: string, argv: string[], opts: RunOptions): Proc {
    const stdinText = opts.stdin === undefined ? undefined : typeof opts.stdin === "string" ? opts.stdin : JSON.stringify(opts.stdin);
    const env = Object.fromEntries(Object.entries({ ...this.baseEnv, ...opts.env }).filter(([, v]) => v !== undefined)) as Record<string, string>;
    if (opts.parentArgv !== undefined) argv = this.underParents([opts.parentArgv].flat(), argv, env);
    const t0 = performance.now();
    const p = Bun.spawn({
      cmd: argv, env, cwd: opts.cwd ?? this.home,
      stdin: stdinText === undefined && !opts.keepStdinOpen ? "ignore" : "pipe", stdout: "pipe", stderr: "pipe",
    });
    this.procs.add(p);
    this.running.set(p.pid, { label, argv });
    if (stdinText !== undefined) p.stdin!.write(stdinText);
    if (p.stdin && !opts.keepStdinOpen) p.stdin.end();
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; p.kill("SIGKILL"); }, opts.timeoutMs ?? 15_000);
    const done = (async () => {
      const [stdout, stderr] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
      await p.exited;
      clearTimeout(timer);
      this.procs.delete(p);
      this.running.delete(p.pid);
      const r: RunResult = {
        label, argv, pid: p.pid, exitCode: p.exitCode, signal: p.signalCode ?? null, stdout, stderr,
        ms: Math.round(performance.now() - t0), timedOut, ...(stdinText !== undefined ? { stdin: stdinText } : {}),
      };
      this.runs.push(r);
      return r;
    })();
    return {
      pid: p.pid, done, kill: (sig) => p.kill(sig),
      ...(opts.keepStdinOpen ? { stdin: { write: (s: string) => { p.stdin!.write(s); }, end: () => { p.stdin!.end(); } } } : {}),
    };
  }

  /** Wrap `argv` in perl processes whose `ps` command lines are `parents` ($0 rewrite). Each wrapper starts
   *  with an empty environment (so `ps` shows nothing after the command line) and gives the real one only
   *  to the entry. */
  private underParents(parents: string[], argv: string[], env: Record<string, string>): string[] {
    const dir = mkdtempSync(join(this.root, "tmp", "parents-"));
    const script = join(dir, "parent.pl");
    writeFileSync(script, PARENT_PL);
    writeFileSync(join(dir, "env"), Object.entries(env).map(([k, v]) => `${k}=${v}\0`).join(""));
    writeFileSync(join(dir, "parents"), parents.join("\n"));
    return ["/usr/bin/env", "-i", "/usr/bin/perl", script, join(dir, "env"), join(dir, "parents"), "0", ...argv];
  }

  /** A pid that stays alive until the sandbox closes (a `sleep`). Cached: every call returns the same one. */
  livePid(): number {
    if (this.sleeper) return this.sleeper;
    const p = Bun.spawn(["/bin/sleep", "3600"], { stdio: ["ignore", "ignore", "ignore"] });
    this.procs.add(p);
    return (this.sleeper = p.pid);
  }
  /** A fresh live process you may kill; returns a handle. With `argv`, its `ps -o args=` reads exactly that
   *  (e.g. "/opt/bin/codex" for discovery, "bun /x/cc-watchdog.mjs" for a stand-in helper). */
  liveProcess(argv?: string): { pid: number; kill(signal?: NodeJS.Signals): Promise<void> } {
    const cmd = argv === undefined ? ["/bin/sleep", "3600"] : ["/usr/bin/env", "-i", "/usr/bin/perl", "-e", "$0 = shift; sleep 3600", argv];
    const p = Bun.spawn(cmd, { stdio: ["ignore", "ignore", "ignore"] });
    this.procs.add(p);
    return { pid: p.pid, kill: async (signal = "SIGKILL") => { p.kill(signal); await p.exited; this.procs.delete(p); } };
  }
  /** A live process with a REAL controlling terminal (a pty) whose `ps -o args=` is `argv`, started in
   *  `cwd` — what discovery sees for an interactive TUI (`ps -axo pid=,tty=,args=`, the cwd via the kernel).
   *  No fake `ps`/`lsof` needed, so the same case works for the Rust engine (plan D2). */
  async tty(argv: string, opts: { cwd?: string } = {}): Promise<{ pid: number; tty: string; kill(signal?: NodeJS.Signals): Promise<void> }> {
    const cwd = opts.cwd ?? this.home;
    mkdirSync(cwd, { recursive: true });
    const p = Bun.spawn(["/usr/bin/env", "-i", "/usr/bin/perl", "-e", "$0 = shift; sleep 3600", argv], { cwd, terminal: { cols: 120, rows: 40, data() {} } });
    this.procs.add(p);
    const tty = await this.waitFor(() => {
      const t = spawnSync("/bin/ps", ["-o", "tty=", "-p", String(p.pid)], { encoding: "utf8" }).stdout.trim();
      return t && t !== "??" && t !== "?" ? t : null;
    }, { what: `a controlling tty for "${argv}"`, timeoutMs: 5000 });
    return { pid: p.pid, tty, kill: async (signal = "SIGKILL") => { p.kill(signal); await p.exited; this.procs.delete(p); } };
  }

  /** A pid that has exited and been reaped. */
  async deadPid(): Promise<number> {
    const p = Bun.spawn(["/usr/bin/true"]);
    await p.exited;
    return p.pid;
  }

  // ── the helper (cc-watchdog) ───────────────────────────────────────────────────────────────
  readonly helper = {
    /** Start the helper in the background. Resolves once it holds the pidfile. */
    start: async (opts: RunOptions = {}): Promise<Proc> => {
      const proc = this.start("cc-watchdog", { timeoutMs: 120_000, ...opts });
      this.helperProc = proc;
      await this.waitFor(() => this.file("watchdog.pid").text.startsWith(`${proc.pid} `) || null, {
        what: `the helper (pid ${proc.pid}) to write watchdog.pid`,
        timeoutMs: 10_000,
        unless: () => this.runs.some((r) => r.pid === proc.pid),
      });
      return proc;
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
    const text = st?.isFile() ? readFileSync(path, "utf8") : "";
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
   *  and their order is kept after the defaults' (pass full objects when key order matters). */
  record(id: string, fields: Record<string, unknown> = {}): string {
    return this.write(`sessions/${id}.json`, {
      pid: this.livePid(), machine: TEST_PAIRING.machineName, label: "proj", ts: Date.now(), transcript: "",
      lastEvent: "working", sentDone: false, op: "update", prio: 0, pluginVersion: PLUGIN_VERSION,
      pairingId: TEST_PAIRING.pairingId, ...fields,
    });
  }

  // ── fake tools on PATH ───────────────────────────────────────────────────────────────────────
  /** Put a fake executable first on PATH. It logs each call (see `fakeCalls`) then runs `body` (sh). */
  fakeBin(name: string, body = "exit 0"): string {
    const path = join(this.binDir, name);
    const log = join(this.root, "fake-calls.log");
    writeFileSync(path, `#!/bin/sh\n{ printf '%s' ${shq(name)}; for a in "$@"; do printf '\\037%s' "$a"; done; printf '\\n'; } >> ${shq(log)}\n${body}\n`, { mode: 0o755 });
    return path;
  }
  /** Argv of every call to a fake tool, in order. */
  fakeCalls(name: string): string[][] {
    const log = join(this.root, "fake-calls.log");
    if (!existsSync(log)) return [];
    return readFileSync(log, "utf8").split("\n").filter(Boolean).map((l) => l.split("\x1f")).filter((p) => p[0] === name).map((p) => p.slice(1));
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
   *  cases. Its entries always run as `run.sh <root>/dist/<entry>.mjs`, whatever NOMO_ENGINE says. */
  legacy(version: string): { root: string; version: string; run(entry: string, opts?: RunOptions): Promise<RunResult>; start(entry: string, opts?: RunOptions): Proc } {
    const root = join(REPO, "spec", "fixtures", version);
    if (!existsSync(join(root, "dist"))) throw new Error(`no vendored plugin at spec/fixtures/${version} (see spec/fixtures/2.5.3/SOURCE for how to add one)`);
    const argv = (entry: string, opts: RunOptions) => [join(root, "scripts", "run.sh"), join(root, "dist", `${entry}.mjs`), ...(opts.args ?? [])];
    const start = (entry: string, opts: RunOptions = {}) => this.spawn(`${version}:${entry}`, argv(entry, opts), opts);
    return { root, version, start, run: (entry, opts = {}) => start(entry, opts).done };
  }

  /** Processes whose command line contains `cc-watchdog` and that belong to this checkout or sandbox (the
   *  developer's own helper is never counted). */
  helperProcesses(): { pid: number; args: string }[] {
    const out = spawnSync("/bin/ps", ["-axo", "pid=,args="], { encoding: "utf8" }).stdout ?? "";
    return out.split("\n").map((l) => /^\s*(\d+)\s+(.*)$/.exec(l)).filter((m): m is RegExpExecArray => !!m)
      .map((m) => ({ pid: Number(m[1]), args: m[2]!.trim() }))
      .filter((p) => {
        const ours = (t: string) => t.startsWith(REPO) || t.startsWith(this.root);
        const tokens = p.args.split(/\s+/);
        // TypeScript: "<runtime> … <ours>/cc-watchdog.mjs"; Rust: "<ours>/bin/nomo-… cc-watchdog".
        return tokens.some((t) => ours(t) && t.endsWith("/cc-watchdog.mjs")) || (ours(tokens[0]!) && tokens.includes("cc-watchdog"));
      });
  }

  /** A copy of the plugin (scripts, dist, manifests, bin) at <root>/plugins/<host>/nomo/<version>/ for launch cases. */
  pluginCopy(version = PLUGIN_VERSION, host = "cache"): string {
    const dest = join(this.root, "plugins", host, "nomo", version);
    mkdirSync(dirname(dest), { recursive: true });
    const r = spawnSync("/bin/cp", ["-R", PLUGIN, dest]);
    if (r.status !== 0) throw new Error(`pluginCopy: cp failed: ${r.stderr}`);
    return dest;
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

  // ── debugging ────────────────────────────────────────────────────────────────────────────────
  /** Everything a failing case needs to be read without re-running it. */
  async report(): Promise<string> {
    const out: string[] = [`── sandbox (${ENGINE})  ${this.root}${process.env.NOMO_SPEC_KEEP ? "  [kept]" : "  (NOMO_SPEC_KEEP=1 keeps it)"}`];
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
      out.push(`  #${q.n} ${q.route} → ${q.status ?? "(no answer)"}${q.abortedAt ? " (client aborted)" : ""}  ${hdr}`);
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
    const fakes = this.file(join(this.root, "fake-calls.log")).text.trim();
    if (fakes) out.push("── fake tool calls", ...fakes.split("\n").map((l) => `  ${l.split("\x1f").join(" ")}`));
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

  async close(): Promise<void> {
    // A helper a hook spawned (helper: true) is detached and not ours to track; find it by its pidfile.
    const pid = Number(this.file("watchdog.pid").text.split(" ")[0]);
    if (pid > 1) {
      const args = spawnSync("/bin/ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8" }).stdout ?? "";
      if (args.includes("cc-watchdog")) try { process.kill(pid, "SIGKILL"); } catch { /* gone */ }
    }
    const live = [...this.procs];
    for (const p of live) try { p.kill("SIGTERM"); } catch { /* gone */ }
    await Promise.all(live.map((p) => Promise.race([p.exited, Bun.sleep(500).then(() => { try { p.kill("SIGKILL"); } catch { /* gone */ } })])));
    await this.relay.stop();
    if (!process.env.NOMO_SPEC_KEEP) rmSync(this.root, { recursive: true, force: true });
  }
}

/** JSONL text from objects (one JSON line each, trailing newline). Strings are written verbatim. */
export function jsonl(lines: unknown[]): string {
  return lines.map((l) => (typeof l === "string" ? l : JSON.stringify(l))).join("\n") + "\n";
}

/** See Sandbox.underParents. argv: <envfile> <parentsfile> <index> <entry argv…> */
const PARENT_PL = `
my $self = $0;
my ($envfile, $parentsfile, $i, @cmd) = @ARGV;
open(my $pf, '<', $parentsfile) or exit 127;
my @parents = split(/\\n/, do { local $/; <$pf> });
close $pf;
$0 = $parents[$i];
if ($i + 1 < @parents) {
  system { '/usr/bin/env' } '/usr/bin/env', '-i', '/usr/bin/perl', $self, $envfile, $parentsfile, $i + 1, @cmd;
} else {
  open(my $ef, '<', $envfile) or exit 127;
  local $/ = "\\0";
  %ENV = ();
  while (my $kv = <$ef>) { chomp $kv; my ($k, $v) = split(/=/, $kv, 2); $ENV{$k} = $v; }
  close $ef;
  system { $cmd[0] } @cmd;
}
exit($? == -1 ? 127 : ($? & 127) ? 128 + ($? & 127) : $? >> 8);
`;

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
