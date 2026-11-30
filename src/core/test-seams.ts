// test-seams — the explicit test switches of plan §6.3, in one place.
//
// Each switch is read from the environment ONCE, at start-up, and does nothing when its variable is
// unset or empty. No real install sets any of them; the behaviour suite (spec/) sets them per process.
// The Rust engine reads the same names, so the suite runs unchanged against both engines.
//
//   NOMO_TEST_NOW_MS=<ms>            "now" starts at <ms> for this process and then advances in real time
//   NOMO_POLL_MS=<ms>                the helper's sweep interval (default 5000)
//   NOMO_IDLE_GRACE_MS=<ms>          the helper's idle exit (default 1_800_000)
//   NOMO_NO_SERVICES=a,b             start the helper without: lan, bridge, activity, presence
//   NOMO_HOLD_POLL_MS=<ms>           a hold's decision poll (default 3000); the hold's other waits scale with
//                                    it: poll jitter 500, re-ask delay 4000, POST retry pause 1000
//   NOMO_TIME_SCALE=<0..1>           multiplies the helper's background intervals (default 1): presence
//                                    check 5 s / refresh 60 s / min gap 27 s, activity kick 1 h / re-pair
//                                    tick 60 s, LAN answer echo 5 s, Antigravity settle tick 10 s, Codex
//                                    reconnect back-off (bridge 5 s base, 300 s cap), LAN answer TTL 120 s,
//                                    LAN finished-session frame grace 60 s, LAN host-hint refresh 300 s,
//                                    resend/heartbeat back-off cap 60 s, waiting-beat clock 5 s, Codex
//                                    daemon-start cooldown 300 s; in the OpenCode bridge: watchdog trust
//                                    window 60 s, idle-guard interval 15 s; in the plugin: window-watcher
//                                    poll 10 s
//   NOMO_TEST_PLATFORM=<platform>    terminal focus's platform gate reads <platform> instead of
//                                    process.platform (default: process.platform)
//   NOMO_RUNTIME_CANDIDATES=<a:b:…>  the fixed runtime candidates tried after PATH, colon-separated, in
//                                    plugin/scripts/run.sh (default
//                                    ~/.bun/bin/bun, /opt/homebrew/bin/bun, /usr/local/bin/bun,
//                                    /opt/homebrew/bin/node, /usr/local/bin/node, /usr/bin/node). A path
//                                    that does not exist means "none"
//   NOMO_TEST_NUMBERED_PROMPT=1      the installer (bin/nomo-ai.mjs) picks with its numbered fallback prompt,
//                                    as on a terminal that cannot go raw (default: the arrow picker)
//   NOMO_APPROVE_HOLD_DEADLINE_MS=<ms> the Antigravity / Devin approve hold's deadline (default 85_800_000);
//   NOMO_APPROVE_ENTRY_CAP_MS=<ms>   …and the approve entry's own hard cap (default 86_100_000). Both can
//                                    only be lowered
//   NOMO_TEST_WATCHDOG_CHECK_LOG=<f> the OpenCode bridge appends one line to <f> per full watchdog check
//                                    (ensureWatchdog: pidfile + identity); default: no log
//   NOMO_TEST_OPENCODE_BRIDGE=<bin>  the OpenCode plugin starts `<bin> opencode-bridge` instead of its root's
//                                    bin/nomo-<platform> (a unit test's fake bridge, a case's stand-in);
//                                    read by src/opencode/bridge.ts, which imports nothing from here
//   NOMO_TEST_HOSTNAME=<name>        os.hostname() for the machine-name fallback (default os.hostname())
//   NOMO_TEST_WRITE_GATE=<file>      a hook that confirmed a helper and is about to write its outbox frame
//                                    creates <file>, then waits while it exists (at most 10 s) — so a case
//                                    can stop the helper in that window (default: no pause)
//   NOMO_TEST_HOLD_GATE=<file>       an approval hold about to POST its first card creates <file>, then waits
//                                    while it exists (at most 10 s) — so a case can land a signal between
//                                    stdin and the card (default: no pause)
//   NOMO_TEST_COURIER_GATES=<dir>    the courier pauses while <dir>/plan exists (between listing the outbox and
//                                    planning), while <dir>/lock exists (before a session-lock attempt) and
//                                    while <dir>/sweep exists (in the helper loop, right before the sweep),
//                                    writing <dir>/<point>.waiting while paused and removing it once that step
//                                    has run (at most 10 s per pause) — so a case can force two couriers'
//                                    interleaving (default: no pause)
//   NOMO_TEST_LAN_GATES=<dir>        the LAN frame store's pass pauses after listing sessions/ while <dir>/pass
//                                    exists, writing <dir>/pass.waiting until the pass is over (at most 10 s
//                                    per pause) — so a case can hold a pass in flight across a re-pair
//                                    (default: no pause)
//   NOMO_CODEX_REQUIREMENTS_PATH=<p> the Codex requirements.toml the prompt-user gate reads
//                                    (default /etc/codex/requirements.toml)
//   NOMO_TEST_PROC_TAG=<tag>         whole-process-table scans (Codex TUI discovery and locate, the Codex
//                                    desktop-app lookup, herdr clients) see only processes whose command
//                                    line starts with "<tag> ", tag removed; a single process's command line
//                                    (pidCommand) loses a leading tag too. The suite tags its stand-ins per
//                                    sandbox, so a real (untagged) helper never mistakes one for an agent and
//                                    concurrent cases never see each other
//   NOMO_TEST_UID=<uid>              the outbox's state-dir owner check (outboxDirProblem) compares the
//                                    state dir, outbox/ and outbox-locks/ against <uid> instead of this
//                                    process's own uid — so a case can stand for a state dir another user
//                                    owns without root (default: process.getuid())
//   cc-watchdog --sweep-once         (argv, not env) one loop iteration, drain the outbox, exit 0
//
// Scaling seams only ever shorten WAITS (intervals, back-offs, delays). Request timeouts and age gates
// (24 h stale, 30 min idle reap, 6 h upload, 2 s POST timeout) are never scaled; cases back-date fixture
// files for those.
//
// PORTABILITY: no Bun APIs (the bundle also runs under node).

