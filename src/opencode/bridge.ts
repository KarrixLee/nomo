/** The plugin's line to the engine: ONE `nomo opencode-bridge` child per OpenCode server (plan 3.9).
 *
 *  Everything that touches the pairing, the state folder or the relay — sealing, session records, the
 *  helper, the approval hold, the phone's replies and interrupts — lives in that child. This module only
 *  starts it, speaks JSON lines to it (the protocol is written down once, in
 *  engine/src/opencode_bridge/proto.rs) and routes what it says back. It imports nothing from the engine.
 *
 *  FAIL-OPEN, ALWAYS. Every call resolves — never rejects — and a bridge that is missing, slow or dead
 *  answers `null`: the frame counts as undelivered, the hold as never granted, and OpenCode's own prompt
 *  stays up. Nothing here may throw into OpenCode, block it, or print.
 *
 *  ONE PER SERVER. OpenCode 2.x's background service hosts every directory with one plugin instance each,
 *  inside one process; the module is loaded once, so the instances share this child (`connect`). A request
 *  that belongs to one instance carries that instance's directory (`send`), and an event for a session is
 *  offered to each instance until one says it is its own.
 *
 *  RESTART: a dead child is started again by `revive()`, which the plugin calls once per OpenCode event
 *  (plan 3.9), AND on a timer of its own after the death (NOM-257): an idle session sends no events, and
 *  the phone's replies and interrupts for it wait on a live bridge. A hold that was running in a dead child
 *  resolves `null` — no reply is ever posted for it. */

