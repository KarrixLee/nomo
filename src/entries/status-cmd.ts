// status-cmd — one-glance health readout for the agent → phone bridge.
//
// IT LEADS WITH THE AGENT THAT ASKED. The three launch blocks (plugin/commands/status.md,
// plugin/codex-skills/nomo-status/SKILL.md, plugin/opencode-commands/nomo-status.md) each pass their
// own agent name as argv[2], because the command cannot otherwise know. Without it this printed every
// agent's internals at everyone — four lines of Codex hook-trust at a user sitting in Claude Code, who
// reasonably read that as "why am I looking at Codex?". So: machine-wide facts first (they are true
// whoever asked), then the caller's own section, then the other agents collapsed to one line each.
//
// NOT CENSORSHIP — PROPORTION. A genuine misconfiguration in another agent (the Codex double-fire, an
// untrusted hook set) still prints in full, with its fix, in the collapsed view: it is a real problem
// and any user on the machine can go fix it. What the collapsed view drops is CAPABILITY detail
// (plugin/trust counts, the Plan-answer bridge) that only means something to a reader sitting in that
// agent — and it says which command to run there to get it back.
//
// NO ARGUMENT still prints everything, in the same order — an older command file that predates the
// argument, or a hand-run bundle, must not lose information.
//
// Interactive command (see pair.ts's output contract): pure sequential stdout, exit 0 always —
// "not paired" is information, not an error.
//
// PORTABILITY: bun AND node >= 18 (after Task 2.3 bundles it) — no Bun.* APIs.

import { readdir, readFile, stat } from "node:fs/promises";
import { dirname, join } from "node:path";
import { antigravityAdapter, claudeAdapter, codexAdapter, cursorAdapter, devinAdapter, opencodeAdapter } from "../core/adapter";
import { devinInstallerActive, devinPluginInstalled, devinPluginLockPath } from "../core/devin";
import {
  AgentKind, ANTIGRAVITY_HOOK_MARKER, antigravityConfigDir, CC_DIR, CODEX_HOOK_MARKER, codexAppServerSocketAvailable, codexHome, CURSOR_HOOK_MARKER, cursorHome, DEVIN_HOOK_MARKER, devinConfigDir, flagExists,
  isFreeMode, LAST_SEND_PATH, lanBlockedByFreeMode, localApprovalsState, NO_HOLD_PATH, parseConfig, parsePendingConfig, pidAlive,
  opencodeStubPaths, opencodeStubTarget, PLUGIN_VERSION, SESSION_TRACE_PATH, SESSIONS_DIR,
  WATCHDOG_PID_PATH,
} from "../core/shared";
import { terminalCommand } from "../core/terminal-command";
import { outboxStatus } from "../core/outbox";

/** Where a GLOBAL OpenCode plugin stub lives — see core/shared's opencodeStubPaths for the two
 *  directory names and why both are read.
 *
 *  WHY THIS READOUT NEEDS IT AT ALL. OpenCode is the one agent with no hooks to count and no
 *  transcript directory to date, so before this its ONLY evidence was a liveness stamp — and an
 *  installed-but-never-restarted OpenCode (the stamp is new in 2.1.16, and plugins import once at
 *  server start) was indistinguishable from one that was never installed. Status then said nothing at
 *  all about it, which is the same confusion this whole readout exists to end, just relocated.
 *
 *  GLOBAL SCOPE ONLY. `opencode-install.sh --project` writes into `<project>/.opencode`, and this
 *  command has no project context to look in — a project-scope install simply falls back to the
 *  stamp, exactly as before. */

/** Native Codex plugin hook declarations in plugin/hooks/codex-hooks.json. Keep the status denominator
 *  in lockstep with the manifest; SessionEnd is the seventh entry and records terminal history, and
 *  PreCompact / PostCompact / Interrupt (NOM-67) make ten. An install that trusted the first seven
 *  reads 7/10 until the user re-opens /hooks — Codex skips a new hook until it is trusted. */
const CODEX_PLUGIN_HOOK_COUNT = 10;

export interface StatusDeps {
  print?: (line: string) => void;
  /** The hook runtime as [name, version]; defaults to the one running this command. */
  runtime?: [string, string];
  /** WHICH AGENT ASKED — the whole point of the argument the three launch blocks now pass. That agent
   *  gets its own labelled section directly under the machine-wide facts; the others collapse to one
   *  line each (plus any genuine problem, which is never hidden — see renderOther). Undefined is the
   *  no-argument contract: no agent is the subject, so every agent is rendered in full, as before. */
  audience?: AgentKind;
  configPath?: string;
  lastSendPath?: string;
  sessionsDir?: string;
  watchdogPidPath?: string;
  /** The session trace the LAN readout is distilled from; defaults to `<CC_DIR>/session-trace.log`.
   *  Injected so a test can point it at a temp file instead of the developer's live trace. */
  sessionTracePath?: string;
  /** Path to codex's hooks.json; defaults to `<CODEX_HOME>/hooks.json`. Injected so a test can point
   *  it at a temp file instead of the real ~/.codex. */
  codexHooksPath?: string;
  /** Path to codex's config.toml; defaults to `<CODEX_HOME>/config.toml` (same dir as hooks.json).
   *  Injected so a test can point it at a temp file instead of the real ~/.codex. */
  codexConfigPath?: string;
  /** Where codex's rollout transcripts live; defaults to `<CODEX_HOME>/sessions`. The newest
   *  `rollout-*.jsonl` under here dates the last codex session activity for the hooks-not-firing check. */
  codexSessionsDir?: string;
  /** Where claude's session transcripts live; defaults to `~/.claude/projects`. The newest `*.jsonl`
   *  under here dates the last claude session activity for the hooks-not-firing check. */
  claudeProjectsDir?: string;
  /** Per-agent hook-liveness stamp paths; default to `<CC_DIR>/last-hook-{codex,claude}`. Injected so a
   *  test can point them at temp files. */
  lastHookCodexPath?: string;
  lastHookClaudePath?: string;
  /** Whether the shared Codex app-server control socket is reachable. Tests inject this to avoid
   * touching the user's daemon; production defaults to a bounded connect to the standard Unix socket
   * (a stat cannot tell a live daemon from the socket file a dead one left behind). */
  codexAppServerAvailable?: () => Promise<boolean>;
  /** Where the OpenCode plugin stamps its liveness (defaults to `<CC_DIR>/last-hook-opencode`). */
  lastHookOpencodePath?: string;
  /** Candidate paths for the global OpenCode plugin stub (see opencodeStubPaths). Injected so a test
   *  can point them at a temp dir instead of the developer's real ~/.config/opencode. */
  opencodeStubPaths?: string[];
  /** The local remote-approvals escape-hatch flag (`<CC_DIR>/no-hold`). Its presence means permission
   *  prompts stay in the terminal and never reach the phone — the single commonest reason a user
   *  reports "my phone never asked me". Injected so a test can point it at a temp file. */
  noHoldPath?: string;
  /** The free-mode marker (`<CC_DIR>/free-mode`); tests point it at a temp file. */
  freeModePath?: string;
  /** The installer's short-command record (see terminalCommand); tests point it at a temp file. */
  shortCommandPath?: string;
  /** Cursor's user-level hooks.json (defaults to `<cursorHome>/hooks.json`), its transcripts dir and
   *  its liveness stamp. Injected so a test never reads the developer's real ~/.cursor. */
  cursorHooksPath?: string;
  cursorProjectsDir?: string;
  lastHookCursorPath?: string;
  /** Antigravity's global hooks.json and liveness stamp — injected so a test never reads ~/.gemini. */
  antigravityHooksPath?: string;
  lastHookAntigravityPath?: string;
  /** Devin's user config.json, plugin lock.json and liveness stamp — injected so a test never reads
   *  ~/.config/devin or ~/.local/share/devin. */
  devinConfigPath?: string;
  devinPluginLockPath?: string;
  lastHookDevinPath?: string;
  isAlive?: (pid: number) => boolean;
  now?: () => number;
  /** Beginner mode (`--plain`, what Antigravity's /nomo-status runs): instead of the readout, a few
   *  plain-language lines — the state, then at most one next step per problem. */
  plain?: boolean;
}