import { existsSync, rmSync, writeFileSync } from "node:fs";
import { hostname as osHostname } from "node:os";

type Env = Record<string, string | undefined>;

/** A millisecond setting from the environment, or `fallback` when unset, empty, negative or not a number. */
export function envMs(name: string, fallback: number, env: Env = process.env): number {
  const raw = env[name];
  if (raw === undefined || raw.trim() === "") return fallback;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 0 ? n : fallback;
}

/** NOMO_HOLD_POLL_MS as a factor of the production 3000 ms poll (1 when unset or invalid). */
export function holdScale(env: Env = process.env): number {
  const ms = envMs("NOMO_HOLD_POLL_MS", 3000, env);
  return ms > 0 ? ms / 3000 : 1;
}

/** NOMO_TIME_SCALE: a factor in (0, 1], 1 when unset or out of range (it can only speed things up). */
export function timeScale(env: Env = process.env): number {
  const raw = env.NOMO_TIME_SCALE;
  const n = raw === undefined || raw.trim() === "" ? NaN : Number(raw);
  return n > 0 && n <= 1 ? n : 1;
}

/** `ms` times a factor, whole and at least 1 ms. With factor 1 it is `ms` exactly. */
export function scaled(ms: number, factor: number): number {
  return factor === 1 ? ms : Math.max(1, Math.round(ms * factor));
}

/** A deadline that a seam may only LOWER: `envMs(name, fallback)` capped at `fallback`. */
export function lowerOnlyMs(name: string, fallback: number, env: Env = process.env): number {
  return Math.min(envMs(name, fallback, env), fallback);
}

/** NOMO_TEST_PLATFORM, else `process.platform`. */
export function platform(env: Env = process.env): string {
  return env.NOMO_TEST_PLATFORM?.trim() || process.platform;
}

/** NOMO_RUNTIME_CANDIDATES split on ":", else `fallback` (the production list). */
export function runtimeCandidates(fallback: string[], env: Env = process.env): string[] {
  const raw = env.NOMO_RUNTIME_CANDIDATES;
  return raw === undefined || raw.trim() === "" ? fallback : raw.split(":").filter(Boolean);
}

const HOSTNAME_OVERRIDE = process.env.NOMO_TEST_HOSTNAME?.trim();
/** `os.hostname()`, or NOMO_TEST_HOSTNAME when set. Same signature, so call sites only swap the import. */
export function hostname(): string {
  return HOSTNAME_OVERRIDE || osHostname();
}

/** NOMO_TEST_WRITE_GATE: when `file` is set, create it and wait while it exists (at most 10 s). */
export async function writeGate(file: string | undefined = process.env.NOMO_TEST_WRITE_GATE): Promise<void> {
  if (!file) return;
  try { writeFileSync(file, ""); } catch { return; }
  for (const until = Date.now() + 10_000; existsSync(file) && Date.now() < until;) await new Promise((r) => setTimeout(r, 20));
}