import { spawn, type ChildProcess } from "node:child_process";
import { accessSync, constants, existsSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";

/** The bridge protocol this plugin speaks (engine/src/opencode_bridge/proto.rs PROTOCOLS). A bridge that does
 *  not serve it — the binary on disk may be updated or downgraded under a plugin held in OpenCode's memory —
 *  answers `{error:"proto"}` and exits; one that answers in another protocol is refused here. Either way
 *  this OpenCode gets no Nomo until it restarts, and its own prompts keep working. */
const PROTO = 1;

/** The longest line either side writes, in UTF-8 BYTES (engine/src/opencode_bridge/proto.rs LINE_MAX). A
 *  request past it is never sent (fail-open: a line the bridge cannot read would never be answered, and a
 *  hold has no timeout — NOM-259), a reply past it kills the child. */
const LINE_MAX = 1024 * 1024;
/** After the child dies, it is started again this long after, doubling per death without a paired hello
 *  in between, up to the cap: an idle server still gets its bridge back, a crash-looping one costs little. */
const REVIVE_FIRST_MS = 1_000;
const REVIVE_MAX_MS = 60_000;
/** A non-hold request unanswered this long means a wedged bridge: it is killed and the call fails open.
 *  The slowest honest answer is a `send` whose plan upload takes its whole 5 s budget after a 2 s POST. */
const REQUEST_TIMEOUT_MS = 15_000;

/** One frame as the reducer planned it (state.ts OcFrame, minus the 2.x hints that ride in `extra`). */
export interface BridgeFrame {
  sessionId: string;
  op: "start" | "update" | "done" | "end";
  prio: 0 | 1;
  status: "working" | "needsAttention" | "done";
  detail?: string;
  title?: string;
  model?: string;
  plan?: string;
  startedAt: number;
  turnStartedAt?: number;
}

export interface HelloReply { paired: boolean; machine?: string; version?: string }
export interface SendReply { delivered: boolean; sealed: boolean }
export interface HoldReply { line: string | null; granted: boolean; delegated: boolean }
export interface HoldRequest {
  requestId: string;
  /** The synthesized hook stdin, as text (it is handed to the hold verbatim). */
  input: string;
  detail?: string;
  grant?: string;
  cardExtra?: Record<string, unknown>;
}

export type BridgeEvent =
  /** The phone left a reply or an interrupt for this session; nothing is taken until its owner `take`s it. */
  | { type: "pending"; sessionId: string }
  | { type: "helper"; ok: boolean };

/** What a `take` consumed off disk for one session: a fresh interrupt this host can act on, then the
 *  replies, oldest first. */
export interface TakeReply { interrupt: boolean; replies: { mid: string; text: string }[] }

/** What the plugin asks of the engine. Every method resolves; `null` = no answer (fail open). */
export interface Bridge {
  send(dir: string | undefined, frame: BridgeFrame, extra?: Record<string, unknown>): Promise<SendReply | null>;
  hold(request: HoldRequest): Promise<HoldReply | null>;
  cancel(requestId: string): void;
  resolve(requestId: string): Promise<boolean>;
  receipt(sessionId: string, mid: string, state: "d" | "x"): Promise<boolean>;
  /** Claim a `pending` session: the bridge consumes what waits for it and hands it over. Only the instance
   *  that owns the session may ask (THE CLAIM RULE, proto.rs). */
  take(sessionId: string): Promise<TakeReply | null>;
  trace(event: Record<string, unknown>): void;
  /** Offer every event to `handler` (true = consumed; the next subscriber is not asked). Returns `stop`. */
  subscribe(handler: (event: BridgeEvent) => boolean): () => void;
  /** Start the child again if it died. Called once per OpenCode event (and by its own timer). */
  revive(): void;
  /** One instance is done with it; the last one closes the child's stdin (it then finishes in-flight work and exits). */
  release(): void;
}

interface Pending { resolve: (value: Record<string, unknown> | null) => void; timer?: ReturnType<typeof setTimeout> }

/** This system's engine binary name, by the rule run.sh and the hook lines use (NOM-245): macOS (where
 *  `/System/Library/CoreServices` exists) takes the universal `nomo-darwin`; Linux reads the machine name
 *  from `/proc/sys/kernel/arch` (exactly what `uname -m` prints); Windows has the one x64 build, which Windows
 *  on Arm runs under emulation (NOM-334). Undefined when none answers. */
function engineName(): string | undefined {
  if (process.platform === "win32") return "nomo-windows-x86_64.exe";
  if (existsSync("/System/Library/CoreServices")) return "nomo-darwin";
  try {
    const arch = readFileSync("/proc/sys/kernel/arch", "utf8").trim();
    return arch ? `nomo-linux-${arch}` : undefined;
  } catch { return undefined; }
}

/** Whether a `NOMO_TEST_OPENCODE_BRIDGE` value is a FULLY absolute path (NOM-388): not a bare name (looked up on
 *  OpenCode's PATH) and not relative (resolved against whatever folder OpenCode runs in). On Windows that is a
 *  drive (`C:\` or `C:/`) or a UNC or `\\?\` path; `isAbsolute` also accepts `\nomo.exe`, which is relative to
 *  the current drive. Spelled out rather than `resolve(raw) === raw` so the rule is the same on every machine
 *  the tests run on. */
export function seamBridge(raw: string | undefined, windows = process.platform === "win32"): raw is string {
  if (!raw) return false;
  return windows ? /^(?:[A-Za-z]:[\\/]|[\\/]{2}[^\\/])/.test(raw) : raw.startsWith("/");
}

/** The child's command line.
 *  - `NOMO_TEST_OPENCODE_BRIDGE=<binary>` (test seam: a unit test's fake bridge, or a case pointing at
 *    nothing) runs `<binary> opencode-bridge`. A fully absolute path only ([`seamBridge`], NOM-388).
 *  - Otherwise this plugin root's engine, started DIRECTLY — this is in-process JavaScript, so no shell
 *    sits in between (NOM-245): `<root>/bin/nomo-<platform> opencode-bridge`.
 *  - When that binary is missing or not executable, the launcher every hook used:
 *    `<root>/scripts/run.sh <root>/dist/opencode-bridge.mjs`, which finds the engine by `uname` or says
 *    there is none for this system. Never on Windows, where a `.sh` cannot start: the engine's path stands
 *    (the installed copy unless it is older, `windowsEngine`), and a missing one fails the spawn, which is a dead bridge
 *    like any other (fail-open). */
function bridgeArgv(): string[] {
  const forced = process.env.NOMO_TEST_OPENCODE_BRIDGE;
  if (seamBridge(forced)) return [forced, "opencode-bridge"];
  const dist = dirname(fileURLToPath(import.meta.url));
  const root = join(dist, "..");
  const name = engineName();
  if (name) {
    const bin = join(root, "bin", name);
    if (process.platform === "win32") return [windowsEngine(bin), "opencode-bridge"];
    try {
      accessSync(bin, constants.X_OK);
      if (statSync(bin).isFile()) return [bin, "opencode-bridge"];
    } catch { /* missing or not executable: the old launcher below */ }
  }
  return [join(root, "scripts", "run.sh"), join(dist, "opencode-bridge.mjs")];
}

/** Windows: the engine Nomo Desktop's install folder holds (`%LOCALAPPDATA%\Programs\Nomo Desktop\nomo.exe`,
 *  engine/src/desktop/install.rs), as the helper runs (NOM-328), when it is not older than this plugin; else
 *  `bin` (this root's own). Windows cannot replace a running .exe, and a bridge runs as long as OpenCode: running
 *  `~/.nomo`'s file would stand in the way of every update of that checkout (the updaters move it aside, but
 *  the installed copy needs no such step). An OLDER installed copy is never chosen: nothing an OpenCode-only
 *  user runs would bring it up to date (Claude Code's hooks do, and the self-updater once usage keys exist), so
 *  an updated `~/.nomo` would keep the old engine. A bridge from `bin` starts `desktop-update` when it wants a
 *  helper (engine/src/helper/ownership.rs), which brings the installed copy up to this build. One small read
 *  per bridge start: the install folder's build stamp. PROTO guards a copy of another version. */
function windowsEngine(bin: string): string {
  const local = process.env.LOCALAPPDATA;
  if (local && isAbsolute(local)) {
    const dir = join(local, "Programs", "Nomo Desktop");
    const installed = join(dir, "nomo.exe");
    let stamp: string | undefined;
    try { stamp = readFileSync(join(dir, "build-stamp"), "utf8"); } catch { /* none: not a finished install */ }
    if (existsSync(installed) && installedIsCurrent(stamp, PLUGIN_VERSION)) return installed;
  }
  return bin;
}

/** A version's numeric core (`2.5.4+codex.1`, `0.0.0-dev` → [2,5,4], [0,0,0]), as engine/src/base/version.rs
 *  `version_core` reads it; undefined when it is not plain dotted numbers. */
function versionCore(v: string): number[] | undefined {
  const core = v.trim().split("+")[0]!.split("-")[0]!;
  if (!core) return undefined;
  const parts = core.split(".");
  return parts.every((p) => /^\d+$/.test(p)) ? parts.map(Number) : undefined;
}

/** Is the installed copy, whose build stamp (`<version> <build>`) is `stamp`, at least this plugin's version
 *  `mine`? No stamp, or one that cannot be read as a version, is no: this root's own engine always works. A
 *  `mine` that cannot be read (never on a release) leaves the installed copy chosen, as before. */
export function installedIsCurrent(stamp: string | undefined, mine: string): boolean {
  const installed = stamp === undefined ? undefined : versionCore(stamp.trim().split(" ")[0] ?? "");
  if (!installed) return false;
  const own = versionCore(mine);
  if (!own) return true;
  for (let i = 0; i < Math.max(installed.length, own.length); i++) {
    const a = installed[i] ?? 0, b = own[i] ?? 0;
    if (a !== b) return a > b;
  }
  return true;
}

class BridgeProcess implements Bridge {
  private child: ChildProcess | undefined;
  private alive = false;
  /** The bridge does not speak our protocol: never start it again (until OpenCode restarts). */
  private refused = false;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private readonly handlers: ((event: BridgeEvent) => boolean)[] = [];
  private users = 0;
  private buffer = "";
  private dropping = false;
  private reviveMs = REVIVE_FIRST_MS;
  hello: Promise<HelloReply | null> = Promise.resolve(null);
  /** This child's hello went unanswered for REQUEST_TIMEOUT_MS: a bridge that started but was slow, not a
   *  missing or unpaired one (`connect`). */
  helloTimedOut = false;

  constructor(private readonly helloRequest: Record<string, unknown>) {}

  /** Spawn (or respawn) the child and say hello first: the bridge answers requests in order. */
  start(): Promise<HelloReply | null> {
    this.alive = false;
    this.buffer = "";
    this.dropping = false;
    this.helloTimedOut = false;
    try {
      const [cmd, ...args] = bridgeArgv();
      // windowsHide: a console program started by a parent without a console (OpenCode 2.x's background
      // service can be one) would open a window of its own.
      const child = spawn(cmd!, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
      this.child = child;
      this.alive = true;
      child.on("error", () => this.died(child));
      child.on("exit", () => this.died(child));
      child.stdin?.on("error", () => { /* EPIPE: the exit handler cleans up */ });
      child.stdout?.setEncoding("utf8");
      child.stdout?.on("data", (chunk: string) => this.read(chunk));
      // Never keep OpenCode's event loop alive for our sake.
      child.unref();
      (child.stdout as { unref?: () => void } | null)?.unref?.();
      (child.stdin as { unref?: () => void } | null)?.unref?.();
    } catch {
      this.alive = false;
      return (this.hello = Promise.resolve(null));
    }
    this.hello = this.request("hello", { proto: PROTO, ...this.helloRequest }).then((r) => {
      if (!r || (typeof r.error === "string" && r.error !== "proto")) return null;
      if (r.error === "proto" || r.proto !== PROTO) {
        // The bridge traced its own refusal; a bridge that answered in another protocol is told here.
        if (r.error !== "proto") this.trace({ event: "oc-proto", plugin: PROTO, bridge: typeof r.proto === "number" ? r.proto : null });
        this.refused = true;
        protoRefused = true;
        try { this.child?.stdin?.end(); } catch { /* gone */ }
        return null;
      }
      if (r.paired === true) this.reviveMs = REVIVE_FIRST_MS;
      return {
        paired: r.paired === true,
        ...(typeof r.machine === "string" ? { machine: r.machine } : {}),
        ...(typeof r.version === "string" ? { version: r.version } : {}),
      };
    });
    return this.hello;
  }

  private died(child: ChildProcess): void {
    if (this.child !== child || !this.alive) return; // `error` and `exit` can both report one death
    this.alive = false;
    for (const [, p] of this.pending) { if (p.timer) clearTimeout(p.timer); p.resolve(null); }
    this.pending.clear();
    if (this.users === 0 || this.refused) return; // released (its stdin was closed) or never again
    const timer = setTimeout(() => this.revive(), this.reviveMs);
    (timer as { unref?: () => void }).unref?.();
    this.reviveMs = Math.min(this.reviveMs * 2, REVIVE_MAX_MS);
  }

  private read(chunk: string): void {
    let rest = chunk;
    for (;;) {
      const nl = rest.indexOf("\n");
      if (nl < 0) {
        if (!this.dropping) this.buffer += rest;
        if (this.buffer.length > LINE_MAX) this.kill(); // a bridge that floods is not ours to trust
        return;
      }
      const line = this.buffer + rest.slice(0, nl);
      rest = rest.slice(nl + 1);
      this.buffer = "";
      if (line.length > 0) this.message(line);
    }
  }

  private message(line: string): void {
    let m: Record<string, unknown>;
    try {
      const parsed = JSON.parse(line) as unknown;
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return;
      m = parsed as Record<string, unknown>;
    } catch { return; }
    if (typeof m.id === "number") {
      const p = this.pending.get(m.id);
      if (!p) return;
      this.pending.delete(m.id);
      if (p.timer) clearTimeout(p.timer);
      p.resolve(m); // an `error` answer is the caller's to read (hello's `proto`), else it counts as none
      return;
    }
    const event = toEvent(m);
    if (!event) return;
    for (const handler of [...this.handlers]) {
      try { if (handler(event)) return; } catch { /* one instance's bug must not starve the others */ }
    }
  }

  private kill(): void {
    try { this.child?.kill("SIGKILL"); } catch { /* gone */ }
    if (this.child) this.died(this.child);
  }

  private write(message: Record<string, unknown>): boolean {
    if (!this.alive || !this.child?.stdin) return false;
    const line = JSON.stringify(message);
    if (Buffer.byteLength(line, "utf8") > LINE_MAX) return false;
    try { this.child.stdin.write(`${line}\n`); return true; } catch { return false; }
  }

  /** A request whose `error` answer means "no answer". */
  private async ask(type: string, body: Record<string, unknown>, timeout = true): Promise<Record<string, unknown> | null> {
    const r = await this.request(type, body, timeout);
    return r && typeof r.error !== "string" ? r : null;
  }

  /** One request with a reply. `timeout: false` for a hold, which is unbounded by design. */
  private request(type: string, body: Record<string, unknown>, timeout = true): Promise<Record<string, unknown> | null> {
    const id = this.nextId++;
    return new Promise((resolve) => {
      const p: Pending = { resolve };
      this.pending.set(id, p);
      if (!this.write({ type, id, ...body })) {
        this.pending.delete(id);
        resolve(null);
        return;
      }
      if (timeout) {
        p.timer = setTimeout(() => {
          this.pending.delete(id);
          if (type === "hello") this.helloTimedOut = true;
          resolve(null);
          this.kill();
        }, REQUEST_TIMEOUT_MS);
        (p.timer as { unref?: () => void }).unref?.();
      }
    });
  }

  async send(dir: string | undefined, frame: BridgeFrame, extra?: Record<string, unknown>): Promise<SendReply | null> {
    await this.hello;
    const r = await this.ask("send", { ...(dir !== undefined ? { dir } : {}), frame, ...(extra ? { extra } : {}) });
    return r ? { delivered: r.delivered === true, sealed: r.sealed === true } : null;
  }

  async hold(request: HoldRequest): Promise<HoldReply | null> {
    await this.hello;
    const r = await this.ask("hold", { ...request }, false);
    return r ? { line: typeof r.line === "string" ? r.line : null, granted: r.granted === true, delegated: r.delegated === true } : null;
  }

  cancel(requestId: string): void { this.write({ type: "cancel", requestId }); }

  async resolve(requestId: string): Promise<boolean> {
    await this.hello;
    return (await this.ask("resolve", { requestId }))?.ok === true;
  }

  async receipt(sessionId: string, mid: string, state: "d" | "x"): Promise<boolean> {
    await this.hello;
    return (await this.ask("receipt", { sessionId, mid, state }))?.ok === true;
  }

  async take(sessionId: string): Promise<TakeReply | null> {
    await this.hello;
    const r = await this.ask("take", { sessionId });
    if (!r || !Array.isArray(r.replies)) return null;
    const replies = (r.replies as unknown[]).flatMap((m) => {
      const x = m as { mid?: unknown; text?: unknown } | null;
      return typeof x?.mid === "string" && x.mid.length > 0 && typeof x.text === "string" ? [{ mid: x.mid, text: x.text }] : [];
    });
    return { interrupt: r.interrupt === true, replies };
  }

  trace(event: Record<string, unknown>): void { this.write({ type: "trace", event }); }

  subscribe(handler: (event: BridgeEvent) => boolean): () => void {
    this.handlers.push(handler);
    return () => { const i = this.handlers.indexOf(handler); if (i >= 0) this.handlers.splice(i, 1); };
  }

  revive(): void { if (!this.alive && !this.refused && this.users > 0) void this.start(); }

  retain(): void { this.users += 1; }

  release(): void {
    this.users = Math.max(0, this.users - 1);
    if (this.users > 0) return;
    if (shared === this) shared = undefined;
    try { this.child?.stdin?.end(); } catch { /* gone */ }
  }
}

function toEvent(m: Record<string, unknown>): BridgeEvent | undefined {
  const s = (v: unknown): v is string => typeof v === "string" && v.length > 0;
  if (m.type === "pending" && s(m.sessionId)) return { type: "pending", sessionId: m.sessionId };
  if (m.type === "helper" && typeof m.ok === "boolean") return { type: "helper", ok: m.ok };
  return undefined;
}

/** The server-wide bridge, started by the first instance that asks. */
let shared: BridgeProcess | undefined;
/** Some bridge refused our protocol: every instance stays inert until OpenCode restarts (no retry, no
 *  second trace line). */
let protoRefused = false;

/** Connect one plugin instance: start the shared bridge if none is running, and say who we are.
 *  Resolves the bridge, or null when no bridge could answer (the instance then stays inert, exactly like an
 *  unpaired machine). An unpaired answer releases the bridge again.
 *
 *  A hello that TIMED OUT is not "no bridge" (NOM-264): the child started and was killed as wedged (a cold
 *  start on a loaded machine), so the instance stays attached and the bridge's revive timer (and every
 *  event) starts it again. Read as unpaired, it left this OpenCode without Nomo until it was restarted.
 *  A child that died before answering (no engine for this system) still leaves the instance inert, so an
 *  engine-less machine is never asked to start one again per event. */
export async function connect(hello: { controls?: string[] }): Promise<{ bridge: Bridge } | null> {
  if (protoRefused) return null;
  try {
    const bridge = shared ?? new BridgeProcess({
      pid: process.pid, ppid: process.ppid, version: PLUGIN_VERSION,
      ...(hello.controls ? { controls: hello.controls } : {}),
    });
    if (!shared) { shared = bridge; void bridge.start(); }
    bridge.retain();
    const reply = await bridge.hello;
    if (reply?.paired || (reply === null && bridge.helloTimedOut && !protoRefused)) return { bridge };
    bridge.release();
    return null;
  } catch {
    return null;
  }
}

// This bundle's version, injected by build.ts as a compile-time define (`__NOMO_VERSION__`, the same stamp as
// every dist bundle); told to the bridge in hello.
declare const __NOMO_VERSION__: string | undefined;
const PLUGIN_VERSION: string = typeof __NOMO_VERSION__ === "string" ? __NOMO_VERSION__ : "0.0.0-dev";