// --- presentation ------------------------------------------------------------------------------
//
// A terminal readout read by someone who is ALREADY confused, so the shape is fixed by the questions
// they actually arrive with, in the order they arrive:
//   1. is my phone connected to this computer at all?   → the Phone row
//   2. is this computer sending anything?               → the Delivery row
//   3. is the agent I am sitting in working?            → the caller's own section, Hooks row
//   4. why can't I see a session on my phone?           → that section's Sessions row
//   5. why didn't I get a permission prompt?            → the Approvals row
// Anything healthy costs ONE line. Anything broken costs a `!` line naming it in plain language plus a
// `→` line naming the command that fixes it — the fix is the point, not the diagnosis. Nothing prints
// a checkmark: a calm machine should be short, not decorated.

/** Per-agent presentation: display name, and the commands THIS reader can actually type. The command
 *  prefixes genuinely differ per host (`/nomo-cc:pair` vs `$nomo-pair` vs `/nomo-pair`), and telling a
 *  Codex user to run a Claude slash command is exactly the confusion this rewrite is about. A local
 *  3-row table rather than four more members on AgentAdapter — this file is the only consumer. */
const AGENT_UI: Record<AgentKind, { name: string; pair: string; approvalsOn: string; status: string }> = {
  claude: { name: "Claude Code", pair: "/nomo-cc:pair", approvalsOn: "/nomo-cc:approvals on", status: "/nomo-cc:status" },
  codex: { name: "Codex", pair: "$nomo-pair", approvalsOn: "$nomo-approvals on", status: "$nomo-status" },
  opencode: { name: "OpenCode", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" },
  // Cursor has no approvals command (v1 is read-only), but the Approvals row is machine-wide — so a
  // Cursor reader who sees it PAUSED is pointed at an agent that does have the switch.
  cursor: { name: "Cursor", pair: "/nomo-pair", approvalsOn: "/nomo-cc:approvals on (in Claude Code — Cursor sessions are read-only)", status: "/nomo-status" },
  // Antigravity's own /nomo-* skills (the "nomo" plugin the installer puts in ~/.gemini/config/plugins).
  antigravity: { name: "Antigravity", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" },
  // Devin via `nomo-ai --devin`: the user-level /nomo-* skills devin-install.mjs writes to
  // ~/.config/devin/skills. The native plugin's skills are DEVIN_PLUGIN_UI below.
  devin: { name: "Devin", pair: "/nomo-pair", approvalsOn: "/nomo-approvals on", status: "/nomo-status" },
};

/** Devin with the native plugin (and no nomo-ai checkout): the plugin's own /nomo:* skills. */
const DEVIN_PLUGIN_UI = { name: "Devin", pair: "/nomo:pair", approvalsOn: "/nomo:approvals on", status: "/nomo:status" };

/** Fixed order, so two runs on the same machine never disagree about where to look. */
const AGENT_ORDER: AgentKind[] = ["claude", "codex", "opencode", "cursor", "antigravity", "devin"];

/** Value column. Top-level rows pad the label to it; an agent's rows indent 2 and pad to it minus 2,
 *  so every value on the screen starts in the same column and the eye can run straight down it. Wide
 *  enough for the longest label that can appear in the narrower nested position ("Claude Code"). */
const VALUE_COL = 14;
const row = (label: string, value: string): string => `${label.padEnd(VALUE_COL)}${value}`;
const subRow = (label: string, value: string): string => `  ${label.padEnd(VALUE_COL - 2)}${value}`;
/** A continuation line (a `!` problem or its `→` fix) under whichever row it belongs to. */
const cont = (text: string): string => `${" ".repeat(VALUE_COL)}${text}`;

/** One agent's health, gathered once and rendered two ways: in full when it is the caller's own agent
 *  (or nobody's), and collapsed to a single line + its problems when it is somebody else's. */
interface AgentReport {
  kind: AgentKind;
  /** Whether this agent has left ANY trace on this computer (a session record, a liveness stamp, a
   *  Codex plugin section). A Claude-only machine should not be told about OpenCode at all. */
  present: boolean;
  /** The liveness row: its LABEL (OpenCode has no hooks — it loads one resident plugin module, and
   *  calling its row "Hooks" would teach a confused user something untrue) and its value. */
  hooksLabel: string;
  hooks: string;
  /** The Sessions row's value — "why can't I see a session on my phone". Already phrased against the
   *  machine total, because "Tracked sessions: 4" told a Claude Code user nothing about their own. */
  sessions: string;
  /** The raw count behind it. The collapsed one-line view drops the Sessions half entirely at zero —
   *  "no activity yet · no sessions" says one thing twice and crowds out the part that matters. */
  sessionCount: number;
  /** Rows that only matter to a reader sitting IN this agent (Codex's plugin/trust state, its Plan
   *  answer bridge). Suppressed in the collapsed view — they are capability, not fault. */
  detail: [label: string, value: string][];
  /** Genuine misconfigurations. Rendered in BOTH views: a Codex double-fire is a real problem and a
   *  Claude Code user is exactly who is able to go fix it. */
  problems: { what: string; fix?: string }[];
}

/** The caller's own agent (or, with no argument, every agent): the full section. */
function renderOwn(r: AgentReport, heading: string, print: (l: string) => void): void {
  print("");
  print(heading);
  print(subRow(r.hooksLabel, r.hooks));
  print(subRow("Sessions", r.sessions));
  for (const [label, value] of r.detail) print(subRow(label, value));
  for (const p of r.problems) {
    print(cont(`! ${p.what}`));
    if (p.fix) print(cont(`→ ${p.fix}`));
  }
}

/** Somebody else's agent: one line, plus any problem (never hidden) and a pointer to that agent's own
 *  status for the detail this view dropped. */
function renderOther(r: AgentReport, print: (l: string) => void, statusCmd: string): void {
  const ui = AGENT_UI[r.kind];
  print(subRow(ui.name, r.sessionCount > 0 ? `${r.hooks} · ${r.sessions}` : r.hooks));
  for (const p of r.problems) {
    print(cont(`! ${p.what}`));
    if (p.fix) print(cont(`→ ${p.fix}`));
  }
  if (r.problems.length > 0) print(cont(`→ full detail: run ${ui.status} inside ${ui.name}, or ${statusCmd}`));
}

/** How many hook events in a codex hooks.json register OUR command (grepping for CODEX_HOOK_MARKER
 *  inside each event's matcher-group handler commands). 0 → not installed. Tolerant of any malformed
 *  shape (returns 0) — this is a health glance, never a hard parse. */
export function countCodexHookEvents(raw: string): number {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return 0;
  }
  const hooks = (parsed as Record<string, unknown> | null)?.hooks;
  if (typeof hooks !== "object" || hooks === null) return 0;
  let count = 0;
  for (const groups of Object.values(hooks as Record<string, unknown>)) {
    if (!Array.isArray(groups)) continue;
    const has = groups.some((g) => {
      const handlers = (g as Record<string, unknown> | null)?.hooks;
      return Array.isArray(handlers) && handlers.some((h) => {
        const cmd = (h as Record<string, unknown> | null)?.command;
        return typeof cmd === "string" && cmd.includes(CODEX_HOOK_MARKER);
      });
    });
    if (has) count++;
  }
  return count;
}

/** The native Codex plugin's state, scraped from `<CODEX_HOME>/config.toml`. A naive line-scan — NO
 *  TOML dependency, same spirit as countCodexHookEvents — tolerant of any shape (a malformed file
 *  reads as "not installed"). Reports:
 *    - installed: a `[plugins."nomo@…"]` section is present (Codex records one per added plugin).
 *    - enabled:   true unless that section carries an explicit `enabled = false` (a plugin section
 *                 with no `enabled` key is enabled by default).
 *    - trusted:   how many `[hooks.state."nomo@…"]` section headers exist — Codex writes one (with a
 *                 trusted_hash) per hook it has trust-reviewed, so this is the N-of-CODEX_PLUGIN_HOOK_COUNT
 *                 (10 since NOM-67) trusted count — NOT the legacy config-layer hooks.json's 6.
 *    - ccTrusted: how many `[hooks.state."nomo-cc@…"]` section headers exist — Codex auto-discovers the
 *                 CLAUDE plugin (nomo-cc, hooks/hooks.json) and lets you trust ITS hooks too; when both
 *                 this and `trusted` are >0 every Codex event runs BOTH plugins' hooks (double-fire). */
export function parseCodexPluginState(configToml: string): { installed: boolean; enabled: boolean; trusted: number; ccTrusted: number } {
  let installed = false;
  let enabled = true;
  let trusted = 0;
  let ccTrusted = 0;
  let inPluginSection = false;
  for (const raw of configToml.split("\n")) {
    const line = raw.trim();
    if (line.startsWith("[")) {
      // A new section header ends the nomo plugin section we may have been scanning for `enabled`.
      inPluginSection = line.startsWith("[plugins.\"nomo@");
      if (inPluginSection) installed = true;
      if (line.startsWith("[hooks.state.\"nomo@")) trusted++;
      else if (line.startsWith("[hooks.state.\"nomo-cc@")) ccTrusted++;
      continue;
    }
    if (inPluginSection) {
      const m = line.match(/^enabled\s*=\s*(true|false)\b/);
      if (m) enabled = m[1] === "true";
    }
  }
  return { installed, enabled, trusted, ccTrusted };
}

/** "12s ago" / "5m ago" / "3h ago" / "2d ago" — coarse on purpose; this is a health glance. */
export function humanAge(ms: number): string {
  if (ms < 0) ms = 0;
  const s = Math.floor(ms / 1000);
  if (s < 60) return `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  return `${Math.floor(h / 24)}d ago`;
}

/** Grace: the newest session activity may lead the last hook stamp by up to this much and still read
 *  healthy (the hook fires slightly after the transcript line lands; a 10-min slack absorbs clock skew
 *  and a mid-turn island toggle). Past it, the agent's hooks are silently not firing. */
const HOOK_STALE_MS = 10 * 60 * 1000;
/** Only judge an agent with session activity inside this window — an idle agent's absent/old stamp is
 *  normal, not a fault. */
const HOOK_ACTIVITY_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

/** The hooks-not-firing decision (all args epoch ms; a 0 `sessionMtime`/`hookStamp` is the absent
 *  sentinel). True → recent session activity but a hook stamp that's absent or lagging the newest
 *  session by more than the grace, i.e. the agent's hooks appear to have silently stopped firing.
 *    - no session activity (0)                  → false (nothing to compare)
 *    - newest activity older than the window    → false (idle agent — don't nag)
 *    - recent activity, no stamp                → true  (hook never fired)
 *    - recent activity, stamp lags by > grace   → true
 *    - stamp at/after the newest session         → false (healthy) */
/** What the LAN leg of `nomo status` reports, distilled from the session trace. Pure so the whole
 *  rendering matrix is unit-testable without a socket or a real trace file.
 *
 *  WHY THE TRACE AND NOT NEW STATE. Every fact here is already written to session-trace.log by
 *  core/lan-listener.ts (`bound` at bind, `hint` when the address is attached to a POST, `ok` per
 *  served request, `reject` per refusal). Reading it back costs one file read in a command that
 *  already does several, and adds no writes to the request path. */
export interface LanTraceSummary {
  /** Last successful bind, if any — the listener half. */
  bound?: { ts: number; port: number; lid: string };
  /** Last time this Mac attached its address to a /cc/event POST — the advertise half. */
  hint?: { ts: number; hosts: number };
  /** Last request the phone actually made to us. THE detection signal: its age is how long ago LAN
   *  last demonstrably worked, measured end-to-end on this machine's single clock. */
  served?: { ts: number; op?: string };
  /** Last refusal, so a wrong key / stale lid / unknown pairing does not look like silence. */
  reject?: { ts: number; why?: string };
  /** Last bind failure, when nothing ever bound. */
  bindFailed?: { ts: number; why?: string };
}

/** Fold the trace file (newest line last) into the summary. Unparseable lines are skipped — the file
 *  is append-only from several processes and is truncated at 256 KB mid-stream, so a torn first line
 *  is normal and must never break the command. */
export function parseLanTrace(raw: string): LanTraceSummary {
  const out: LanTraceSummary = {};
  for (const line of raw.split("\n")) {
    if (!line || !line.includes('"lan"')) continue;
    let e: Record<string, unknown>;
    try { e = JSON.parse(line) as Record<string, unknown>; } catch { continue; }
    if (e.event !== "lan" || typeof e.ts !== "number") continue;
    const ts = e.ts;
    switch (e.result) {
      case "bound":
        if (typeof e.port === "number") out.bound = { ts, port: e.port, lid: String(e.lid ?? "") };
        break;
      case "hint":
        out.hint = { ts, hosts: typeof e.hosts === "number" ? e.hosts : 0 };
        break;
      case "ok":
        out.served = { ts, op: typeof e.op === "string" ? e.op : undefined };
        break;
      case "reject":
        out.reject = { ts, why: typeof e.why === "string" ? e.why : undefined };
        break;
      case "bind-failed":
        out.bindFailed = { ts, why: typeof e.why === "string" ? e.why : undefined };
        break;
    }
  }
  return out;
}

/** The LAN rows, as `[row, ...continuations]`. Empty when this machine has no LAN history at all —
 *  LAN is opt-in on the phone and off by default, so a silent section beats a permanent "off" row on
 *  every machine that never uses it.
 *
 *  THE ONE NUMBER THIS EXISTS FOR is `served`: the phone's own arrival, stamped by us. Comparing it
 *  against `hint` splits the delay onto a leg — advertised long ago but never reached = the phone
 *  never got the hint (worker/KV leg) or cannot route to us (network/permission); advertised just now
 *  and not yet reached = simply too early to judge. */
export function renderLanTrace(s: LanTraceSummary, now: number): string[] {
  if (!s.bound && !s.hint && !s.served && !s.bindFailed) return [];
  const lines: string[] = [];
  if (s.bound) {
    lines.push(`listening on port ${s.bound.port} (id ${s.bound.lid.slice(0, 8)}) since ${humanAge(now - s.bound.ts)}`);
  } else if (s.bindFailed) {
    lines.push(`NOT listening — bind failed ${humanAge(now - s.bindFailed.ts)}${s.bindFailed.why ? ` (${s.bindFailed.why})` : ""}`);
  } else {
    lines.push("not listening");
  }
  if (s.served) {
    lines.push(`phone last reached this Mac ${humanAge(now - s.served.ts)}${s.served.op ? ` (${s.served.op})` : ""}`);
  } else if (s.hint) {
    lines.push("phone has NEVER reached this Mac — LAN has not worked yet on this machine");
  }
  if (s.hint) {
    lines.push(`address last advertised ${humanAge(now - s.hint.ts)} (${s.hint.hosts} interface${s.hint.hosts === 1 ? "" : "s"})`);
  } else {
    lines.push("address NEVER advertised — it rides on watchdog POSTs, so this needs an active session");
  }
  if (s.reject && (!s.served || s.reject.ts > s.served.ts)) {
    lines.push(`last request REFUSED ${humanAge(now - s.reject.ts)}${s.reject.why ? `: ${s.reject.why}` : ""}`);
  }
  return lines;
}

export function hooksAppearStale(now: number, sessionMtime: number, hookStamp: number): boolean {
  if (sessionMtime <= 0) return false;
  if (now - sessionMtime > HOOK_ACTIVITY_WINDOW_MS) return false;
  if (hookStamp <= 0) return true;
  return sessionMtime - hookStamp > HOOK_STALE_MS;
}

/** Newest mtime (epoch ms) of any file matching `match` anywhere under `dir` (recursive). 0 when the
 *  directory is absent/empty or nothing matches — the "no activity" sentinel hooksAppearStale keys off.
 *  Tolerant of unreadable dirs/files (a health glance, never a hard walk). */
async function newestFileMtime(dir: string, match: (name: string) => boolean): Promise<number> {
  let entries;
  try {
    entries = await readdir(dir, { withFileTypes: true });
  } catch {
    return 0; // no such dir → no activity
  }
  let newest = 0;
  for (const e of entries) {
    const full = join(dir, e.name);
    if (e.isDirectory()) {
      const m = await newestFileMtime(full, match);
      if (m > newest) newest = m;
    } else if (match(e.name)) {
      try {
        const m = (await stat(full)).mtimeMs;
        if (m > newest) newest = m;
      } catch {
        // unreadable file → skip
      }
    }
  }
  return newest;
}

/** Read an epoch-ms marker file (the hook stamp / last-send text), or 0 when absent/unreadable/blank. */
async function readMsMarker(path: string): Promise<number> {
  try {
    const ts = Number.parseInt((await readFile(path, "utf8")).trim(), 10);
    return Number.isFinite(ts) && ts > 0 ? ts : 0;
  } catch {
    return 0;
  }
}

/** Print the status block. Returns an exit code (always 0). */
/** CVE-2026-111497 (brotli decompression): bun 1.4.2/1.4.3 are vulnerable and 1.4.4 fixes it, so any
 *  bun below 1.4.4 is flagged; node is flagged only on the 22.x line below 22.23.4 (the one fix version
 *  verified — other node lines get no guess). A WARNING, never a block: hooks keep running on any
 *  runtime, because silently disabled hooks are worse than an old runtime. The installer
 *  (bin/nomo-ai.mjs) carries a deliberate twin. Pure. */
export function runtimeFloorWarning(name: string, version: string): { what: string; fix: string } | undefined {
  const v = version.replace(/^v/, "").split(/[.+-]/).slice(0, 3).map(Number);
  if (v.length < 3 || v.some((n) => !Number.isInteger(n))) return undefined;
  const below = (f: number[]): boolean => v[0] !== f[0] ? v[0]! < f[0]! : v[1] !== f[1] ? v[1]! < f[1]! : v[2]! < f[2]!;
  const what = `${name} ${version} is affected by CVE-2026-111497 (brotli decompression)`;
  if (name === "bun" && below([1, 4, 4])) return { what, fix: "upgrade to bun 1.4.4 or newer: bun upgrade" };
  if (name === "node" && v[0] === 22 && below([22, 23, 4])) return { what, fix: "upgrade Node.js to 22.23.4 or newer" };
  return undefined;
}

export async function statusCmd(deps: StatusDeps = {}): Promise<number> {
  const out = deps.print ?? ((line: string) => console.log(line));
  // --plain gathers exactly what the readout gathers, prints none of it, and says it in plain words.
  const print = deps.plain ? () => {} : out;
  const configPath = deps.configPath ?? `${CC_DIR}/config.json`;
  const lastSendPath = deps.lastSendPath ?? LAST_SEND_PATH;
  const sessionsDir = deps.sessionsDir ?? SESSIONS_DIR;
  const watchdogPidPath = deps.watchdogPidPath ?? WATCHDOG_PID_PATH;
  const sessionTracePath = deps.sessionTracePath ?? SESSION_TRACE_PATH;
  const codexHooksPath = deps.codexHooksPath ?? `${codexHome()}/hooks.json`;
  const codexConfigPath = deps.codexConfigPath ?? `${codexHome()}/config.toml`;
  const codexSessionsDir = deps.codexSessionsDir ?? codexAdapter.sessionsDir();
  const claudeProjectsDir = deps.claudeProjectsDir ?? claudeAdapter.sessionsDir();
  const lastHookCodexPath = deps.lastHookCodexPath ?? codexAdapter.hookStampPath();
  const lastHookClaudePath = deps.lastHookClaudePath ?? claudeAdapter.hookStampPath();
  const lastHookOpencodePath = deps.lastHookOpencodePath ?? opencodeAdapter.hookStampPath();
  const opencodeStubs = deps.opencodeStubPaths ?? opencodeStubPaths();
  const cursorHooksPath = deps.cursorHooksPath ?? `${cursorHome()}/hooks.json`;
  const cursorProjectsDir = deps.cursorProjectsDir ?? cursorAdapter.sessionsDir();
  const lastHookCursorPath = deps.lastHookCursorPath ?? cursorAdapter.hookStampPath();
  const antigravityHooksPath = deps.antigravityHooksPath ?? `${antigravityConfigDir()}/hooks.json`;
  const lastHookAntigravityPath = deps.lastHookAntigravityPath ?? antigravityAdapter.hookStampPath();
  const devinConfigPath = deps.devinConfigPath ?? `${devinConfigDir()}/config.json`;
  const devinConfigText = await readFile(devinConfigPath, "utf8").catch(() => "");
  // The same two facts the bundle's stand-down reads (core/devin.ts), so this row cannot disagree with it.
  const devinViaHooks = devinInstallerActive(devinConfigText);
  const devinViaPlugin = devinPluginInstalled(await readFile(deps.devinPluginLockPath ?? devinPluginLockPath(), "utf8").catch(() => ""));
  const lastHookDevinPath = deps.lastHookDevinPath ?? devinAdapter.hookStampPath();
  const noHoldPath = deps.noHoldPath ?? NO_HOLD_PATH;
  const isAlive = deps.isAlive ?? pidAlive;
  const now = deps.now ?? Date.now;
  // The SAME control-socket probe the watchdog gates its remote-input bridge on (core/shared) — one
  // definition, so "Codex app-server present" can never mean two different things in two places.
  const codexAppServerAvailable = deps.codexAppServerAvailable ?? (() => codexAppServerSocketAvailable());
  const audience = deps.audience;
  /** The commands to name in a fix. With no calling agent there is no right prefix to suggest, so the
   *  no-argument render falls back to Claude's — the same thing it did before this change. */
  const ui = audience === "devin" && devinViaPlugin && !devinViaHooks ? DEVIN_PLUGIN_UI : AGENT_UI[audience ?? "claude"];
  // A fix that always works: the terminal form needs no agent. Inside an
  // agent its own command comes first; run from a terminal (no audience), the terminal form does.
  const pairCmd = terminalCommand("pair", deps.shortCommandPath);
  const pairHint = audience ? `${ui.pair}, or ${pairCmd} in a terminal` : `${pairCmd}, or your agent's pair command`;

  // ── header ────────────────────────────────────────────────────────────────────────────────────
  // The build, because every bug report starts with "which version?" and nothing else on this screen
  // says. NOT "an update is available": this command makes no network call, and the app is what
  // flags a stale computer (it receives x-cc-version on every event) — inventing that here would be a
  // guess wearing a fact's clothes.
  print(audience ? `Nomo ${PLUGIN_VERSION} · ${AGENT_UI[audience].name}` : `Nomo ${PLUGIN_VERSION}`);

  // ── this computer ─────────────────────────────────────────────────────────────────────────────
  // True regardless of which agent asked — one pairing, one worker, one watchdog, one approvals flag
  // cover Claude Code, Codex and OpenCode together. Printed first and UNLABELLED by agent because
  // "is my phone connected at all" precedes every other question, and because a break here makes
  // every per-agent line below moot.
  let raw: string | null = null;
  try {
    raw = await readFile(configPath, "utf8");
  } catch {
    // no config file
  }
  const config = raw !== null ? parseConfig(raw) : null;
  const pending = config === null && raw !== null && parsePendingConfig(raw);
  print("");
  if (config) {
    print(row("Phone", `paired · ${config.url} · pairing ${config.pairingId.slice(0, 8)}…`));
    // The plan, as the server last said it — never a guess. A fresh free-mode marker = Free. Only a real
    // Pro answer deletes the marker, and last-send is written only on a 2xx from the Pro-only /cc/event,
    // so no marker + a last-send = the last answer was Pro. Anything else (just paired, or the marker
    // aged out while the server was quiet) is not known yet: no row beats a wrong one.
    if (await isFreeMode(now(), deps.freeModePath)) {
      print(row("Plan", "Nomo Free — your streak, coding time and live status sync."));
      print(cont("Live sessions, the Dynamic Island and approvals come with Nomo Pro."));
    } else if (!lanBlockedByFreeMode(deps.freeModePath) && await flagExists(lastSendPath)) {
      print(row("Plan", "Nomo Pro"));
    }
  } else if (pending) {
    // Mid-pairing: the QR was printed but no phone has claimed yet — not broken, just unfinished.
    print(row("Phone", "waiting for the QR scan — pairing was started but no phone has claimed it"));
    print(cont(`→ run ${pairHint} to finish or retry`));
  } else {
    print(row("Phone", "NOT PAIRED — nothing from this computer reaches the app"));
    print(cont(`→ run ${pairHint}`));
  }

  // The runtime run.sh picked for every hook (this command runs under the same one).
  const [rtName, rtVersion] = deps.runtime ?? (process.versions.bun ? ["bun", process.versions.bun] : ["node", process.versions.node]);
  const floor = runtimeFloorWarning(rtName, rtVersion);
  if (floor) {
    print(row("Runtime", floor.what));
    print(cont(`→ ${floor.fix}`));
  }

  if (config) {
    // Delivery, in one line: when something last actually landed, and whether the process that keeps
    // long-running sessions honest is up. The watchdog is spawned BY the hooks (ensureWatchdog), so
    // "not running" on an idle machine is normal — say so rather than dressing it as a fault.
    let watchdog = "watchdog idle (the next turn starts it)";
    try {
      const pid = Number.parseInt((await readFile(watchdogPidPath, "utf8")).trim(), 10);
      if (Number.isFinite(pid) && pid > 0 && isAlive(pid)) watchdog = `watchdog running (pid ${pid})`;
    } catch {
      // no pidfile → idle
    }
    let lastSend = "nothing sent yet";
    try {
      const ts = Number.parseInt((await readFile(lastSendPath, "utf8")).trim(), 10);
      if (Number.isFinite(ts) && ts > 0) lastSend = `last event sent ${humanAge(now() - ts)}`;
    } catch {
      // marker absent → never
    }
    print(row("Delivery", `${lastSend} · ${watchdog}`));
    // The hook outbox (NOM-220): hooks write their event to a local file and the watchdog uploads it, so
    // the agent never waits on the network. Off only by the `no-outbox` kill switch (or NOMO_OUTBOX=0).
    // Frames waiting with no watchdog running are delivered by the next one.
    const outbox = await outboxStatus({ dir: dirname(configPath), now });
    if (!outbox.on) {
      print(row("Outbox", outbox.off === "env" ? "off (NOMO_OUTBOX=0) — hooks upload directly" : "off (no-outbox file) — hooks upload directly"));
    } else {
      const oldest = outbox.oldestMs !== undefined && outbox.waiting > 0 ? `, oldest ${Math.floor(outbox.oldestMs / 1000)} s` : "";
      print(row("Outbox", `on, ${outbox.waiting} waiting${oldest}`));
    }

    // LAN, from the trace the listener already writes. Silent on a machine with no LAN history: the
    // phone-side switch is opt-in and off by default, so most machines have nothing to say here.
    let lanTrace = "";
    try { lanTrace = await readFile(sessionTracePath, "utf8"); } catch { /* no trace yet */ }
    const lanLines = renderLanTrace(parseLanTrace(lanTrace), now());
    if (lanLines.length > 0) {
      print(row("LAN", lanLines[0]!));
      for (const l of lanLines.slice(1)) print(cont(l));
    }

    // The local remote-approvals escape hatch. This is the whole answer to "why didn't my phone ask
    // me?", and nothing else on the machine hints at it — so it earns a permanent row, one calm line
    // when on and a named fix when off.
    // A free (not Pro) pairing never holds (permission.ts skips the hold), so it outranks the switch: the
    // approvals command could not turn holds on, and "on" would be false. It also sends only presence
    // and the activity summary — say so, or the stale "last event sent" above reads like a fault.
    const free = await isFreeMode(now(), deps.freeModePath);
    if (free) {
      print(row("Approvals", "off — free pairing, prompts stay in this terminal"));
    } else if (await localApprovalsState(noHoldPath) === "on") {
      print(row("Approvals", "on — permission prompts are held and sent to your phone"));
    } else {
      print(row("Approvals", "PAUSED — prompts stay in this terminal, your phone is never asked"));
      print(cont(audience ? `→ run ${ui.approvalsOn}` : `→ run your agent's approvals command, e.g. ${ui.approvalsOn}`));
    }
  }

  // ── per-agent gathering ───────────────────────────────────────────────────────────────────────
  // Session records, split by the agent that wrote them. "Tracked sessions: 4" was machine-wide and so
  // answered nobody's question; what a reader wants is how many of those are THEIRS. A record with no
  // `agent` key predates the Codex work and is Claude's by definition (same rule the watchdog uses).
  const perAgent: Record<string, number> = { claude: 0, codex: 0, opencode: 0, cursor: 0, antigravity: 0, devin: 0 };
  let totalSessions = 0;
  try {
    for (const name of await readdir(sessionsDir)) {
      if (!name.endsWith(".json")) continue;
      totalSessions++;
      let kind = "claude";
      try {
        const parsed = JSON.parse(await readFile(join(sessionsDir, name), "utf8")) as { agent?: unknown };
        if (typeof parsed.agent === "string" && parsed.agent.length > 0) kind = parsed.agent;
      } catch {
        // unreadable/half-written record → count it in the total, attribute it to nobody
      }
      if (kind in perAgent) perAgent[kind]!++;
    }
  } catch {
    // directory absent → 0
  }

  // Native Codex plugin: the supported path — a `nomo@…` plugin in <CODEX_HOME>/config.toml whose 7
  // bundled hooks Codex trust-reviews via `/hooks`. Legacy = the pre-plugin `/nomo-cc:codex` path that
  // wrote OUR command into <CODEX_HOME>/hooks.json; the two can coexist on an upgraded box and then
  // every event double-fires (D7.1). Both reads are naive line-scans (no TOML dep) — this is a health
  // glance, never a hard parse.
  let plugin = { installed: false, enabled: true, trusted: 0, ccTrusted: 0 };
  try {
    plugin = parseCodexPluginState(await readFile(codexConfigPath, "utf8"));
  } catch {
    // no config.toml → not installed
  }
  let legacyEvents = 0;
  try {
    legacyEvents = countCodexHookEvents(await readFile(codexHooksPath, "utf8"));
  } catch {
    // no hooks.json → no legacy entries
  }

  /** Build one agent's Hooks row + its hooks-not-firing problem, if any.
   *
   *  THE DETECTOR IS UNCHANGED (hooksAppearStale): recent session activity plus an absent or badly
   *  lagging liveness stamp means this agent's half of the bridge is silently dead. What IS new is the
   *  `requireStamp` gate. It exists because a never-written Claude stamp cannot be told apart from
   *  "the Nomo plugin isn't installed in Claude Code" — but that ambiguity DISAPPEARS when Claude Code
   *  is the agent that just invoked this command, because the command only exists as a slash command
   *  the plugin ships. So the caller's own agent is always judged; somebody else's keeps the old gate. */
  async function hooksRow(kind: AgentKind, opts: {
    /** Whether we know this agent's plugin is installed here. */
    installed: boolean;
    sessionsDir: string;
    match: (n: string) => boolean;
    stampPath: string;
    hint: string;
  }): Promise<{ value: string; problem?: { what: string; fix?: string }; stamp: number }> {
    const stamp = await readMsMarker(opts.stampPath);
    const own = audience === kind;
    // Judge this agent only on evidence it is set up here at all — otherwise a plain-Codex or
    // plain-Claude user (pairing is machine-global) gets warned about a plugin they never installed.
    // Three kinds of evidence, any one is enough: it is the agent that just asked; its plugin is
    // recorded as installed; or it has written a liveness stamp at some point.
    if (!own && !opts.installed && stamp <= 0) return { value: "not set up here", stamp };
    // Only meaningful once paired: an unpaired machine's hooks are inert by design, so a missing stamp
    // there is expected and warning about it would be crying wolf.
    const sessionMtime = config ? await newestFileMtime(opts.sessionsDir, opts.match) : 0;
    if (hooksAppearStale(now(), sessionMtime, stamp)) {
      // The ROW stays short so the compact other-agent view survives it; the whole explanation lives on
      // the problem line, which prints identically in both views.
      const seen = stamp > 0 ? `the last one was ${humanAge(now() - stamp)}` : "none has ever run";
      return {
        value: "NOT FIRING",
        problem: {
          what: `${AGENT_UI[kind].name} was active ${humanAge(now() - sessionMtime)} but Nomo never heard about it (${seen}) — nothing new will reach your phone.`,
          fix: opts.hint.trim(),
        },
        stamp,
      };
    }
    if (stamp > 0) return { value: `firing · last ${humanAge(now() - stamp)}`, stamp };
    return { value: own ? "no activity yet — it stamps on your next turn" : "not set up here", stamp };
  }

  const sessionText = (n: number): string => {
    if (n === 0) return "none yet";
    if (n === totalSessions) return `${n} tracked`;
    return `${n} of ${totalSessions} tracked here`;
  };

  // Claude Code. No install signal of its own (see hooksRow) — treated as installed when it is the
  // caller, and otherwise judged only on evidence it has left behind.
  const claudeHooks = await hooksRow("claude", {
    installed: audience === "claude", sessionsDir: claudeProjectsDir,
    match: claudeAdapter.sessionMatch, stampPath: lastHookClaudePath,
    hint: claudeAdapter.hooksNotFiringHint,
  });
  const claudeReport: AgentReport = {
    kind: "claude", present: perAgent.claude! > 0 || claudeHooks.stamp > 0, hooksLabel: "Hooks",
    hooks: claudeHooks.value, sessions: sessionText(perAgent.claude!), sessionCount: perAgent.claude!, detail: [],
    problems: claudeHooks.problem ? [claudeHooks.problem] : [],
  };

  // Codex. The only agent with a real installed/trusted signal on disk, and the only one carrying
  // misconfigurations another agent's user can (and should) go fix.
  const codexHooks = await hooksRow("codex", {
    installed: plugin.installed, sessionsDir: codexSessionsDir,
    match: codexAdapter.sessionMatch, stampPath: lastHookCodexPath,
    hint: codexAdapter.hooksNotFiringHint,
  });
  let pluginState: string;
  if (plugin.installed) {
    if (!plugin.enabled) pluginState = "installed, disabled";
    else if (plugin.trusted === 0) pluginState = "installed, hooks NOT trusted";
    else pluginState = `installed, trusted (${plugin.trusted}/${CODEX_PLUGIN_HOOK_COUNT})`;
  } else if (legacyEvents > 0) {
    // No native plugin, but the legacy hooks.json path is still wired — functional, just not the
    // supported surface anymore.
    pluginState = `legacy hooks.json (${legacyEvents} events)`;
  } else {
    pluginState = "not installed";
  }
  const codexProblems: { what: string; fix?: string }[] = [];
  if (codexHooks.problem) codexProblems.push(codexHooks.problem);
  if (plugin.installed && !plugin.enabled) {
    codexProblems.push({
      what: "The Nomo plugin is switched off in Codex — Codex sessions never reach your phone.",
      fix: "re-enable the nomo plugin in Codex",
    });
  }
  if (plugin.installed && plugin.enabled && plugin.trusted === 0) {
    codexProblems.push({
      what: "Codex has not trust-reviewed Nomo's hooks, so Codex sessions stay invisible.",
      fix: "in Codex run /hooks and trust the Nomo entries",
    });
  }
  // Double-fire overlap (D7.1): the native plugin fires AND the legacy hooks.json fires, so every
  // event is sent twice. Tell the user to remove the legacy entries by hand.
  if (plugin.installed && plugin.enabled && legacyEvents > 0) {
    codexProblems.push({
      what: `~/.codex/hooks.json still has ${legacyEvents} legacy Nomo event(s) — every Codex event is sent twice.`,
      fix: "delete the Nomo entries (command contains codex-status.mjs) from ~/.codex/hooks.json",
    });
  }
  // Auto-discovery double-fire: Codex auto-discovers the CLAUDE plugin (nomo-cc) and, once its hooks
  // are trusted in config.toml too, runs BOTH plugins' hooks on every Codex event. Redundant load —
  // the turn_id guard prevents corruption, but it is a wasted process spawn on every single event.
  if (plugin.trusted > 0 && plugin.ccTrusted > 0) {
    codexProblems.push({
      what: "Also runs the Claude Code plugin's hooks on every Codex event — double the work, no benefit.",
      fix: "in Codex run /hooks and untrust the `nomo-cc@nomo` entries",
    });
  }
  const codexDetail: [string, string][] = [["Plugin", pluginState]];
  if (!plugin.installed && legacyEvents > 0) {
    codexDetail.push(["", "these still work, but the native Nomo plugin is the supported path now"]);
  }
  // Plan answers ride a separate control socket, so a perfectly healthy Codex plugin can still be
  // unable to answer a Plan question from the phone. Capability, not fault: it is a row in Codex's own
  // section and is dropped from the collapsed view rather than promoted to a warning.
  codexDetail.push(["Plan", await codexAppServerAvailable()
    ? "questions are answerable from your phone"
    // Deliberately not "socket missing": the socket FILE can outlive its daemon, and this line's job is
    // to name the only thing that matters — nothing is listening, so start the daemon.
    : "questions can only be answered here — run `codex app-server daemon start` before launching Codex"]);
  const codexReport: AgentReport = {
    kind: "codex", present: plugin.installed || legacyEvents > 0 || perAgent.codex! > 0 || codexHooks.stamp > 0,
    hooksLabel: "Hooks", hooks: codexHooks.value, sessions: sessionText(perAgent.codex!),
    sessionCount: perAgent.codex!, detail: codexDetail,
    problems: codexProblems,
  };

  // OpenCode. No hooks and no transcript directory of its own (see opencodeAdapter), so its evidence
  // is two things: the liveness stamp the resident plugin writes on every frame, and the installed
  // stub on disk. The stub is what makes an installed-but-silent OpenCode visible at all.
  const opencodeStamp = await readMsMarker(lastHookOpencodePath);
  // The stub is a one-line `export { default } from "<abs path to dist/opencode.js>";` the installer
  // generates. Reading it (187 bytes) gets BOTH facts in one open: that OpenCode is set up here, and
  // which bundle it re-exports — which is checked below, because a moved or deleted checkout leaves a
  // stub that imports nothing and OpenCode fails it silently, forever, with no other symptom.
  let opencodeStub: string | undefined;
  let opencodeTarget: string | undefined;
  for (const path of opencodeStubs) {
    const text = await readFile(path, "utf8").catch(() => null);
    if (text === null) continue;
    opencodeStub = path;
    opencodeTarget = opencodeStubTarget(text);
    break;
  }
  const opencodeProblems: { what: string; fix?: string }[] = [];
  if (opencodeTarget !== undefined && !(await flagExists(opencodeTarget))) {
    opencodeProblems.push({
      what: `The OpenCode plugin points at ${opencodeTarget}, which is gone — OpenCode loads nothing.`,
      fix: "re-run plugin/scripts/opencode-install.sh from your nomo checkout",
    });
  }
  /** NOT a warning when merely quiet, and that is deliberate. A freshly installed OpenCode that has not
   *  been opened is completely normal, and "installed but never ran" cannot be told apart from
   *  "installed, ran before, now silent": the stamp is the only record of either and it has no session
   *  activity to be judged against (unlike Claude/Codex, OpenCode has no transcript directory whose
   *  mtime could prove the agent was busy while Nomo stayed quiet). Inventing that distinction would be
   *  a guess, so the row states the fact and names the one action that would change it. */
  const quiet = opencodeStamp <= 0 && opencodeStub !== undefined;
  const opencodeLiveness = opencodeStamp > 0
    ? `loaded · last activity ${humanAge(now() - opencodeStamp)}`
    : quiet
      ? "installed · no activity yet"
      : audience === "opencode"
        ? "no activity yet — the plugin stamps on your next turn"
        : "not set up here";
  const opencodeReport: AgentReport = {
    kind: "opencode",
    present: opencodeStub !== undefined || perAgent.opencode! > 0 || opencodeStamp > 0,
    hooksLabel: "Plugin", hooks: opencodeLiveness,
    sessions: sessionText(perAgent.opencode!), sessionCount: perAgent.opencode!,
    // WHY it might be quiet, for the only reader who can act on it. Own-section only: from Claude Code
    // this is somebody else's housekeeping, and the compact line already says OpenCode is here.
    detail: quiet ? [["", "plugins load once at OpenCode start — restart it if sessions aren't reaching your phone"]] : [],
    problems: opencodeProblems,
  };

  // Cursor. Hooks like Claude/Codex, so it gets the same hooks-not-firing detector — and, unlike
  // Claude, a real install signal: our command sitting in Cursor's user-level hooks.json. The desktop
  // app's agent-transcripts date its last activity; the CLI may write none, in which case the row can
  // only ever say "firing" or "no activity yet", never a false NOT FIRING.
  const cursorInstalled = (await readFile(cursorHooksPath, "utf8").catch(() => "")).includes(CURSOR_HOOK_MARKER);
  const cursorHooks = await hooksRow("cursor", {
    installed: cursorInstalled, sessionsDir: cursorProjectsDir,
    match: cursorAdapter.sessionMatch, stampPath: lastHookCursorPath,
    hint: cursorAdapter.hooksNotFiringHint,
  });
  const cursorReport: AgentReport = {
    kind: "cursor", present: cursorInstalled || perAgent.cursor! > 0 || cursorHooks.stamp > 0,
    hooksLabel: "Hooks", hooks: cursorHooks.value, sessions: sessionText(perAgent.cursor!),
    sessionCount: perAgent.cursor!,
    detail: [["Mode", "read-only — sessions show on your phone; approvals stay in Cursor"]],
    problems: cursorHooks.problem ? [cursorHooks.problem] : [],
  };

  // Antigravity — Cursor's twin. Installed = our wrapper named in ~/.gemini/config/hooks.json.
  const antigravityInstalled = (await readFile(antigravityHooksPath, "utf8").catch(() => "")).includes(ANTIGRAVITY_HOOK_MARKER);
  const antigravityHooks = await hooksRow("antigravity", {
    installed: antigravityInstalled, sessionsDir: antigravityAdapter.sessionsDir(),
    match: antigravityAdapter.sessionMatch, stampPath: lastHookAntigravityPath,
    hint: antigravityAdapter.hooksNotFiringHint,
  });
  const antigravityReport: AgentReport = {
    kind: "antigravity", present: antigravityInstalled || perAgent.antigravity! > 0 || antigravityHooks.stamp > 0,
    hooksLabel: "Hooks", hooks: antigravityHooks.value, sessions: sessionText(perAgent.antigravity!),
    sessionCount: perAgent.antigravity!,
    detail: [["Mode", "sessions show on your phone; Allow/Deny for shell commands and file writes, and Interrupt"]],
    problems: antigravityHooks.problem ? [antigravityHooks.problem] : [],
  };

  // Devin — Cursor's twin. Installed = our status hook named in ~/.config/devin/config.json, or the
  // native plugin in Devin's lock.json. Both → the plugin stands down (core/devin.ts).
  const devinInstalled = devinConfigText.includes(DEVIN_HOOK_MARKER) || devinViaPlugin;
  const devinInstall = devinViaPlugin && devinViaHooks ? "both installed — plugin idle (Nomo uses the nomo-ai hooks)"
    : devinViaPlugin ? "plugin" : devinConfigText.includes(DEVIN_HOOK_MARKER) ? "hooks (nomo-ai --devin)" : undefined;
  const devinHooks = await hooksRow("devin", {
    installed: devinInstalled, sessionsDir: devinAdapter.sessionsDir(),
    match: devinAdapter.sessionMatch, stampPath: lastHookDevinPath,
    hint: devinAdapter.hooksNotFiringHint,
  });
  const devinReport: AgentReport = {
    kind: "devin", present: devinInstalled || perAgent.devin! > 0 || devinHooks.stamp > 0,
    hooksLabel: "Hooks", hooks: devinHooks.value, sessions: sessionText(perAgent.devin!),
    sessionCount: perAgent.devin!,
    detail: [
      ...(devinInstall ? [["Install", devinInstall] as [string, string]] : []),
      ["Mode", "sessions show on your phone; answer its prompts and questions, or interrupt it"],
    ],
    problems: devinHooks.problem ? [devinHooks.problem] : [],
  };

  if (deps.plain) {
    const approvalsOn = await localApprovalsState(noHoldPath) === "on";
    const lastSendTs = await readMsMarker(lastSendPath);
    for (const line of plainStatusLines({
      paired: config !== null, pending: Boolean(pending), machine: config?.machineName, approvalsOn,
      lastActivityAgo: (antigravityHooks.stamp || lastSendTs) > 0 ? now() - (antigravityHooks.stamp || lastSendTs) : undefined,
      agentSetUp: antigravityInstalled, agentProblem: antigravityHooks.problem !== undefined,
    })) out(line);
    return 0;
  }

  // ── render ────────────────────────────────────────────────────────────────────────────────────
  const reports: Record<AgentKind, AgentReport> = { claude: claudeReport, codex: codexReport, opencode: opencodeReport, cursor: cursorReport, antigravity: antigravityReport, devin: devinReport };
  if (audience) {
    // The subject, in full and immediately under the machine facts.
    renderOwn(reports[audience], `${AGENT_UI[audience].name} — you are here`, print);
    // Then everyone else, one line each. Only agents that have actually left a trace: a Claude-only
    // machine has no business being told about OpenCode. Problems still print in full — the point is
    // proportion, not censorship.
    const others = AGENT_ORDER.filter((k) => k !== audience && reports[k].present);
    if (others.length > 0) {
      print("");
      print("Also on this computer");
      for (const k of others) renderOther(reports[k], print, terminalCommand("status", deps.shortCommandPath));
    }
  } else {
    // NO ARGUMENT: nobody is the subject, so every agent is rendered in full — the same total
    // information the command printed before it learned who was asking.
    for (const k of AGENT_ORDER) renderOwn(reports[k], AGENT_UI[k].name, print);
  }

  return 0;
}

/** "2 min ago", "3 hours ago" — humanAge's words, for people. */
export function plainAge(ms: number): string {
  const m = Math.floor(Math.max(0, ms) / 60_000);
  if (m < 1) return "just now";
  if (m < 60) return `${m} min ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h} hour${h === 1 ? "" : "s"} ago`;
  const d = Math.floor(h / 24);
  return `${d} day${d === 1 ? "" : "s"} ago`;
}

/** Antigravity's beginner status: one state line, then one line per problem, each with its one fix.
 *  No jargon, no paths. Pure. */
export function plainStatusLines(s: {
  paired: boolean; pending: boolean; machine?: string; approvalsOn: boolean;
  lastActivityAgo?: number; agentSetUp: boolean; agentProblem: boolean;
}): string[] {
  const lines: string[] = [];
  if (!s.paired) {
    lines.push(s.pending
      ? "⏳ Pairing was started, but your phone hasn't scanned the code yet. Type /nomo-pair to try again."
      : "❌ This computer isn't connected to your phone yet. Type /nomo-pair to connect it.");
  } else {
    const who = s.machine ? ` as “${s.machine}”` : "";
    const last = s.lastActivityAgo === undefined ? "none yet" : plainAge(s.lastActivityAgo);
    lines.push(`✅ Connected to your phone${who} · Phone approvals: ${s.approvalsOn ? "on" : "paused"} · Last activity: ${last}`);
  }
  if (!s.agentSetUp) {
    lines.push("⚠️ Antigravity isn't set up to send sessions to Nomo yet. Run the Nomo installer (bunx nomo-ai --antigravity), then restart Antigravity.");
  } else if (s.agentProblem) {
    lines.push("⚠️ Nomo hasn't heard from Antigravity lately. Restart Antigravity — if that doesn't help, run the Nomo installer again (bunx nomo-ai --antigravity).");
  }
  if (s.paired && !s.approvalsOn) lines.push("⏸️ Phone approvals are paused. Type /nomo-approvals on to turn them back on.");
  return lines;
}

/** The invoking agent, off argv. Anything unrecognised (including nothing) reads as "no agent asked",
 *  which is the everything-in-full render — an older command file that predates the argument, or a
 *  hand-run bundle, must keep working exactly as it did. */
export function parseAudience(argv: readonly string[]): AgentKind | undefined {
  for (const arg of argv) {
    if (arg === "claude" || arg === "codex" || arg === "opencode" || arg === "cursor" || arg === "antigravity" || arg === "devin") return arg;
  }
  return undefined;
}

if (import.meta.main) {
  if (process.argv.includes("--check")) {
    console.log("usage: status [claude|codex|opencode|cursor|antigravity|devin] [--plain] [--check]  — show pairing, delivery and per-agent health (--plain: a few lines in plain words)");
    process.exit(0);
  }
  process.exit(await statusCmd({ audience: parseAudience(process.argv.slice(2)), plain: process.argv.includes("--plain") }));
}