/** NOMO_TEST_COURIER_GATES: pause at `point` while `<dir>/<point>` exists (at most 10 s), with
 *  `<dir>/<point>.waiting` on disk meanwhile. Returns the callback that removes the marker once the guarded
 *  step has run. A no-op when unset or when the gate file is absent. */
export async function courierGate(point: "plan" | "lock" | "sweep", dir: string | undefined = process.env.NOMO_TEST_COURIER_GATES): Promise<() => void> {
  return pauseAtGate(dir, point);
}

/** NOMO_TEST_LAN_GATES: the LAN frame store's pass pauses after listing `sessions/` while `<dir>/pass`
 *  exists (at most 10 s), with `<dir>/pass.waiting` on disk until the pass is over (call the returned
 *  callback). A no-op when unset or when the gate file is absent. */
export async function lanGate(point: "pass", dir: string | undefined = process.env.NOMO_TEST_LAN_GATES): Promise<() => void> {
  return pauseAtGate(dir, point);
}

async function pauseAtGate(dir: string | undefined, point: string): Promise<() => void> {
  const none = (): void => {};
  if (!dir || !existsSync(`${dir}/${point}`)) return none;
  const marker = `${dir}/${point}.waiting`;
  try { writeFileSync(marker, ""); } catch { return none; }
  for (const until = Date.now() + 10_000; existsSync(`${dir}/${point}`) && Date.now() < until;) await new Promise((r) => setTimeout(r, 10));
  return () => { try { rmSync(marker, { force: true }); } catch { /* a test seam: best-effort */ } };
}

/** The helper services NOMO_NO_SERVICES switches off (lower-cased names; empty when unset). */
export function disabledServices(env: Env = process.env): ReadonlySet<string> {
  return new Set((env.NOMO_NO_SERVICES ?? "").split(",").map((s) => s.trim().toLowerCase()).filter(Boolean));
}

/** NOMO_TEST_PROC_TAG: the tag the behaviour suite puts in front of its stand-in processes' command lines
 *  (`<tag> /opt/bin/codex`), or undefined when unset or blank. A tagged process never looks like a real
 *  agent to an untagged (real) helper: its argv[0] is the tag. */
export function procTag(env: Env = process.env): string | undefined {
  const t = env.NOMO_TEST_PROC_TAG?.trim();
  return t ? t : undefined;
}

/** A `ps -axo pid=,tty=,args=` table as a tagged helper sees it: only the rows whose command line starts
 *  with `<tag> `, with the tag removed. The table as is when `tag` is undefined. Pure. */
export function tagScopedTable(table: string, tag: string | undefined): string {
  if (tag === undefined) return table;
  const out: string[] = [];
  for (const line of table.split("\n")) {
    const m = /^(\s*\d+\s+\S+\s+)(.*)$/.exec(line);
    if (m && m[2]!.startsWith(`${tag} `)) out.push(m[1]! + m[2]!.slice(tag.length + 1));
  }
  return out.join("\n");
}

/** One process's command line as a tagged helper sees it: the tag removed when present. Pure. */
export function untagCommand(command: string, tag: string | undefined): string {
  return tag !== undefined && command.startsWith(`${tag} `) ? command.slice(tag.length + 1) : command;
}

/** NOMO_TEST_NOW_MS: shift `Date.now()` so it reads <ms> at this moment and keeps ticking from there.
 *  It moves rather than freezes because the engine measures timeouts and deadlines with Date.now(); a
 *  frozen clock would turn every "wait until" loop into a hang. Only `Date.now()` moves (`new Date()`
 *  with no argument is not used for decisions anywhere in the engine). Returns whether it installed. */
export function installTestClock(env: Env = process.env, clock: { now: () => number } = Date): boolean {
  const raw = env.NOMO_TEST_NOW_MS;
  if (raw === undefined || raw.trim() === "") return false;
  const start = Number(raw);
  if (!Number.isFinite(start) || start <= 0) return false;
  const realNow = clock.now.bind(clock);
  const offset = start - realNow();
  clock.now = () => realNow() + offset;
  return true;
}

/** NOMO_TEST_UID as a uid, or undefined when unset, blank or not a non-negative integer. */
export function testUid(env: Env = process.env): number | undefined {
  const raw = env.NOMO_TEST_UID?.trim();
  if (!raw || !/^\d+$/.test(raw)) return undefined;
  return Number(raw);
}
