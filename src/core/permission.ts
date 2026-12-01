// permission — the Claude Code PermissionRequest hold: answer a permission prompt from the phone.
//
// Wired into hooks.json as the PermissionRequest handler (dist/cc-permission.mjs). When a session is
// on the phone's Live Activity and remote approvals are enabled, the terminal dialog is held here
// while the phone decides; otherwise it falls straight through to the normal terminal dialog.
//
// CONTRACT — this module DELIBERATELY breaks the plugin's "2s, never block" rule that every other
// entry keeps (see hook.ts:12-14 and cc-watchdog.ts's header). Every STEADY-STATE poll fetch is still
// BOUNDED — at 2s on a healthy network, and at whatever this process's own measured round trips say it
// must be (≤8s) on a slow one; see createPollBudget. First contact gets a bigger one for the
// proxy/tunnel handshake (POST 6s, first GET 4s —
// so a dead network costs ~10s BEFORE the dialog, never the ~33s
// the old 15s×2 ceiling cost — see POST_FIRST_CONTACT_TIMEOUT_MS), but the TOTAL wait ONCE A HOLD IS
// GRANTED is unbounded: the hook polls until the phone answers, the request is
// expired/superseded server-side, sustained downlink failure trips the give-up cap, or the process is
// killed (Esc at the terminal). Fail-open is absolute — any network error, timeout, non-200, decrypt
// failure, or unpaired/misconfigured state exits 0 with NOTHING on stdout, so the terminal dialog
// appears and Claude is never blocked on our infrastructure. The ONLY thing ever written to stdout is
// a single PermissionRequest decision line on a genuine phone answer.
//
// PORTABILITY: runs unmodified under bun AND node >= 18 — no `Bun.*` APIs. build.ts bundles this into
// dist/cc-permission.mjs.

import { readFile, realpath, unlink } from "node:fs/promises";
import { appendFileSync, closeSync, constants as fsConstants, existsSync, fstatSync, openSync, readFileSync, statSync, truncateSync } from "node:fs";
import { homedir } from "node:os";
import { basename, isAbsolute, relative, resolve } from "node:path";
import { runHook, buildBlob, OpPlan } from "./hook";
import {
  AgentKind, appendFittedPlanAndDebug, atomicWrite, BLOB_FIT_CHARS, CC_DIR, clearDecisionHold, codexHome, Config,
  DecisionHold, flagExists, formatDecisionHoldDebug,
  fullTextForRecord, isFreeMode, loadConfig, applyTierFromResponse, NO_HOLD_PATH, permissionFullChanged,
  permissionFullPatch, postFullText, RECORD_FULL_TEXT_MAX_CHARS,
  PLUGIN_VERSION, readPrefix, readRecord, readSuffix, sealedBlobChars, SessionRecord,
  settleDecisionHoldRecord, stampPermissionDetailFull,
  writeDecisionHold,
} from "./shared";
import { b64url, Bytes, decryptBlob, deriveLanKey, encryptBlob } from "./crypto";
// The ONE transcript classifier for "is Claude still parked on a user-blocking tool" — the watchdog's
// dropped-PreToolUse backstop (adapter.ts) and this hold's local-answer watch must never drift apart.
import { adapterFor, claudeTailPendingApproval, cursorHostInvocation, devinHostInvocation } from "./adapter";
import { holdScale, hostname, scaled, writeGate } from "./test-seams"; // hostname: os.hostname(), or NOMO_TEST_HOSTNAME
// The relay's timing/give-up rules, shared verbatim with the Codex relay (codex-remote-input.ts) that
// polls the SAME route with the same credentials. See decision-poll.ts for what is deliberately NOT
// shared — the first-contact POST ceiling, which each caller bounds by what IT blocks.
import {
  createPollBudget, DEFINITIVE_POLL_STATUSES, MAX_CONSECUTIVE_MISSES, MAX_DEFINITIVE_POLL_FAILURES,
  POLL_INTERVAL_MS, POLL_JITTER_MAX_MS, POST_MAX_ATTEMPTS, POST_RETRY_PAUSE_MS,
} from "./decision-poll";
// The PURE wire contract only — deliberately NOT "./lan-listener": this hook is a short-lived process
// spawned on every permission prompt and must not bundle (or load node:http for) an HTTP server it can
// never start. See lan-wire.ts's header.
import {
  LAN_ENVELOPE_VERSION, LAN_PATH, LAN_STATE_PATH, lanRunningUnderTest, parseLanState,
} from "./lan-wire";
// WHY THERE IS NO request_user_input HOOK SURFACE HERE (removed 2026-08-04 — do not rebuild it).
//
// A Codex TUI question can be answered from the phone through EXACTLY ONE mechanism: the app-server
// bridge (core/codex-remote-input → client.answerUserInput, which speaks the app-server-only
// RequestUserInputAnswer response type). This file once carried a second, hook-shaped attempt — a
// blocking PreToolUse handler on `request_user_input` plus a cross-process arbitration protocol
// (core/codex-user-input-arbitration) to keep the two from creating zero or two holds. It cannot work,
// for a reason no amount of engineering moves:
//
//   A PreToolUse hook can only rewrite a tool's INPUT (`updatedInput`) or allow/deny it. There is no
//   `answers` field and no other channel by which it can substitute a tool RESULT. So the best a hook
//   could ever do with the phone's answer is rewrite the QUESTIONS and then let Codex ask them at the
//   Mac — which is not answering from the phone, it is re-asking locally. (It also hung the Codex CLI in
//   the field, which is why the manifest entry was reverted in v1.6.9.)
//
// If a future Codex ships a hook that can return a tool result, that is a NEW contract and deserves a
// new design — not a revival of this one. Until then, the honest failure mode is the daemon-presence
// breadcrumb (`cxbridge:down`, see core/shared) plus the watchdog's bounded daemon-start recovery.

/** Local escape-hatch flag: when this file exists, the hook skips the hold entirely and behaves as a
 *  plain fire-and-forget attention event (instant terminal dialog). Toggled by `cc-permission off|on`.
 *  DEFINED IN shared.ts (every /cc/event POSTer reports it as the `x-cc-approvals` header, and a
 *  shared.ts → permission.ts import would be a cycle); re-exported here, where it is toggled, so
 *  existing importers are unaffected. */
export { BLOB_FIT_CHARS, NO_HOLD_PATH, sealedBlobChars };

/** FIRST-CONTACT ceiling for the decision POST — the ONE fetch the terminal dialog waits behind before
 *  it is either held (phone card up) or released (normal dialog). It is deliberately LONGER than the
 *  poll's 2s (the worker's decision route can take a moment: cold isolate, KV reads, the gate checks)
 *  and deliberately MUCH SHORTER than the 15s it used to be.
 *
 *  WHY IT SHRANK: at 15s × POST_MAX_ATTEMPTS + POST_RETRY_PAUSE_MS + the 2s did-it-land probe, a
 *  captive portal / hung proxy / half-open TCP froze the terminal for ~33s on EVERY permission prompt
 *  (~50s on the fresh-session re-ask path) — a hostile failure mode for a hook whose whole contract is
 *  "never block on our infrastructure". A worker that is reachable at all answers this route in well
 *  under a second; a stall past a few seconds means the network is gone, and the only useful thing to do
 *  with that answer is fail open NOW.
 *
 *  …AND WHY IT GREW BACK FROM 4s TO 6s (NOM-45, field report 2026-08-03). "A worker that is reachable
 *  at all answers in well under a second" is true of a DIRECT connection. The user's Mac resolves
 *  api.nomo.gg through a tunnel/proxy that hands back a fake IP (28.0.0.19): a healthy request through
 *  it still completes in ~590 ms, but the FIRST connection of a short-lived hook process pays that
 *  proxy's own DNS + connect + TLS setup, and when it stalls it stalls for SECONDS. At 4s the whole
 *  first-contact leg — POST *and* the 2s did-it-land probe — timed out on a hold the phone was already
 *  showing, so the Mac fell open while the phone kept a yellow hand nobody could answer. 6s buys the
 *  handshake; the steady-state poll cadence is untouched, and its ceiling now sizes itself from the same
 *  handshake this budget paid for (see POLL_TIMEOUT_MS / createPollBudget).
 *
 *  WORST-CASE PRE-DIALOG BLOCK, stalled network: POST_FIRST_CONTACT_TIMEOUT_MS (6s) +
 *  POLL_FIRST_CONTACT_TIMEOUT_MS (4s did-it-land probe) = 10s, because a TIMEOUT is never retried on a
 *  hold that blocks a dialog (see HOLD_BLOCKS_DIALOG / POST_MAX_ATTEMPTS). A network that fails FAST
 *  (connection refused, DNS NXDOMAIN) costs ~0 +
 *  POST_RETRY_PAUSE_MS + ~0 + ~0 ≈ 1s. Both stay at or under the ~10s bar, and both remain a fraction of
 *  the ~33s the old 15s×2 ceiling cost. The fresh-session re-ask (HOLD_RETRY_DELAY_MS + one more short
 *  POST) rides on top of that, but ONLY on the path where the worker already ANSWERED — i.e. it is
 *  reachable, so it is never the dead-network case. Once a hold IS granted the wait becomes unbounded ON
 *  PURPOSE (the phone owns the dialog) and every fetch from there on is a 2s poll GET. */
export const POST_FIRST_CONTACT_TIMEOUT_MS = 6_000;

/** Does a hold on this agent BLOCK A USER-FACING DIALOG for as long as it runs?
 *
 *  This is the property every "how long may first contact cost?" trade in this file is really about,
 *  and it is NOT the same question as "which agent is this". Claude and Codex run this code as a
 *  BLOCKING hook process: the hook IS the gate, the terminal dialog does not exist until we exit, and
 *  every second spent here is a second the user stares at a frozen terminal. OpenCode runs it from a
 *  RESIDENT plugin's `event` handler, started detached (`void runOcApproval(…)`, see opencode/plugin.ts's
 *  `hold`), while OpenCode has ALREADY rendered its own prompt in its own UI — nothing waits on us, so
 *  time spent here costs the user nothing, and giving up early costs them the entire remote path.
 *
 *  WHAT IT CHANGES: the initial decision POST's TIMEOUT retry, and only that. See postDecision.
 *
 *  DECLARED AS AN EXHAUSTIVE Record<AgentKind, …> ON PURPOSE. The recurring defect in this codebase is
 *  the `agent === "codex"` branch that silently means "not claude"; a FOURTH agent added to AgentKind
 *  must fail to COMPILE here rather than inherit whichever behaviour it happened to fall into. */
export const HOLD_BLOCKS_DIALOG: Record<AgentKind, boolean> = {
  claude: true,    // PermissionRequest hook — the terminal dialog appears only once this process exits
  codex: true,     // same blocking-hook contract, same frozen TUI
  opencode: false, // resident plugin, fired detached; OpenCode's own prompt is already on screen
  cursor: false,   // NEVER holds: v1 is read-only and registers no permission-class hook at all
  antigravity: true, // PreToolUse hook (core/antigravity-approval) — the tool waits until this process prints
  devin: true,     // PermissionRequest hook (core/devin-approval) — Devin waits until this process exits
};

/** The Claude tools whose picker Claude Code renders ITSELF, concurrently with this hook — so the user
 *  can answer AT THE MAC while the hold is still polling, and CC then moves the turn on without ever
 *  telling us.
 *
 *  FIELD TRACE 2026-08-25 (session a00021fa): an AskUserQuestion hold was posted at 05:07:38, the user
 *  answered it in the terminal at 05:08:24 (`tool_result` in the transcript, session working again from
 *  05:09:08), and CC signalled this process NOTHING — no SIGTERM in permission-trace, unlike the ordinary
 *  Esc/close path. The orphan kept polling for another 45 rounds, holding `heldRequestId` alive, so the
 *  phone rendered an actionable Allow/Deny card for an already-settled question for 3 m 40 s, until the
 *  worker expired the request.
 *
 *  Mirrors adapter.ts's CLAUDE_USER_BLOCKING_TOOLS, and the gate is load-bearing in BOTH directions:
 *  claudeTailPendingApproval only ever reports on these two tool names, so consulting it for an ordinary
 *  Bash/Edit prompt would read "not pending" on the very first poll and release every hold instantly. */
const LOCAL_ANSWER_TOOLS = new Set(["AskUserQuestion", "ExitPlanMode"]);

/** Transcript tail read per poll for the local-answer watch. The answer we look for is at the END of the
 *  file by construction, and this matches the order the watchdog's own tail scans already read. */
export const LOCAL_ANSWER_TAIL_BYTES = 64_000;

/** "Has the user answered this at the Mac?" — polled ALONGSIDE the worker, never instead of it.
 *
 *  The probe stays false until the transcript has been SEEN carrying the pending tool_use at least once.
 *  CC writes that row before it spawns us, so the latch primes on the first poll; but a probe that
 *  trusted a first "not pending" read would release the hold on a transcript that is merely late,
 *  truncated, or unparseable. Once seen, pending -> gone means exactly one thing — CC can only continue
 *  past a user-blocking tool once a tool_result is written — so the hold is genuinely over.
 *
 *  THE FAIL-SAFE DIRECTION IS DELIBERATE. A missed local answer costs exactly what it cost before this
 *  existed (the worker's expiry); a false positive would steal a live card out from under the phone
 *  mid-question. So: unreadable transcript never releases, and an absent path or a non-racing tool
 *  disables the watch entirely. */
export function localAnswerProbe(
  agent: AgentKind, toolName: string, transcriptPath: string,
  readTail: (path: string, maxBytes: number) => Promise<string>,
): () => Promise<boolean> {
  if (agent !== "claude" || !LOCAL_ANSWER_TOOLS.has(toolName) || transcriptPath.length === 0) {
    return async () => false;
  }
  let sawPending = false;
  return async (): Promise<boolean> => {
    let pending: boolean;
    try {
      pending = claudeTailPendingApproval(await readTail(transcriptPath, LOCAL_ANSWER_TAIL_BYTES));
    } catch {
      return false; // a transcript we cannot read is not evidence of an answer
    }
    if (pending) { sawPending = true; return false; }
    return sawPending;
  };
}

/** A fresh session's FIRST permission prompt can fire BEFORE the phone app's ~3s poll has added the
 *  session to the worker's island shown-list, so the very first decision POST correctly comes back
 *  {hold:false} (session not shown yet) and the prompt falls open — even though the session lands in
 *  the shown set a second or two later. When the first POST says hold:false, wait this long and re-ask
 *  ONCE: a hold:false POST stores NO server record, so the re-POST is a fresh gate evaluation that now
 *  sees the shown session. Injectable via the sleep dep. */
const HOLD_RETRY_DELAY_MS = scaled(4_000, holdScale());
/** NOMO_TEST_HOLD_GATE (test seam, test-seams.ts): the pause right before the first card POST. */
const HOLD_GATE = process.env.NOMO_TEST_HOLD_GATE; // NOMO_HOLD_POLL_MS scales it (test-seams.ts)
/** The auto-add race is only possible while a session is YOUNG: the app adds a session to the island
 *  within a second or two of its first hook, so only a session whose local SessionRecord is this fresh
 *  (or which has no record yet — brand-new, not even tracked) can still be mid-add when its first
 *  permission prompt fires. Older, established sessions that come back {hold:false} are genuinely not on
 *  the phone, so they must NOT pay the HOLD_RETRY_DELAY_MS tax on every prompt — they fall open at once. */
const FRESH_SESSION_MS = 60_000;
/** How many times the SAME terminal `answered` record may be re-read with a decision verb we do not
 *  recognize before the hold is released. An answered record is TERMINAL server-side (a re-answer 409s
 *  and the same blob is served for the record's whole 24h TTL), so a verb we can never understand would
 *  otherwise be re-read until the hook's 86400 s timeout — a frozen terminal and ~26k doomed GETs. A
 *  small bound keeps genuine forward-compat polling (a record still `pending`, or a DIFFERENT answer
 *  landing) while making the stuck case fail open in seconds. */
const MAX_UNKNOWN_ANSWER_READS = 3;

/** Codex maps both a manual reviewer and "Approve for me" to hook `permission_mode:"default"`.
 *  The effective reviewer/policy lives only in the current rollout's `turn_context`, so inspect a
 *  bounded tail of that exact task before deciding whether Nomo should intercept the prompt. */
const CODEX_POLICY_TAIL_BYTES = 8 * 1024 * 1024;
const CODEX_ROLLOUT_HEAD_BYTES = 1024 * 1024;

export interface CodexTurnPolicy {
  approvalPolicy?: unknown;
  approvalsReviewer?: string;
  sandboxType?: string;
  permissionProfileType?: string;
}

/** Parse the LAST turn_context for this exact turn. A newer context from another turn must not leak
 *  across the boundary, while a duplicate for the same turn (for example after compaction) wins. */
export function codexTurnPolicyFromRollout(text: string, turnId: string): CodexTurnPolicy | null {
  if (turnId.length === 0) return null;
  const lines = text.split("\n");
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const line = lines[i];
    if (!line.includes("turn_context") || !line.includes(turnId)) continue;
    let row: unknown;
    try { row = JSON.parse(line); } catch { continue; }
    if (typeof row !== "object" || row === null) continue;
    const record = row as Record<string, unknown>;
    if (record.type !== "turn_context") continue;
    const payload = record.payload;
    if (typeof payload !== "object" || payload === null) continue;
    const context = payload as Record<string, unknown>;
    if (context.turn_id !== turnId) continue;
    const sandbox = typeof context.sandbox_policy === "object" && context.sandbox_policy !== null
      ? context.sandbox_policy as Record<string, unknown>
      : undefined;
    const profile = typeof context.permission_profile === "object" && context.permission_profile !== null
      ? context.permission_profile as Record<string, unknown>
      : undefined;
    return {
      approvalPolicy: context.approval_policy,
      approvalsReviewer: typeof context.approvals_reviewer === "string" ? context.approvals_reviewer : undefined,
      sandboxType: typeof sandbox?.type === "string" ? sandbox.type : undefined,
      permissionProfileType: typeof profile?.type === "string" ? profile.type : undefined,
    };
  }
  return null;
}

/** Session id from the rollout's first session_meta row, used to ensure hook input cannot point this
 *  local reader at a different task's rollout. */
export function codexRolloutSessionId(text: string): string | undefined {
  for (const line of text.split("\n")) {
    if (!line.includes("session_meta")) continue;
    let row: unknown;
    try { row = JSON.parse(line); } catch { continue; }
    if (typeof row !== "object" || row === null) continue;
    const record = row as Record<string, unknown>;
    if (record.type !== "session_meta") continue;
    const id = (record.payload as Record<string, unknown> | undefined)?.id;
    return typeof id === "string" && id.length > 0 ? id : undefined;
  }
  return undefined;
}

/** Read only a real rollout beneath this Codex home's sessions directory. Best-effort: an old Codex
 *  build, a missing path, or an unreadable/truncated file yields null and preserves manual routing. */
export async function loadCodexTurnPolicy(
  transcriptPath: string, turnId: string, sessionId: string, home: string = codexHome(),
): Promise<CodexTurnPolicy | null> {
  if (!transcriptPath || !turnId || !sessionId || !basename(transcriptPath).match(/^rollout-.*\.jsonl$/)) return null;
  try {
    const sessionsRoot = await realpath(resolve(home, "sessions"));
    const rollout = await realpath(transcriptPath);
    const rel = relative(sessionsRoot, rollout);
    if (rel === "" || rel.startsWith("..") || isAbsolute(rel)) return null;
    const head = await readPrefix(rollout, CODEX_ROLLOUT_HEAD_BYTES);
    if (codexRolloutSessionId(head) !== sessionId) return null;
    return codexTurnPolicyFromRollout(await readSuffix(rollout, CODEX_POLICY_TAIL_BYTES), turnId);
  } catch {
    return null;
  }
}

export function codexPassThroughReason(
  policy: CodexTurnPolicy | null,
): "codex-auto-review" | "codex-full-access" | "codex-context-unknown" | undefined {
  // Returning control to Codex is fail-open for Nomo, NOT an approval: Codex's native reviewer/dialog
  // remains authoritative. Hold only when the exact context positively identifies a manual flow.
  if (!policy) return "codex-context-unknown";
  if (policy.approvalPolicy === "never") return "codex-full-access";
  const guardianReviewer = policy.approvalsReviewer === "auto_review" || policy.approvalsReviewer === "guardian_subagent";
  const reviewablePolicy = policy.approvalPolicy === "on-request"
    || policy.approvalPolicy === "granular"
    || (typeof policy.approvalPolicy === "object" && policy.approvalPolicy !== null);
  if (guardianReviewer && reviewablePolicy) return "codex-auto-review";
  // `untrusted` does not use Codex's automatic reviewer even if the configured reviewer says auto.
  if (policy.approvalPolicy === "untrusted" || policy.approvalsReviewer === "user") return undefined;
  return "codex-context-unknown";
}

/** Codex's system requirements file — the only on-disk home of managed `prompt-user` rules (MDM/cloud
 *  requirements are invisible to a hook). */
export const CODEX_REQUIREMENTS_PATH = process.env.NOMO_CODEX_REQUIREMENTS_PATH || "/etc/codex/requirements.toml"; // override: test seam

/** NOM-165: does a managed `prompt-user` prefix rule cover this command? Codex IGNORES a hook Allow for
 *  such a command and re-asks at the terminal, so a phone card would offer an Allow that does nothing.
 *
 *  Minimal read of Codex's RequirementsExecPolicyPrefixRuleToml: `[[rules.prefix_rules]]` tables with
 *  `decision = "prompt-user"` and `pattern = [ { token = "x" } | { any_of = ["x", "y"] }, … ]`. Matching
 *  is deliberately LOOSE — the pattern may start at any token, on a basename too — because over-matching
 *  only costs the phone card (the terminal prompt still shows) while under-matching is the bug.
 *  ponytail: no shell parsing / canonical_matching; tighten if real rules over-match. Absent or
 *  unparsable file → false (today's behaviour). Never throws. */
export async function codexPromptUserRuleMatches(command: string, path: string = CODEX_REQUIREMENTS_PATH): Promise<boolean> {
  let text: string;
  try { text = await readFile(path, "utf8"); } catch { return false; }
  try {
    const words = command.split(/[\s'"`;&|()]+/).filter((w) => w.length > 0);
    for (const table of text.split(/^\s*\[/m)) {
      if (!/^\[\s*rules\.prefix_rules\s*\]\]/.test(table)) continue;
      if (!/^\s*decision\s*=\s*["']prompt-user["']/m.test(table)) continue;
      const at = table.search(/^\s*pattern\s*=\s*\[/m);
      if (at < 0) continue;
      // The pattern array, bracket-balanced (it nests `any_of = [...]` and may span lines).
      const open = table.indexOf("[", table.indexOf("=", at));
      let depth = 0, end = -1;
      for (let i = open; i < table.length && end < 0; i++) {
        if (table[i] === "[") depth++;
        else if (table[i] === "]" && --depth === 0) end = i;
      }
      if (end < 0) continue;
      const tokens = (table.slice(open + 1, end).match(/\{[^}]*\}/g) ?? []).map((element) => {
        const quoted = (s: string): string[] => [...s.matchAll(/["']([^"']*)["']/g)].map((m) => m[1]);
        const anyOf = /any_of\s*=\s*\[([^\]]*)\]/.exec(element);
        return anyOf ? quoted(anyOf[1]) : quoted(/token\s*=\s*(["'][^"']*["'])/.exec(element)?.[1] ?? "");
      });
      if (tokens.length === 0 || tokens.some((alts) => alts.length === 0)) continue;
      const hit = (word: string, alts: string[]): boolean => alts.includes(word) || alts.includes(basename(word));
      for (let i = 0; i + tokens.length <= words.length; i++) {
        if (tokens.every((alts, j) => hit(words[i + j], alts))) return true;
      }
    }
  } catch { /* unparsable → behave as today */ }
  return false;
}

/** Serialize ONE PermissionRequest decision for the given agent's stdout contract. Both agents carry
 *  the identical `hookSpecificOutput` object; the ONLY difference is the transport envelope: Codex
 *  (0.144.1, verified in the Task 8 spike) requires a leading `"continue": true` wrapping the object,
 *  Claude Code consumes the bare object. `continue` is emitted FIRST, so the codex line matches the
 *  competitor-proven byte shape; and for claude the wrapper is absent, keeping every line BYTE-IDENTICAL
 *  to the pre-1.1 plugin (a plain allow / deny-without-message is indistinguishable on the wire). This
 *  single helper is the ENTIRE agent seam for the decision lines — every builder below routes through it. */
function decisionLine(agent: AgentKind, hookSpecificOutput: object): string {
  return JSON.stringify(agent === "codex" ? { continue: true, hookSpecificOutput } : { hookSpecificOutput });
}

/** The frozen inner objects (agent-agnostic). ALLOW_HSO / the no-message DENY_HSO stay the pre-1.1 shape;
 *  decisionLine("claude", …) reproduces the old ALLOW_LINE / DENY_LINE byte-for-byte. */
const ALLOW_HSO = { hookEventName: "PermissionRequest", decision: { behavior: "allow" } } as const;
const DENY_HSO = { hookEventName: "PermissionRequest", decision: { behavior: "deny", message: "Denied from phone" } } as const;
/** Cap the phone's custom deny message so a runaway string can't bloat the stdout line the agent parses. */
const DENY_MESSAGE_MAX = 500;
/** The same bound on the phone's ANSWER string (symmetry with DENY_MESSAGE_MAX — a runaway phone string
 *  must never become an unbounded stdout line). Unlike a deny message, a truncated answer is USELESS:
 *  it can no longer re-match an option label, so it takes the silent-release path instead of being sent
 *  in mangled form. 500 is far above any legitimate answer — a 4-option multi-select of 60-char capped
 *  labels is ~250 chars. */
const ANSWER_MAX = 500;

/** What the hook must do with the phone's answer. A boolean cannot express this: "nothing was emitted"
 *  and "keep waiting" are DIFFERENT outcomes, and conflating them is what made a question's bare allow
 *  either a hard deny or an infinite poll. */
type DecisionOutcome =
  /** One decision line went to stdout — the hold is over. */
  | "emitted"
  /** NOTHING was emitted and the hold is over: the hook exits 0 silently, so CC proceeds with its own
   *  flow and shows the terminal picker ("answer at your Mac"). Used whenever a KNOWN verb cannot be
   *  honored for this tool — it can never be converted into a deny on any path. */
  | "released"
  /** An UNRECOGNIZED decision verb (a newer phone against an older plugin): swallow it and wait for one
   *  we understand. The ONLY case that keeps the hold open. */
  | "keep-polling";

/** Plain allow. EXCEPTION — ExitPlanMode (NOM-36): CC ignores a bare {behavior:"allow"} for the
 *  plan-exit approval — deny works (the plan is rejected) but a bare allow is a NO-OP: the plan is
 *  never approved and the session stays in plan mode. The fix echoes the tool's ORIGINAL input back
 *  via `updatedInput` — the same thing the open-vibe-island reference does for EVERY allow
 *  (BridgeServer's `updatedInput ?? payload.toolInput`). The echo is scoped to ExitPlanMode so every
 *  OTHER tool's allow stays BYTE-IDENTICAL to the frozen ALLOW line (decisionLine reproduces the
 *  pre-1.1 wire). The plugin already holds the original tool_input from stdin, so nothing new has to
 *  travel from the phone — the phone still just answers "allow". */
function allowLine(agent: AgentKind, toolName: string, toolInput: Record<string, unknown>): string {
  if (toolName === "ExitPlanMode") {
    return decisionLine(agent, { hookEventName: "PermissionRequest", decision: { behavior: "allow", updatedInput: toolInput } });
  }
  return decisionLine(agent, ALLOW_HSO);
}

/** Deny with the phone's custom message; an absent/empty/whitespace-only message degrades to the frozen
 *  no-message DENY line (so a plain "Deny" tap stays byte-identical to the old wire for claude). */
function denyLine(agent: AgentKind, message?: unknown): string {
  const m = typeof message === "string" ? message.trim().slice(0, DENY_MESSAGE_MAX) : "";
  if (m.length === 0) return decisionLine(agent, DENY_HSO);
  return decisionLine(agent, { hookEventName: "PermissionRequest", decision: { behavior: "deny", message: m } });
}

/** Allow + a session-scoped always-allow grant. CC's own `permission_suggestions` (already narrowly
 *  scoped — e.g. `Bash(bun test:*)`, or "allow this directory" for a Read outside the workspace) are used
 *  when present, each FORCED to `destination: "session"` (NOM-124): CC builds Bash-prefix suggestions with
 *  `localSettings`, which would persist the rule to `<project>/.claude/settings.local.json` beyond the
 *  "(this session)" grant the phone shows. Kept: allow `addRules`, `addDirectories`, and `setMode` except
 *  `bypassPermissions`/`dontAsk`; everything else is dropped. The whole-tool session rule is used ONLY when
 *  CC offered no suggestions at all (HEAD behaviour) — NEVER after filtering removed something, because
 *  bare `Read` is broader than the directory CC asked about; if nothing survives it is a plain allow.
 *
 *  CODEX COMPATIBILITY: Codex currently reserves `updatedPermissions` and rejects the ENTIRE hook
 *  decision when that field is present. A stale phone build may still offer "Always allow" for a Codex
 *  row, so fail safely to the supported plain-allow envelope instead of emitting a decision Codex drops
 *  and then showing a second approval dialog. The phone also keys its current-agent action policy from
 *  the encrypted `agent:"codex"` blob field and hides the unsupported persistent option. */
function allowAlwaysLine(agent: AgentKind, toolName: string, toolInput: Record<string, unknown>, suggestions: unknown): string {
  if (agent === "codex") return allowLine(agent, toolName, toolInput);
  if (!Array.isArray(suggestions) || suggestions.length === 0) {
    return allowWithPermissionsLine(agent, toolName, toolInput,
      [{ type: "addRules", rules: [{ toolName }], behavior: "allow", destination: "session" }]);
  }
  const scoped = sessionScopedSuggestions(suggestions);
  return scoped.length > 0 ? allowWithPermissionsLine(agent, toolName, toolInput, scoped) : allowLine(agent, toolName, toolInput);
}

/** CC's suggestions narrowed (see allowAlwaysLine) and re-scoped to the session (NOM-124). Exported for tests. */
export function sessionScopedSuggestions(suggestions: unknown): Record<string, unknown>[] {
  if (!Array.isArray(suggestions)) return [];
  const nonEmpty = (v: unknown): boolean => Array.isArray(v) && v.length > 0;
  return suggestions
    .filter((s): s is Record<string, unknown> => {
      if (!s || typeof s !== "object") return false;
      if (s.type === "addRules") return s.behavior === "allow" && nonEmpty(s.rules);
      if (s.type === "addDirectories") return nonEmpty(s.directories);
      if (s.type === "setMode") return typeof s.mode === "string" && s.mode !== "bypassPermissions" && s.mode !== "dontAsk";
      return false;
    })
    .map((s) => ({ ...s, destination: "session" }));
}

// ── The grant (`permissionGrant`) ─────────────────────────────────────────────────────────────────
//
// What an Always-allow tap REALLY grants, as STRUCTURED data the phone turns into a localized label
// ("Always allow `bun test` commands (this session)"). Computed here, at hold time, from the SAME inputs
// the answer line is built from (allowAlwaysLine), so the label and the rule cannot drift.
// DISPLAY-ONLY: the agent still decides what the rule matches.
//
// Wire format (README "Approval holds"): "" | entry ("\n" entry)*, entry = kind | kind ":" literal.
// The literal is everything after the FIRST ":" (it may hold ":"), has no control characters, and is
// capped. The phone shows the literal verbatim (never Markdown) and an unknown kind as "similar".
//   cmd:<prefix>  exact  domain:<host>  edit:<glob>  dir:<path>  dirs:<N>  edits  reads  fetches
//   searches  commands  planmode  automode  plans  tool:<raw tool id>  similar
// "" = the tap would only be a one-time allow (CC offered suggestions and none survived the filter, or
// OpenCode named no `always` pattern), and the phone then hides Always allow.

const GRANT_LITERAL_MAX = 80;
const GRANT_MAX = 240;

/** One entry: `kind` or `kind:literal` (control chars → space, literal capped). Pure. */
export function grantEntry(kind: string, literal?: string): string {
  if (literal === undefined) return kind;
  const clean = literal.replace(/[\u0000-\u001f\u007f]/g, " ");
  if (clean.length === 0) return "similar";
  return `${kind}:${clean.length <= GRANT_LITERAL_MAX ? clean : `${clean.slice(0, GRANT_LITERAL_MAX - 1)}…`}`;
}

/** Entries → the wire value: deduped, "\n"-joined. Any `similar`, or a value over the cap, collapses to
 *  `similar` — never a partial list that would understate the grant. Pure. */
export function joinGrant(entries: string[]): string {
  const uniq = [...new Set(entries.filter((e) => e.length > 0))];
  if (uniq.includes("similar")) return "similar";
  const out = uniq.join("\n");
  return out.length <= GRANT_MAX ? out : "similar";
}

/** `/Users/me/x` → `~/x` (display only). */
export function tildePath(path: string, home: string = homedir()): string {
  return home && (path === home || path.startsWith(`${home}/`)) ? `~${path.slice(home.length)}` : path;
}

/** `dir:<path>` for one folder, `dirs:<N>` for more. */
export function foldersGrant(dirs: string[], home?: string): string {
  if (dirs.length === 0) return "";
  return dirs.length === 1 ? grantEntry("dir", tildePath(dirs[0], home)) : grantEntry("dirs", String(dirs.length));
}

const SHELL_TOOLS = new Set(["Bash", "shell", "local_shell"]);
const EDIT_TOOLS = new Set(["Edit", "Write", "MultiEdit", "NotebookEdit"]);

function ruleGrant(rule: Record<string, unknown>): string {
  const tool = typeof rule.toolName === "string" ? rule.toolName : "";
  const content = typeof rule.ruleContent === "string" ? rule.ruleContent : "";
  if (!content) return tool === "ExitPlanMode" ? "plans" : grantEntry("tool", tool);
  if (SHELL_TOOLS.has(tool)) {
    if (content.endsWith(":*")) return grantEntry("cmd", content.slice(0, -2));
    // A `*` anywhere else is a wildcard (`npm run *`): never "this command" — show the rule itself.
    return content.includes("*") ? grantEntry("cmd", content) : "exact";
  }
  if (tool === "WebFetch" && content.startsWith("domain:")) return grantEntry("domain", content.slice("domain:".length));
  if (EDIT_TOOLS.has(tool)) return grantEntry("edit", content);
  return "similar";
}

const MODE_GRANT: Record<string, string> = { acceptEdits: "edits", plan: "planmode", auto: "automode" };

/** Claude Code's grant for an Always-allow tap: mirrors allowAlwaysLine exactly. Pure. */
export function claudeGrantText(toolName: string, suggestions: unknown, home?: string): string {
  if (!Array.isArray(suggestions) || suggestions.length === 0) {
    return toolName === "ExitPlanMode" ? "plans" : grantEntry("tool", toolName);
  }
  return joinGrant(sessionScopedSuggestions(suggestions).flatMap((s) => {
    if (s.type === "addRules") return (s.rules as unknown[]).filter((r): r is Record<string, unknown> => !!r && typeof r === "object").map(ruleGrant);
    if (s.type === "addDirectories") return [foldersGrant((s.directories as unknown[]).filter((d): d is string => typeof d === "string"), home)];
    return [MODE_GRANT[s.mode as string] ?? "similar"];
  }));
}

/** Allow carrying `updatedPermissions`. ExitPlanMode needs the same updatedInput echo as the plain
 *  allow (see allowLine / NOM-36) or the approval no-ops. Key order matches the reference: behavior,
 *  updatedInput, updatedPermissions. */
function allowWithPermissionsLine(agent: AgentKind, toolName: string, toolInput: Record<string, unknown>, updatedPermissions: unknown[]): string {
  const decision = toolName === "ExitPlanMode"
    ? { behavior: "allow", updatedInput: toolInput, updatedPermissions }
    : { behavior: "allow", updatedPermissions };
  return decisionLine(agent, { hookEventName: "PermissionRequest", decision });
}

/** The modes the phone's `allow_mode` verb may carry (NOM-54). Any other value is treated as an
 *  UNKNOWN verb (keep polling) — never guessed into a plain allow, never forwarded to CC. */
const ALLOW_MODES: ReadonlySet<string> = new Set(["acceptEdits", "auto"]);

/** Allow + switch the SESSION's permission mode — CC's own "Yes, and auto-accept edits" shape
 *  (`setMode` is exactly what CC's permission suggestions carry for that option). Session-scoped only,
 *  never persisted. CC 2.1.283's permission-update sink gates only `bypassPermissions` on availability;
 *  an unavailable `auto` is applied as-is and reverted to default by CC's next auto-mode gate recheck.
 *  An agent that cannot take `updatedPermissions` (AgentAdapter.allowMode absent) gets a plain allow. */
function allowModeLine(agent: AgentKind, toolName: string, toolInput: Record<string, unknown>, mode: string): string {
  if (!adapterFor(agent).allowMode) return allowLine(agent, toolName, toolInput);
  return allowWithPermissionsLine(agent, toolName, toolInput, [{ type: "setMode", mode, destination: "session" }]);
}

/** Allow + the phone's ANSWER to an AskUserQuestion, injected through `updatedInput`.
 *
 *  Verified against the shipped Claude Code bundle (v2.1.219, same code in 2.1.214+): the decision path
 *  drops a bare allow for any tool whose `requiresUserInteraction()` is true — AskUserQuestion,
 *  ExitPlanMode and the Cowork role picker — and falls through to the interactive picker. Supplying
 *  `updatedInput` is what makes CC skip its own ask and run the tool with OUR input; AskUserQuestion's
 *  schema declares `answers` ("User answers collected by the permission component"), so the tool body is
 *  then a pass-through. Two load-bearing details: the input is a `strictObject` (only questions/answers/
 *  annotations/metadata, `questions` required) — so the original tool_input is echoed VERBATIM and only
 *  `answers` is added — and the map is keyed by QUESTION TEXT, valued by an option LABEL. Multi-select
 *  needs no special case: CC's schema pre-processes the "A, B" joined form, which is exactly what the
 *  phone sends for a multi-select question.
 *
 *  FAIL-SAFE (the reason this returns `undefined` instead of degrading): on CC's HEADLESS path a bare
 *  {behavior:"allow"} on these tools converts to a hard DENY. So anything we cannot turn into a real
 *  answers map — a non-question tool, a missing/!array/empty `answers`, entries that resolve to nothing,
 *  DUPLICATE question texts, or an answers map that does not cover EVERY question — must emit NOTHING and
 *  RELEASE the hold (silent exit 0 → CC shows the terminal picker). Never a bare allow, never a guessed
 *  label, and never a partial map. */
function answerLine(
  agent: AgentKind,
  toolName: string,
  toolInput: Record<string, unknown>,
  answers: unknown,
  other?: unknown,
  notes?: unknown,
): string | undefined {
  if (!isAnswerTool(toolName, agent) || !Array.isArray(answers)) return undefined;
  // Zipped against the SAME usable-question list that built `permissionQuestions`, so index i of the
  // phone's array is index i of what the phone was SHOWN — a skipped entry can never shift the mapping.
  // The key is the ORIGINAL, untruncated question text (the blob's copy may be capped).
  const questions = usableQuestions(toolInput);
  if (questions.length === 0) return undefined;
  // DUPLICATE QUESTION TEXT: the map CC consumes is keyed by question text, so two questions carrying the
  // identical string collapse onto ONE key — the later answer overwrites the earlier and one question is
  // silently answered with the other's pick. Nothing on the wire can disambiguate them (the key IS the
  // text), so the payload is unanswerable: release, exactly like an ambiguous option label.
  if (new Set(questions.map((q) => q.text)).size !== questions.length) return undefined;
  // NOM-54 extras: optional positional arrays parallel to `answers` — free-text "Other" and per-question
  // notes. Present-but-malformed (not an array, wrong length, a non-string/non-null entry, over cap) is
  // unrepresentable → release. A NON-EMPTY extra for an agent whose channel cannot carry it
  // (AgentAdapter.answerExtras absent) also releases — silently dropping typed text is a lie.
  const otherTexts = extrasArray(other, questions.length);
  const noteTexts = extrasArray(notes, questions.length);
  if (otherTexts === undefined || noteTexts === undefined) return undefined;
  if (!answerExtrasAccepted(adapterFor(agent).answerExtras, otherTexts, noteTexts)) return undefined;
  const map: Record<string, string> = {};
  const annotations: Record<string, { notes?: string; preview?: string }> = {};
  for (let i = 0; i < questions.length; i += 1) {
    const a = answers[i];
    // A question left WITHOUT an answer (missing/non-string/blank entry) would make the map PARTIAL. CC's
    // behavior on a partial `answers` map is unverified — the tool body is a pass-through, so a missing
    // key could be read as an empty pick — and guessing wrong tells the user's session something they
    // never said. Same policy as every other unrepresentable answer: release to the terminal picker.
    // (A blank pick is fine when the user TYPED an "Other" answer instead — that text IS the answer.)
    if (typeof a !== "string") return undefined;
    const raw = a.trim();
    const typed = otherTexts[i];
    if (noteTexts[i].length > 0) annotations[questions[i].text] = { notes: noteTexts[i] };
    if (raw.length === 0) {
      if (typed.length === 0) return undefined;
      map[questions[i].text] = typed;
      continue;
    }
    // Bound the stdout line — by REFUSING, never by slicing. Truncating at ANSWER_MAX can land exactly
    // on a multi-select ", " boundary such that what SURVIVES is itself a valid but SHORTER real
    // selection (e.g. a 495-char label + ", Yes and more" slices to "<label>, Yes"), which would tell
    // CC the user picked something they never picked. An answer we cannot represent EXACTLY is
    // unanswerable, so release the hold and let the terminal picker handle it — same rule as an
    // unmatchable label below.
    if (raw.length > ANSWER_MAX) return undefined;
    const resolved = resolveAnswer(raw, questions[i].labels);
    // An answer we cannot pin to exactly one REAL option is unanswerable: sending a guess (or the
    // phone's capped echo) would tell CC the user picked something they never picked. Release instead.
    // Free text is NEVER inferred from a label mismatch: it only ever comes from `other[i]`.
    if (resolved === undefined) return undefined;
    map[questions[i].text] = typed.length > 0 ? `${resolved}, ${typed}` : resolved;
    // NOM-59: a single-select pick of exactly one label whose option carries a preview echoes the ORIGINAL
    // preview string — CC rejects anything that isn't byte-equal to one of the question's previews.
    const preview = questions[i].raw?.multiSelect === true || typed.length > 0
      ? "" : questions[i].previews[questions[i].labels.indexOf(resolved)] ?? "";
    if (preview.length > 0) annotations[questions[i].text] = { ...annotations[questions[i].text], preview };
  }
  // Every question answered, or nothing goes out (the loop above already released on the first gap; this
  // is the invariant stated as an assertion — an empty map can never be a bare allow either).
  if (Object.keys(map).length !== questions.length) return undefined;
  return decisionLine(agent, {
    hookEventName: "PermissionRequest",
    decision: {
      behavior: "allow",
      updatedInput: Object.keys(annotations).length > 0
        ? { ...toolInput, answers: map, annotations: { ...(toolInput.annotations as object | undefined), ...annotations } }
        : { ...toolInput, answers: map },
    },
  });
}

/** Whether an agent's `answerExtras` capability can carry these (normalized) extras: `true` takes both,
 *  `"other"` (Codex, NOM-63) takes typed Other but never a note, absent takes neither. Per-question
 *  eligibility for Other under `"other"` (the question's own isOther flag) is the caller's job. */
export function answerExtrasAccepted(cap: true | "other" | undefined, other: string[], notes: string[]): boolean {
  if (cap === true) return true;
  if (notes.some((t) => t.length > 0)) return false;
  return cap === "other" || other.every((t) => t.length === 0);
}

/** One NOM-54 extras array (`other` / `notes`), normalized to trimmed strings ("" = none). Absent →
 *  all-empty. `undefined` = unrepresentable (not an array, wrong length, a non-string/non-null entry,
 *  or a string over ANSWER_MAX — refused, never sliced, same rule as the answer itself). */
export function extrasArray(value: unknown, length: number): string[] | undefined {
  if (value === undefined || value === null) return Array.from({ length }, () => "");
  if (!Array.isArray(value) || value.length !== length) return undefined;
  const out: string[] = [];
  for (const entry of value) {
    if (entry === null || entry === undefined) { out.push(""); continue; }
    if (typeof entry !== "string") return undefined;
    const t = entry.trim();
    if (t.length > ANSWER_MAX) return undefined;
    out.push(t);
  }
  return out;
}

/** Map ONE question's answer string from the phone back onto that question's ORIGINAL option labels.
 *
 *  WHY this exists: the blob carries labels CAPPED at QUESTION_LABEL_MAX, so a long label reaches the
 *  phone with an ellipsis and comes back in that capped form. A label is an IDENTIFIER to CC (`answers`
 *  is validated against the tool's own options), not prose — echoing the capped string would silently
 *  change what the user chose. So every piece is re-matched to the full original and the ORIGINAL is
 *  what goes on the wire.
 *
 *  The whole string is tried as a single label FIRST, so an option label that itself contains a comma
 *  still round-trips; only then is the multi-select "A, B" form split. A piece that matches zero — or
 *  ambiguously more than one — original label makes the whole question unanswerable (`undefined`), which
 *  the caller turns into a silent release rather than a guess. */
function resolveAnswer(answer: string, labels: string[]): string | undefined {
  const matchOne = (piece: string): string | undefined => {
    // Accept the capped wire form AND the untruncated original (a phone that echoes the real label).
    const hits = Array.from(new Set(labels.filter((l) =>
      l === piece || capPermissionWireText(l, PERMISSION_QUESTION_LABEL_MAX) === piece
    )));
    return hits.length === 1 ? hits[0] : undefined;
  };
  const whole = matchOne(answer);
  if (whole !== undefined) return whole;
  const pieces = answer.split(",").map((p) => p.trim()).filter((p) => p.length > 0);
  if (pieces.length === 0) return undefined;
  const mapped: string[] = [];
  for (const piece of pieces) {
    const hit = matchOne(piece);
    if (hit === undefined) return undefined; // one bad piece poisons the whole answer — never partially apply
    mapped.push(hit);
  }
  return mapped.join(", "); // CC's schema pre-processes exactly this joined form for multi-select
}

// ---- operational trace ---------------------------------------------------------------------
//
// The hold hook is a long-lived, silent process: when the terminal (or Claude Code) kills it, the
// fail-open contract means it dies with NOTHING on stdout and no log — which makes a hold that never
// polls impossible to diagnose from the outside (the worker just sees a POST and then silence). This
// append-only trace is the one exception: a single-line JSON event stream at TRACE_PATH recording the
// hook's lifecycle (stdin, POST, hold decision, every poll begin/end, the answer, and — crucially —
// the terminating signal). It never writes to stdout and every append is best-effort (a trace error is
// swallowed), so it cannot break the fail-open posture. A killed-by-SIGKILL hold leaves a trace that
// simply ENDS with no `exit-event` line: that silence is itself the diagnostic signature.

/** Append-only JSON trace of the permission hold lifecycle (one event per line). */
export const TRACE_PATH = `${CC_DIR}/permission-trace.log`;
/** Truncate the trace at startup once it passes this size, so it can never grow unbounded. */
const TRACE_MAX_BYTES = 256 * 1024;

/** The ONLY thing an error is ever allowed to contribute to the trace: its CLASS and, when present, its
 *  `code` (an errno-style token like "ECONNREFUSED"). NEVER `String(e)` / `e.message` — the messages that
 *  reach this hook quote their INPUT, and this hook's input is the raw hook payload: a `JSON.parse`
 *  SyntaxError embeds the offending JSON (a Bash command with a token in it, a plan, a file path) into
 *  permission-trace.log, a plaintext file on disk. A name plus a code is enough to classify a failure. */
function errorTag(e: unknown): { error: string; code?: string } {
  const name = typeof (e as { name?: unknown })?.name === "string" ? (e as { name: string }).name : typeof e;
  const code = (e as { code?: unknown })?.code;
  return { error: name, ...(typeof code === "string" ? { code } : {}) };
}

/** The reported byte offset of a JSON syntax error, or undefined — DIGITS ONLY, extracted with a regex
 *  that cannot capture any surrounding text. Enough to locate a truncated stdin without logging it. */
function parseErrorPosition(e: unknown): number | undefined {
  const m = typeof (e as { message?: unknown })?.message === "string"
    ? /position (\d+)/.exec((e as { message: string }).message)
    : null;
  return m ? Number(m[1]) : undefined;
}

/** Sync single-line append of `{ts, pid, ...event}`. Sync so a buffered write can't be lost when the
 *  process is killed mid-hold. Best-effort: any fs error is swallowed (tracing must never surface). */
function appendTrace(path: string, event: object): void {
  try {
    appendFileSync(path, `${JSON.stringify({ ts: Date.now(), pid: process.pid, ...event })}\n`, { mode: 0o600 });
  } catch { /* tracing is best-effort — never let it break the hook */ }
}

let traceRotated = false;
/** Truncate-once at process startup if the log has grown past the cap (append-only otherwise). */
function rotateTraceOnce(path: string): void {
  if (traceRotated) return;
  traceRotated = true;
  try {
    if (statSync(path).size > TRACE_MAX_BYTES) truncateSync(path, 0);
  } catch { /* missing file or stat error — nothing to rotate */ }
}

let signalHandlersInstalled = false;
/** Set by the signal handler below; the hold loop reads it as `abandoned` (see runPermissionHook). */
let signalled = false;
/** Cuts the hold loop's between-rounds sleep short, so a signalled hold ends now, not a poll round later. */
let wakeHold: () => void = () => {};
/** A signalled process exits by this deadline even if the hold's withdraw never finishes. */
const SIGNAL_EXIT_GRACE_MS = 10_000;
/** The production trace sink: rotate-once, then a file appender — and, installed once per process,
 *  the signal/exit/error handlers that capture WHAT terminated the hold. Every handler records its
 *  cause and ends with exit 0 and nothing on stdout, preserving the fail-open contract. SIGKILL cannot
 *  be caught, so a SIGKILLed hold simply leaves the trace with no `exit-event` line — the signature of
 *  an external hard kill.
 *
 *  THE ONE SIGNAL PATH for every hook entry (Claude, Codex, Devin, Antigravity — OpenCode injects its
 *  own trace and never gets here). A signal does NOT exit on the spot: a hold is usually running, and
 *  its phone card must be withdrawn first (NOM-234: an immediate exit left the card up until the
 *  watchdog's prune). It marks the hold `abandoned` and wakes it; the hold's own abandoned exit then
 *  POSTs /v1/cc/decision/resolve (3 s cap), settles the row and returns, and the entry exits. When no
 *  hold is running the entry is already on its way out. The grace timer bounds all of it. Entries must
 *  not install their own signal handlers. */
function defaultTrace(): (event: object) => void {
  rotateTraceOnce(TRACE_PATH);
  const trace = (event: object): void => appendTrace(TRACE_PATH, event);
  if (!signalHandlersInstalled) {
    signalHandlersInstalled = true;
    for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
      process.on(sig, () => {
        trace({ event: "signal", signal: sig });
        signalled = true;
        wakeHold();
        setTimeout(() => process.exit(0), SIGNAL_EXIT_GRACE_MS).unref();
      });
    }
    // Class + code only (errorTag) — never the message: an error that escaped this far can still be a
    // parse/validation error quoting the raw hook payload, and the trace is a plaintext file.
    process.on("uncaughtException", (e) => { trace({ event: "uncaughtException", ...errorTag(e) }); process.exit(0); });
    process.on("unhandledRejection", (e) => { trace({ event: "unhandledRejection", ...errorTag(e) }); process.exit(0); });
    process.on("exit", (code) => appendTrace(TRACE_PATH, { event: "exit-event", code }));
  }
  return trace;
}

/** THE question predicate: is this tool ASKING THE HUMAN SOMETHING, rather than asking for permission?
 *
 *  The distinction is the whole reason the permission-mode gate below has an exemption. A permission
 *  MODE ("auto", "bypassPermissions", "dontAsk", "acceptEdits") auto-approves permission PROMPTS — which
 *  is exactly why holding those on the phone would be pointless. It can never auto-ANSWER a question:
 *  the agent is asking WHICH option the human wants, and no mode can answer that on the human's behalf.
 *
 *  Verified in the shipped CC bundle (2.1.222): the permission evaluator returns
 *  `{behavior:"ask", decisionReason:{reason:"requiresUserInteraction"}}` for a tool that declares
 *  `requiresUserInteraction()` BEFORE the bypassPermissions/dontAsk early-allow and before any
 *  allow-rule match — so AskUserQuestion reaches the PermissionRequest hook in EVERY mode, and the
 *  hook's `decision.updatedInput` is consumed by the one shared `runHooks()` implementation regardless
 *  of mode. That is why the answer path needs no mode-specific handling.
 *
 *  DELIBERATELY NARROWER than hook.ts's USER_BLOCKING_TOOLS (which also carries ExitPlanMode): a plan
 *  approval IS a permission-shaped approval, and an auto mode approving it is the mode working as
 *  designed. Only genuine questions are exempted. `request_user_input` is Codex's analogue; it is not
 *  reachable through today's Codex PermissionRequest manifest, but the predicate names the CONCEPT, not
 *  the reachable surface — the Codex reviewer/dialog gates below still apply to it. */
export function isQuestionTool(toolName: string): boolean {
  return toolName === "AskUserQuestion" || toolName === "request_user_input" || toolName === OPENCODE_QUESTION_TOOL;
}

/** OpenCode's question tool is literally named `question` — a first-class tool, not a permission. It is
 *  a PINNED CROSS-REPO CONTRACT: iOS matches this exact spelling (`CCEnvelopeCrypto.opencodeToolName`)
 *  to route the question matrix, so a frame whose `permissionToolName` differs by one character falls
 *  through to the ordinary Allow/Deny card and the user gets no options and no Dismiss warning.
 *
 *  WHY NOT JUST SEND `AskUserQuestion`. It would have been the shorter diff — this module's question
 *  machinery was built around Claude's spelling and keys on it in four places (`isQuestionTool`,
 *  `isAnswerTool`, and the summary + detail switches). But `permissionToolName` is what the phone shows
 *  and reasons about, not an internal shape tag, and iOS's `CCPermissionQuestion.isOwnQuestionChannel`
 *  reads (name, agent) TOGETHER to decide what to PROMISE: Claude's question rides the permission hook
 *  and a refusal is "none of these, think again", while OpenCode's `/question/{id}/reject` ENDS THE TURN
 *  and the card must warn the user so. Borrowing Claude's name for an OpenCode prompt would have made
 *  those two indistinguishable on the wire and silently dropped that warning. So the four switches were
 *  widened to name both spellings instead, and the wire keeps telling the truth about which tool asked. */
export const OPENCODE_QUESTION_TOOL = "question";

/** Tools whose decision is an ANSWER (an option the user picked) rather than an allow/deny — the ones
 *  whose phone answer is injected as tool input and whose bare allow must therefore be RELEASED, not
 *  emitted (see THE RELEASE RULE in emitDecision).
 *
 *  Deliberately NARROWER than isQuestionTool: Codex's `request_user_input` is a question but has no
 *  answer-injection channel on the hook surface, and folding it in here would change Codex behavior.
 *  The two members are Claude's `AskUserQuestion` and OpenCode's `question`, whose payload shapes
 *  ({question, options:[{label, description}]}) are field-for-field identical — which is why one
 *  code path serves both.
 *
 *  (name, agent) TOGETHER, exactly like the phone's `CCPermissionQuestion.isOwnQuestionChannel`.
 *  `question` is an ordinary lowercase word, and OpenCode is the only agent for which it names the
 *  question CHANNEL: a Claude or Codex MCP server exposing a tool called `question` would otherwise
 *  have its Allow silently swallowed by the release rule — the user taps Allow and nothing happens. */
function isAnswerTool(toolName: string, agent: AgentKind): boolean {
  return toolName === "AskUserQuestion"
    || (agent === "opencode" && toolName === OPENCODE_QUESTION_TOOL);
}

/** A concise, human-readable one-liner describing what the tool wants to do — shown on the phone's
 *  card next to Allow/Deny. Pure (unit-tested); never throws (a bad URL etc. falls back to the query
 *  or the tool name). */
export function buildPermissionSummary(toolName: string, toolInput: Record<string, unknown>): string {
  const str = (v: unknown): string | undefined => (typeof v === "string" && v.length > 0 ? v : undefined);
  const truncate = (s: string, n = 80): string => (s.length <= n ? s : `${s.slice(0, n - 1)}…`);
  switch (toolName) {
    case "Bash":
    // Codex shell tools carry the command in the SAME tool_input.command field; the switch keys purely on
    // tool_name (Codex + Claude names never collide) so these are additive, not an agent branch.
    case "shell":
    case "local_shell": {
      // Claude fills tool_input.description with the human-readable intent ("Run nomo-cc reset to clear
      // stale sessions and stop watchdog") and the desktop/CLI prompts headline it, so the phone card
      // leads with it too — the raw argv is the LEAST readable string available for a hook command or a
      // long pipeline, and it still rides in buildPermissionDetail below. Codex's shell/local_shell send
      // no description, so they keep the first command line exactly as before.
      const desc = str(toolInput.description);
      // Capped in code points so an astral character is never split into a lone surrogate. The cap
      // alone does not protect the command (80 control characters escape to ~480 JSON chars), so
      // runPermissionHook also sheds this description entirely before it lets the command go.
      if (desc) return capPermissionWireText(desc, 80);
      const cmd = str(toolInput.command);
      return cmd ? truncate(cmd.split("\n")[0]) : toolName;
    }
    // Codex apply_patch: a description if one is ever sent, else the files the V4A patch touches
    // (0.167 sends only the patch in tool_input.command — NOM-164).
    case "apply_patch": {
      const desc = str(toolInput.description);
      if (desc) return truncate(desc);
      const files = parseV4APatch(str(toolInput.command) ?? "");
      if (files.length > 1) return `Edit ${files.length} files`;
      if (files.length === 0) return toolName;
      const verb = files[0].kind === "added" ? "Add" : files[0].kind === "deleted" ? "Delete" : "Edit";
      return truncate(`${verb} ${basename(files[0].path)}`);
    }
    case "Edit":
    case "MultiEdit":
    case "Write":
    case "Read":
    case "NotebookEdit": {
      const fp = str(toolInput.file_path);
      return fp ? basename(fp) : toolName;
    }
    case "WebFetch":
    case "WebSearch": {
      const url = str(toolInput.url);
      if (url) {
        try { return new URL(url).host; } catch { /* not a URL — fall through to the query */ }
      }
      const query = str(toolInput.query);
      return query ? truncate(query) : toolName;
    }
    // ExitPlanMode fires a PermissionRequest carrying the whole plan in tool_input.plan (verified on CC
    // 2.1.216): the summary is a fixed prompt — the plan markdown itself rides in the detail field.
    case "ExitPlanMode":
      return "Approve Claude's plan";
    // AskUserQuestion holds like any other tool now: the summary is the FIRST question's text (CC sends
    // 1–4; the phone's card leads with it), the option list rides separately in `permissionQuestions`.
    // OpenCode's `question` tool carries the identical {question, options:[{label,description}]}
    // payload, so it takes the same arm rather than a copy of it.
    case "AskUserQuestion": case OPENCODE_QUESTION_TOOL: {
      const q = str(firstQuestionText(toolInput));
      return q ? truncate(q) : toolName;
    }
    // A standalone Codex TUI question deliberately does NOT send its options to the phone: without an
    // attached app-server there is no transport on which to inject a selected option. The prompt itself
    // is still useful and honest as the card summary beside Deny / Open on Mac.
    case "request_user_input": {
      const questions = Array.isArray(toolInput.questions) ? toolInput.questions : [];
      const q = questions.find((raw) => {
        const question = (raw as { question?: unknown } | null)?.question;
        return typeof question === "string" && question.length > 0;
      }) as { question?: unknown } | undefined;
      return typeof q?.question === "string" ? truncate(q.question) : toolName;
    }
    // NOM-167: MCP tools, both agents: `mcp__<server>__<tool>` → "<server> · <tool words>". A Claude
    // connector's server is `claude_ai_<Name>` ("claude_ai_Google_Drive" → "Google Drive").
    default: {
      const mcp = /^mcp__(.+?)__(.+)$/.exec(toolName);
      if (mcp) {
        const words = (s: string): string => s.replace(/[_-]+/g, " ").trim();
        const server = words(mcp[1].replace(/^claude_ai_/, ""));
        const tool = words(mcp[2]);
        return server && tool ? truncate(`${server} · ${tool}`) : toolName;
      }
      return toolName;
    }
  }
}

// ---- NOM-166: the edit diff the phone shows before Allow -------------------------------------------
//
// One structured shape for Codex apply_patch (V4A text) and Claude Code Edit/MultiEdit/Write. Neither
// source carries line numbers, so lines have none. A Delete File carries no content, so its removed
// count is null (unknown) and the summary flags it.

export interface PermissionDiffLine { t: "ctx" | "add" | "del"; s: string }
export interface PermissionDiffHunk { header?: string; lines: PermissionDiffLine[] }
export interface PermissionDiffFile {
  path: string;
  kind: "modified" | "added" | "deleted" | "renamed";
  /** Rename source (kind "renamed" only). */
  from?: string;
  added: number;
  /** null = unknown (a deleted file's content is not in the patch; an overwritten file's old content). */
  removed: number | null;
  hunks: PermissionDiffHunk[];
}
/** `removed` sums the KNOWN counts; `removedUnknown` (present only when true) says at least one file's
 *  count is unknown, so the phone renders "−4+" rather than a number it cannot vouch for. */
export interface PermissionDiffSummary { files: number; added: number; removed: number; removedUnknown?: true }
/** The blob's bounded preview. `truncated` (present only when true): files, lines or line text were left
 *  out — the full patch is `permissionDetail` (pulled via the permission-detail full-text path when
 *  `permissionDetailOmitted` says the blob copy was cut). */
export interface PermissionDiff { files: PermissionDiffFile[]; truncated?: true }

/** Parse V4A patch text (Codex apply_patch). Pure, never throws; unrecognized lines are skipped. */
export function parseV4APatch(text: string): PermissionDiffFile[] {
  const files: PermissionDiffFile[] = [];
  let file: PermissionDiffFile | undefined;
  let hunk: PermissionDiffHunk | undefined;
  for (const line of text.split("\n")) {
    const head = /^\*\*\* (Update|Add|Delete) File: (.+)$/.exec(line);
    if (head) {
      const kind = head[1] === "Add" ? "added" : head[1] === "Delete" ? "deleted" : "modified";
      file = { path: head[2].trim(), kind, added: 0, removed: kind === "deleted" ? null : 0, hunks: [] };
      files.push(file);
      hunk = undefined;
      continue;
    }
    if (!file) continue;
    const move = /^\*\*\* Move to: (.+)$/.exec(line);
    if (move) { file.from = file.path; file.path = move[1].trim(); file.kind = "renamed"; continue; }
    if (line.startsWith("***")) continue; // End Patch / End of File
    if (line.startsWith("@@")) {
      const header = line.slice(2).trim();
      hunk = { ...(header ? { header } : {}), lines: [] };
      file.hunks.push(hunk);
      continue;
    }
    const t = line[0] === "+" ? "add" : line[0] === "-" ? "del" : line[0] === " " ? "ctx" : undefined;
    if (!t) continue; // ponytail: a bare "" context line is dropped; Codex models emit " " for those
    if (!hunk) { hunk = { lines: [] }; file.hunks.push(hunk); }
    hunk.lines.push({ t, s: line.slice(1) });
    if (t === "add") file.added += 1;
    else if (t === "del" && file.removed !== null) file.removed += 1;
  }
  return files;
}

/** Context lines kept around each change; changes whose context would overlap share one hunk. */
const DIFF_CONTEXT_LINES = 3;
/** Myers is abandoned past this many edits (≈1,000 changed lines). It bounds the O(D²) trace memory
 *  (~16 MB at the cap) and is the cap that bites in practice: a 20k-line shuffle hits it in ~35 ms
 *  (M-series Mac, bun). The work cap is the backstop for the O((N+M)·D) snake-following worst case; no
 *  realistic input measured reaches it. Over either cap → the one-block diff (see diffHunks). */
const DIFF_MAX_EDITS = 2000;
const DIFF_MAX_WORK = 4_000_000;

/** Myers O(ND) shortest edit script between two id arrays, or undefined when it would exceed the caps.
 *  Ops are ctx/del/add over indices into a and b. */
function myers(a: Int32Array, b: Int32Array): ("ctx" | "del" | "add")[] | undefined {
  const n = a.length, m = b.length, off = n + m + 1;
  const v = new Int32Array(2 * off + 1);
  const trace: Int32Array[] = [];
  let work = 0;
  for (let d = 0; d <= n + m; d++) {
    if (d > DIFF_MAX_EDITS) return undefined;
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
      let y = x - k;
      const x0 = x;
      while (x < n && y < m && a[x] === b[y]) { x++; y++; }
      work += x - x0 + 1;
      v[off + k] = x;
      if (x >= n && y >= m) {
        trace.push(v.slice(off - d, off + d + 1));
        return backtrack(trace, n, m);
      }
    }
    if (work > DIFF_MAX_WORK) return undefined;
    trace.push(v.slice(off - d, off + d + 1));
  }
  return undefined; // unreachable: d = n + m always ends
}

function backtrack(trace: Int32Array[], n: number, m: number): ("ctx" | "del" | "add")[] {
  const ops: ("ctx" | "del" | "add")[] = [];
  let x = n, y = m;
  for (let d = trace.length - 1; d > 0; d--) {
    const prev = trace[d - 1];
    const at = (k: number): number => prev[k + d - 1];
    const k = x - y;
    const down = k === -d || (k !== d && at(k - 1) < at(k + 1));
    const px = at(down ? k + 1 : k - 1);
    const mx = down ? px : px + 1;            // the point right after this edit…
    const my = mx - k;                        // …lies on diagonal k, where the snake to (x, y) starts
    while (x > mx && y > my) { ops.push("ctx"); x--; y--; }
    if (down) { ops.push("add"); y--; } else { ops.push("del"); x--; }
  }
  while (x > 0 && y > 0) { ops.push("ctx"); x--; y--; }
  return ops.reverse();
}

/** The old→new line diff as hunks: shared leading/trailing lines are trimmed first, the middle gets a
 *  bounded Myers diff, and each change keeps DIFF_CONTEXT_LINES of context (overlapping ones merge). Past
 *  the caps the middle is one del block + one add block — every line still real, counts inflated. */
function diffHunks(oldText: string, newText: string): PermissionDiffHunk[] {
  const split = (s: string): string[] => (s.length === 0 ? [] : s.replace(/\n$/, "").split("\n"));
  const a = split(oldText);
  const b = split(newText);
  let pre = 0;
  while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre += 1;
  let suf = 0;
  while (suf < a.length - pre && suf < b.length - pre && a[a.length - 1 - suf] === b[b.length - 1 - suf]) suf += 1;
  const am = a.slice(pre, a.length - suf), bm = b.slice(pre, b.length - suf);
  const ids = new Map<string, number>();
  const id = (s: string): number => { let i = ids.get(s); if (i === undefined) ids.set(s, (i = ids.size)); return i; };
  const ops = am.length > 0 && bm.length > 0
    ? myers(Int32Array.from(am, id), Int32Array.from(bm, id)) : undefined;
  const lines: PermissionDiffLine[] = a.slice(0, pre).map((s) => ({ t: "ctx", s }));
  if (ops) {
    let i = 0, j = 0;
    let run: { del: PermissionDiffLine[]; add: PermissionDiffLine[] } = { del: [], add: [] };
    const flush = (): void => { lines.push(...run.del, ...run.add); run = { del: [], add: [] }; };
    for (const op of ops) {
      if (op === "ctx") { flush(); lines.push({ t: "ctx", s: am[i++] }); j++; }
      else if (op === "del") run.del.push({ t: "del", s: am[i++] });
      else run.add.push({ t: "add", s: bm[j++] });
    }
    flush();
  } else {
    for (const s of am) lines.push({ t: "del", s });
    for (const s of bm) lines.push({ t: "add", s });
  }
  for (const s of a.slice(a.length - suf)) lines.push({ t: "ctx", s });
  // Group: a change within 2×context of the previous one extends its hunk.
  const hunks: PermissionDiffHunk[] = [];
  let cur: PermissionDiffLine[] | undefined;
  let last = -1;
  const close = (): void => { if (cur) { cur.push(...lines.slice(last + 1, last + 1 + DIFF_CONTEXT_LINES)); hunks.push({ lines: cur }); } };
  lines.forEach((l, c) => {
    if (l.t === "ctx") return;
    if (cur && c - last - 1 <= 2 * DIFF_CONTEXT_LINES) cur.push(...lines.slice(last + 1, c + 1));
    else { close(); cur = lines.slice(Math.max(0, c - DIFF_CONTEXT_LINES), c + 1); }
    last = c;
  });
  close();
  return hunks;
}

const count = (hunks: PermissionDiffHunk[], t: "add" | "del"): number =>
  hunks.reduce((n, h) => n + h.lines.filter((l) => l.t === t).length, 0);

/** A Write over an existing file diffs against it only up to this size; bigger → the all-additions card. */
// 2 MiB covers a ~12k-line bun.lock (1.4 MB): exact diff in 4-16 ms for 80-600 changed lines; a 2 MiB
// full rewrite hits the Myers edit cap and falls back to one block in ~60 ms (measured 2026-11-10).
export const OVERWRITE_DIFF_MAX_BYTES = 2 << 20;

/** The text a Write is about to overwrite: the string, null (no such file — the Write creates it), or
 *  undefined (exists but is not read here → no diff, the plain card). `file_path` is agent input, so:
 *  stat first (follows a symlink but opens nothing), open only a regular file under the cap, O_NONBLOCK
 *  so a path swapped for a FIFO after the stat still cannot block the hook, and re-check the opened fd.
 *  Strict UTF-8 with no NUL, else undefined. Never throws. */
function readOverwrittenText(path: string): string | null | undefined {
  let fd: number | undefined;
  try {
    const st = statSync(path);
    if (!st.isFile() || st.size > OVERWRITE_DIFF_MAX_BYTES) return undefined;
    fd = openSync(path, fsConstants.O_RDONLY | fsConstants.O_NONBLOCK);
    const fst = fstatSync(fd);
    if (!fst.isFile() || fst.size > OVERWRITE_DIFF_MAX_BYTES) return undefined;
    const bytes = readFileSync(fd);
    if (bytes.length > OVERWRITE_DIFF_MAX_BYTES || bytes.includes(0)) return undefined;
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    return code === "ENOENT" || code === "ENOTDIR" ? null : undefined;
  } finally {
    if (fd !== undefined) try { closeSync(fd); } catch { /* already closed */ }
  }
}

/** The FULL diff for an edit-shaped tool, or undefined (any other tool, or an input without content —
 *  OpenCode's mapped `Edit` carries only file_path). Pure apart from Write's bounded read of the file it
 *  overwrites (readOverwrittenText). */
export function buildPermissionDiff(toolName: string, toolInput: Record<string, unknown>): PermissionDiffFile[] | undefined {
  const str = (v: unknown): string | undefined => (typeof v === "string" ? v : undefined);
  const path = str(toolInput.file_path);
  const files = (hunks: PermissionDiffHunk[], kind: PermissionDiffFile["kind"] = "modified", removedUnknown = false): PermissionDiffFile[] =>
    [{ path: path!, kind, added: count(hunks, "add"), removed: removedUnknown ? null : count(hunks, "del"), hunks }];
  switch (toolName) {
    case "apply_patch": {
      const parsed = parseV4APatch(str(toolInput.command) ?? "");
      return parsed.length > 0 ? parsed : undefined;
    }
    case "Edit": {
      const o = str(toolInput.old_string), n = str(toolInput.new_string);
      return path && o !== undefined && n !== undefined ? files(diffHunks(o, n)) : undefined;
    }
    case "MultiEdit": {
      const edits = Array.isArray(toolInput.edits) ? toolInput.edits as { old_string?: unknown; new_string?: unknown }[] : [];
      const hunks = edits.flatMap((e) => typeof e?.old_string === "string" && typeof e.new_string === "string"
        ? diffHunks(e.old_string, e.new_string) : []);
      return path && hunks.length > 0 ? files(hunks) : undefined;
    }
    case "Write": {
      const content = str(toolInput.content);
      if (!path || content === undefined) return undefined;
      // An overwrite's old content is not in the input, so it is read from disk (same E2E blob as an
      // Edit's old_string). Unreadable/over-cap/binary → NO diff (like GitHub's "too large to show"):
      // all-green "+17500" would read as a brand-new file. The card falls back to the plain summary.
      const old = readOverwrittenText(path);
      if (old === null) return files(diffHunks("", content), "added");
      if (old === undefined) return undefined;
      return files(diffHunks(old, content));
    }
    default: return undefined;
  }
}

/** The diff rendered back to V4A text — the `permissionDetail` for Claude Code edits, so old apps show
 *  the change in their hero block and the full-text pull carries one format for both agents. Codex's own
 *  patch text is used verbatim instead. */
function renderV4A(files: PermissionDiffFile[]): string {
  const out: string[] = [];
  for (const f of files) {
    out.push(`*** ${f.kind === "added" ? "Add" : f.kind === "deleted" ? "Delete" : "Update"} File: ${f.path}`);
    for (const h of f.hunks) {
      if (f.kind !== "added") out.push(h.header ? `@@ ${h.header}` : "@@");
      for (const l of h.lines) out.push(`${l.t === "add" ? "+" : l.t === "del" ? "-" : " "}${l.s}`);
    }
  }
  return out.join("\n");
}

/** One line's text cap in the preview (a minified line must not eat the whole frame). */
const DIFF_LINE_MAX = 240;
/** Soft cap on the preview's JSON so the old-app `permissionDetail` keeps some room in the same frame.
 *  ponytail: fixed split; make it budget-relative if the preview proves too short on real patches. */
const DIFF_PREVIEW_MAX_CHARS = 1400;

/** The preview with the first `k` lines (across files, in order). A file whose first line is past `k`
 *  is left out; a file with no lines rides while everything before it fits. */
function previewDiff(files: PermissionDiffFile[], k: number): PermissionDiff {
  let left = k;
  let truncated = false;
  const out: PermissionDiffFile[] = [];
  for (const f of files) {
    const total = f.hunks.reduce((n, h) => n + h.lines.length, 0);
    if (left <= 0 && (total > 0 || truncated)) { truncated = true; break; }
    const hunks: PermissionDiffHunk[] = [];
    for (const h of f.hunks) {
      if (left <= 0) { truncated = true; break; }
      const lines = h.lines.slice(0, left).map((l) => {
        const s = capPermissionWireText(l.s, DIFF_LINE_MAX);
        if (s !== l.s) truncated = true;
        return { t: l.t, s };
      });
      if (lines.length < h.lines.length) truncated = true;
      left -= lines.length;
      hunks.push({ ...(h.header ? { header: h.header } : {}), lines });
    }
    out.push({ ...f, hunks });
  }
  return { files: out, ...(truncated ? { truncated: true as const } : {}) };
}

/** The `diffSummary` + `diff` tail, fitted LAST into the sealed frame. `frame` must already hold every
 *  key that rides before it at its WORST case (the caller reserves the full omitted count, so the
 *  full-text pointer always fits beside the diff). Sheds preview lines, then the preview, then the
 *  summary — never anything in `frame`. Pure, never throws. */
export function fitPermissionDiff(
  frame: Record<string, unknown>, files: PermissionDiffFile[] | undefined, maxChars: number = BLOB_FIT_CHARS,
): { diffSummary?: PermissionDiffSummary; diff?: PermissionDiff } {
  if (!files || files.length === 0) return {};
  const encoder = new TextEncoder();
  const fits = (tail: object): boolean =>
    sealedBlobChars(encoder.encode(JSON.stringify({ ...frame, ...tail })).length) <= maxChars;
  const unknown = files.some((f) => f.removed === null);
  const diffSummary: PermissionDiffSummary = {
    files: files.length,
    added: files.reduce((n, f) => n + f.added, 0),
    removed: files.reduce((n, f) => n + (f.removed ?? 0), 0),
    ...(unknown ? { removedUnknown: true as const } : {}),
  };
  if (!fits({ diffSummary })) return {};
  const ok = (k: number): boolean => {
    const diff = previewDiff(files, k);
    return JSON.stringify(diff).length <= DIFF_PREVIEW_MAX_CHARS && fits({ diffSummary, diff });
  };
  if (!ok(0)) return { diffSummary };
  let lo = 0;
  let hi = files.reduce((n, f) => n + f.hunks.reduce((m, h) => m + h.lines.length, 0), 0);
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (ok(mid)) lo = mid; else hi = mid - 1;
  }
  const diff = previewDiff(files, lo);
  return diff.files.length > 0 ? { diffSummary, diff } : { diffSummary };
}

/** Fuller context for the phone card (the append-last `permissionDetail` blob field, shown under the
 *  one-line summary). Bash → the full command (ALL lines, unlike the first-line-only summary); the file
 *  tools → the full path; WebFetch/WebSearch → the full url or query; ExitPlanMode → the WHOLE plan
 *  markdown; else "". NOT length-capped here (it used to be a flat 400 chars, which silently amputated
 *  every plan-mode plan — NOM-38): the only real ceiling is the sealed frame's, and `fitPermissionDetail`
 *  applies exactly that at the seal site, keeping as much text as the wire can carry and reporting how
 *  much it had to drop. `MAX_DETAIL_CHARS` is only a sanity bound so a pathological tool_input can't make
 *  the fit's JSON work unbounded (its loss is counted too). Pure and never throws. */
export function buildPermissionDetail(
  toolName: string, toolInput: Record<string, unknown>, precomputedDiff?: PermissionDiffFile[],
): string {
  const str = (v: unknown): string | undefined => (typeof v === "string" && v.length > 0 ? v : undefined);
  switch (toolName) {
    case "Bash": case "shell": case "local_shell": { const c = str(toolInput.command); return c ?? ""; }
    // NOM-166: edits carry the patch as V4A text (Codex's verbatim, Claude Code's rendered from the
    // diff) — old apps show it in the hero block, and a cut copy is pulled whole via permission-detail.
    case "apply_patch": return str(toolInput.command) ?? str(toolInput.description) ?? "";
    case "Edit": case "MultiEdit": case "Write": {
      const diff = precomputedDiff ?? buildPermissionDiff(toolName, toolInput);
      return diff ? renderV4A(diff) : str(toolInput.file_path) ?? "";
    }
    case "Read": case "NotebookEdit": {
      const fp = str(toolInput.file_path); return fp ?? "";
    }
    case "WebFetch": { const u = str(toolInput.url); return u ?? ""; }
    case "WebSearch": { const q = str(toolInput.query); return q ?? ""; }
    case "ExitPlanMode": { const p = str(toolInput.plan); return p ?? ""; }
    // AskUserQuestion: DELIBERATELY empty, so the key is OMITTED from the blob. The question text
    // already rides twice — `permissionSummary` (80-char form) and `permissionQuestions[0].q` (240) —
    // and a third full copy competed with the option list for the same 3072-char ceiling, which is what
    // pushed real frames over the worker's cap. CONTRACT the phone must honor: for a question card,
    // render the prompt from `permissionQuestions`, never from `permissionDetail`.
    case "AskUserQuestion": case OPENCODE_QUESTION_TOOL: return "";
    default: return "";
  }
}

/** One question as it rides the sealed blob: compact keys to spend as little of the 3072-char ceiling
 *  as possible — q(uestion), h(eader), m(ultiSelect), o(ption labels), and optional d(escriptions).
 *  Mirrored 1:1 by the phone. */
export interface PermissionQuestion {
  q: string;
  h?: string;
  m?: boolean;
  o: string[];
  d?: string[];
  /** NOM-59: option previews (markdown, or an HTML fragment), aligned with `o`; null = that option has
   *  none. Single-select only, omitted when no option has one. Shed FIRST under budget pressure. */
  p?: (string | null)[];
  /** NOM-63: this question accepts free-text "Other" (the answer verb's `other[i]`). Set only for a Codex
   *  question with isOther — Claude Code questions always accept Other and never carry it. */
  x?: true;
}

/** Longest question text kept in the blob (display only — the answers map is keyed by the ORIGINAL,
 *  untruncated text, so a capped question can still be answered). */
const QUESTION_TEXT_MAX = 240;
/** Longest option label kept in the blob. */
export const PERMISSION_QUESTION_LABEL_MAX = 60;
/** Longest option description kept in the blob. Generous on purpose: the description is the ONLY place
 *  an option explains itself, and the phone opens the selected row to its full height to show it — so a
 *  description cut at 160 made that opening pointless. This is a SANITY ceiling, not a budget: when the
 *  frame is tight `fitPermissionDetail` steps the real cap down rung by rung (see
 *  QUESTION_DESCRIPTION_LADDER), so a long description costs detail text before it costs itself. */
const QUESTION_DESCRIPTION_MAX = 600;

/** Description caps `fitPermissionDetail` tries, widest first, before the picker gives up its
 *  descriptions ENTIRELY. Without these rungs the choice was all-or-nothing — one fat description sank
 *  every description on the card — which is exactly what a wider ceiling would have made common. */
const QUESTION_DESCRIPTION_LADDER = [400, 280, 200, 160, 120, 80];

/** Longest option preview kept in the blob (NOM-59). Display only — the answer path echoes the ORIGINAL
 *  preview from tool_input, never this capped copy (CC validates it strictly against the options). */
const QUESTION_PREVIEW_MAX = 600;

/** `questions` with every description re-capped at `max`. Positional alignment is untouched: an empty
 *  description stays empty, so `d` never stops lining up with `o`. */
function withDescriptionCap(questions: PermissionQuestion[], max: number): PermissionQuestion[] {
  return questions.map((question) => question.d === undefined
    ? question
    : { ...question, d: question.d.map((description) => capPermissionWireText(description, max)) });
}

/** Ellipsis-cap shared by the blob builder and the answer re-mapper, so the two can never disagree
 *  about what the phone was actually shown. Count Unicode code points rather than UTF-16 code units
 *  so an astral character can never be split into an invalid lone surrogate. */
export function capPermissionWireText(value: string, max: number): string {
  const characters = Array.from(value);
  return characters.length <= max ? value : `${characters.slice(0, max - 1).join("")}…`;
}

/** One raw CC question, narrowed. */
type RawQuestion = { question?: unknown; header?: unknown; multiSelect?: unknown; options?: unknown; isOther?: unknown } | null;

/** A question CC sent that is both SHOWABLE and ANSWERABLE, with its ORIGINAL (untruncated) text,
 *  option labels, and positionally aligned descriptions. */
interface UsableQuestion { text: string; raw: RawQuestion; labels: string[]; descriptions: string[]; previews: string[] }

/** THE single question filter. `buildPermissionQuestions` (what the phone renders) and `answerLine`
 *  (what the phone's positional answers zip against) both derive from this list, so an entry skipped
 *  here is skipped IDENTICALLY on both ends and can never shift the answers off their questions.
 *
 *  Two invariants, both required for that alignment:
 *  - non-empty question text (CC's schema makes `question` required — defence in depth), and
 *  - at least ONE usable option label. A zero-option question is not answerable, so the phone MUST NOT
 *    render it as an answer row; if it filtered such a row out on its side, its positional `answers`
 *    array would shift onto the WRONG question. Enforcing it here — the side that owns both ends —
 *    makes that class of bug structurally impossible. */
function usableQuestions(toolInput: Record<string, unknown>): UsableQuestion[] {
  const qs = toolInput.questions;
  if (!Array.isArray(qs)) return [];
  // NOM-60: CC's extended schema lets a question be `kind: "text" | "number"` — no option list to pick
  // from. A picker covering only SOME of the questions would make the answers map partial, so ANY
  // non-choice question drops the whole picker (the phone shows deny-only / answer at the Mac).
  if (qs.some((q) => (q as { kind?: unknown } | null)?.kind !== undefined && (q as { kind?: unknown }).kind !== "choice")) return [];
  const out: UsableQuestion[] = [];
  for (const raw of qs as RawQuestion[]) {
    const text = typeof raw?.question === "string" ? raw.question : "";
    if (text.length === 0) continue;
    const labels: string[] = [];
    const descriptions: string[] = [];
    const previews: string[] = [];
    if (Array.isArray(raw?.options)) {
      for (const opt of raw.options) {
        const label = (opt as { label?: unknown } | null)?.label;
        if (typeof label === "string" && label.length > 0) {
          labels.push(label);
          const description = (opt as { description?: unknown } | null)?.description;
          descriptions.push(typeof description === "string" ? description : "");
          const preview = (opt as { preview?: unknown } | null)?.preview;
          previews.push(typeof preview === "string" ? preview : "");
        }
      }
    }
    if (labels.length === 0) continue;
    out.push({ text, raw, labels, descriptions, previews });
  }
  return out;
}

/** The first showable question's raw text, or "" — shared by the summary and the detail builders. */
function firstQuestionText(toolInput: Record<string, unknown>): string {
  return usableQuestions(toolInput)[0]?.text ?? "";
}

/** The AskUserQuestion choice list, compacted for the wire: one entry per question with its text, the
 *  optional short header, the multi-select flag (present only when true), option labels, and aligned
 *  option descriptions when at least one is non-empty. Descriptions are capped and remain the first
 *  field shed by `fitPermissionDetail` under wire-budget pressure. Returns [] for any tool that isn't
 *  a question (no `questions` array), so the blob field is simply absent for every other tool.
 *
 *  Pure, never throws: an entry with no text or NO usable option (unanswerable — see usableQuestions)
 *  is skipped rather than poisoning the hold. Truncation is display-only — `answerLine` re-maps the
 *  phone's echo back onto the ORIGINAL labels, so a capped label never reaches CC. */
export function buildPermissionQuestions(toolInput: Record<string, unknown>, capped: boolean = true): PermissionQuestion[] {
  // NOM-239: `capped: false` is the SAME list uncut — the `permission-questions` full text. One builder,
  // so the pulled set has the blob's keys, key order, length and question order by construction.
  const cap = (value: string, max: number): string => capped ? capPermissionWireText(value, max) : value;
  return usableQuestions(toolInput).map(({ text, raw, labels, descriptions, previews }) => {
    const wireDescriptions = descriptions.map((description) => cap(description, QUESTION_DESCRIPTION_MAX));
    return {
      q: cap(text, QUESTION_TEXT_MAX),
      ...(typeof raw?.header === "string" && raw.header.length > 0 ? { h: raw.header } : {}),
      ...(raw?.multiSelect === true ? { m: true } : {}),
      o: labels.map((l) => cap(l, PERMISSION_QUESTION_LABEL_MAX)),
      ...(wireDescriptions.some((description) => description.length > 0) ? { d: wireDescriptions } : {}),
      // CC only renders previews for single-select questions, so a multi-select never carries `p`.
      ...(raw?.multiSelect !== true && previews.some((pv) => pv.length > 0)
        ? { p: previews.map((pv) => pv.length > 0 ? cap(pv, QUESTION_PREVIEW_MAX) : null) }
        : {}),
      // NOM-63: only renderableCodexUserInput carries isOther (Codex app-server questions); CC never does.
      ...(raw?.isOther === true ? { x: true as const } : {}),
    };
  });
}

/** NOM-239: the `permission-questions` full text for a card whose questions were cut — the uncut set
 *  (buildPermissionQuestions(toolInput, false)) as a JSON STRING, the `content` the phone decodes with
 *  the blob's own question decoder. Undefined when nothing was cut, and when the JSON would pass
 *  RECORD_FULL_TEXT_MAX_CHARS: cut JSON is unreadable, so an absurd set sends nothing and the phone keeps
 *  the preview (which is why a questions copy is always `complete:true`). Pure. */
export function questionsFullText(full: PermissionQuestion[], truncated: boolean | undefined): string | undefined {
  if (!truncated || full.length === 0) return undefined;
  const json = JSON.stringify(full);
  // Fast path: UTF-16 length is never below the code-point count, so a short string is in without a scan.
  if (json.length <= RECORD_FULL_TEXT_MAX_CHARS) return json;
  return Array.from(json).length <= RECORD_FULL_TEXT_MAX_CHARS ? json : undefined;
}

/** Sanity bound on the raw detail before fitting — nothing near it could ever fit, and it keeps the
 *  binary search's JSON work bounded on a pathological input. Text dropped here is still COUNTED into
 *  `omitted`, so the phone's "N characters omitted" note stays truthful. */
const MAX_DETAIL_CHARS = 20_000;

/** Fit `detail` into the sealed decisionPending frame: return the longest prefix whose SEALED blob still
 *  fits `maxChars`, plus how many characters had to be dropped (0 = the whole thing rode).
 *
 *  Why a fit instead of a flat cap: an ExitPlanMode plan is the entire plan markdown, and a flat 400-char
 *  cap cut ~90% of a typical one before it ever left the Mac (NOM-38). The real constraint is the sealed
 *  frame's size, which depends on the OTHER blob fields (title/label/model/…), so the budget is computed
 *  against the exact payload we are about to seal rather than guessed.
 *
 *  Honest-truncation contract: when text is dropped the kept prefix ends in "…" (so even an old phone
 *  that ignores the count shows an ellipsis) and `omitted` is the real number of characters lost — the
 *  phone renders it as "N characters omitted" instead of silently amputating the plan.
 *
 *  Pure (unit-tested), never throws. Binary search over code points, so a multi-byte character is never
 *  split in half. Candidates are measured with the WORST-CASE `permissionDetailOmitted` value (the most
 *  digits it could take), so the frame actually emitted can only be smaller than the one measured. */
export function fitPermissionDetail(
  base: Record<string, unknown>,
  detail: string,
  maxChars: number = BLOB_FIT_CHARS,
  questions: PermissionQuestion[] = [],
  diffTail: Record<string, unknown> = {},
  fullQuestions?: PermissionQuestion[],
): { detail: string; omitted: number; questions?: PermissionQuestion[]; questionsTruncated?: true } {
  const all = Array.from(detail);                                  // code points, not UTF-16 units
  const hardLoss = Math.max(0, all.length - MAX_DETAIL_CHARS);
  const chars = hardLoss > 0 ? all.slice(0, MAX_DETAIL_CHARS) : all;
  const encoder = new TextEncoder();

  // NOM-239: a kept set that differs in ANY way from the uncut one (a cap, a shed rung, or the whole
  // picker dropped) carries `permissionQuestionsTruncated`, and every candidate is measured WITH the key
  // it would carry, so the emitted frame is exactly the measured one.
  const fullJson = fullQuestions && fullQuestions.length > 0 ? JSON.stringify(fullQuestions) : undefined;
  const cut = (qs: PermissionQuestion[]): boolean => fullJson !== undefined && JSON.stringify(qs) !== fullJson;
  const measure = (d: string, omitted: number, qs: PermissionQuestion[]): number =>
    sealedBlobChars(encoder.encode(JSON.stringify(permissionFrame(base, d, omitted, qs, diffTail, cut(qs)))).length);

  const worstCase = all.length; // most digits `permissionDetailOmitted` can ever take

  // The QUESTIONS are the actionable part of a question card (the detail is only context), so they get
  // first claim on the budget. Descriptions are useful but non-actionable and therefore shed FIRST —
  // GRADUALLY though, not all at once: try the full descriptions, then each rung of the cap ladder, then
  // the label-only picker, then omit the picker entirely. Only descriptions are ever shortened this way;
  // a partial question or option LIST would be a lie, and the phone degrades cleanly to the read-only
  // prompt when the field is absent. Candidates are measured WITH the worst-case
  // `permissionDetailOmitted`, so the chosen variant stays valid even on the drop-the-detail-entirely
  // branch below (where that key is present and the detail is not).
  // NOM-59: previews are the LEAST essential field, so every preview goes before any description is cut.
  const noPreviews = questions.map(({ p: _previews, ...question }) => question);
  const bareQuestions = noPreviews.map(({ d: _descriptions, ...question }) => question);
  const candidates = questions.length === 0 ? [] : [
    questions,
    noPreviews,
    ...QUESTION_DESCRIPTION_LADDER.map((max) => withDescriptionCap(noPreviews, max)),
    bareQuestions,
  ];
  const kept = candidates.find((candidate) => measure("", worstCase, candidate) <= maxChars) ?? [];
  const tail = {
    ...(kept.length > 0 ? { questions: kept } : {}),
    ...(cut(kept) ? { questionsTruncated: true as const } : {}),
  };

  const frameChars = (d: string, omitted: number): number => measure(d, omitted, kept);

  if (chars.length === 0) return { detail: "", omitted: 0, ...tail };
  if (hardLoss === 0 && frameChars(detail, 0) <= maxChars) return { detail, omitted: 0, ...tail };

  let lo = 0;
  let hi = chars.length - 1;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (frameChars(`${chars.slice(0, mid).join("")}…`, worstCase) <= maxChars) lo = mid;
    else hi = mid - 1;
  }
  const shortest = `${chars.slice(0, lo).join("")}…`;
  // FLOOR GUARD: the search cannot shrink past `lo === 0`, but the frame it would emit there is NOT
  // free — "…" still drags in the whole `permissionDetail` key plus `permissionDetailOmitted` (~76
  // base64 chars once sealed, MORE than BLOB_FIT_MARGIN). Without this the fit happily returned a frame
  // over the worker's hard MAX_BLOB_CHARS, which is 400'd — the hold then falls open and the phone never
  // sees the card at all. So shed, most-preferred first: the detail WHOLE (the omitted count still tells
  // the phone the truth about what was lost) and then, only if even that count doesn't fit, the count
  // too. After that the frame is exactly the caller's `base` + whatever questions were kept: there is
  // nothing left for the fit to give back, and an over-cap frame from there is the base's own fault.
  if (lo === 0 && frameChars(shortest, worstCase) > maxChars) {
    if (frameChars("", all.length) <= maxChars) return { detail: "", omitted: all.length, ...tail };
    return { detail: "", omitted: 0, ...tail };
  }
  return { detail: shortest, omitted: all.length - lo, ...tail };
}

/** The decisionPending blob's permission tail, in its FROZEN append-last order:
 *  … permissionToolName, permissionDetail (omitted when empty), permissionDetailOmitted (omitted when
 *  nothing was dropped), permissionQuestions (omitted when there are none / it didn't fit), then `tail`
 *  (NOM-166: diffSummary, diff — edit tools only, see fitPermissionDiff), then permissionGrant (2.5.0,
 *  appended after the 2.4.2 diff keys). Every
 *  optional key follows the same "absent, never empty/zero" discipline as the rest of the blob, so an
 *  older iOS decoder is byte-unaffected. Shared by the fit's size prediction and the real seal so the
 *  two can never drift. */
export function permissionFrame(
  base: Record<string, unknown>,
  detail: string,
  omitted: number,
  questions: PermissionQuestion[] = [],
  tail: Record<string, unknown> = {},
  questionsTruncated: boolean = false,
): Record<string, unknown> {
  // `permissionGrant` rides on the base but is always emitted LAST (after permissionQuestions and the
  // diff tail), so the
  // fit's size prediction and the real seal both carry it in its append-last position. Present only
  // when the hold computed one; "" is meaningful (the tap is a one-time allow), absent = unknown.
  // `cardTail` (2.5.3, PermissionHookDeps.cardExtra) is not a wire key: its entries are sealed after
  // permissionGrant, last of all, so an older iOS decoder that ignores them is byte-unaffected.
  const { permissionGrant, cardTail, ...rest } = base;
  return {
    ...rest,
    ...(detail.length > 0 ? { permissionDetail: detail } : {}),
    ...(omitted > 0 ? { permissionDetailOmitted: omitted } : {}),
    ...(questions.length > 0 ? { permissionQuestions: questions } : {}),
    ...tail,
    ...(typeof permissionGrant === "string" ? { permissionGrant } : {}),
    ...(typeof cardTail === "object" && cardTail !== null ? cardTail as Record<string, unknown> : {}),
    // NOM-239, sealed LAST of all: the questions were cut, pull `permission-questions` for the whole set.
    ...(questionsTruncated ? { permissionQuestionsTruncated: true } : {}),
  };
}

/** Apply the phone's decrypted answer for THIS request to stdout. The caller has already confirmed
 *  answer.requestId === requestId. Returns the DecisionOutcome (see the type): a verb we understand and
 *  can honor emits exactly one line ("emitted"); a verb we understand but CANNOT honor for this tool
 *  emits nothing and lets go of the hold ("released"); only a verb we do not recognize keeps the hold
 *  open ("keep-polling") — we must never guess a line, so we swallow it and wait for one we know.
 *
 *  THE RELEASE RULE. `AskUserQuestion` (like ExitPlanMode and the Cowork role picker) declares
 *  `requiresUserInteraction()`, and CC's decision path DROPS a bare {behavior:"allow"} for those tools:
 *  interactively it falls through to the terminal picker, but on the HEADLESS path that same bare allow
 *  converts to a hard DENY — the user taps Allow and the machine refuses. There is no safe line to emit,
 *  so we emit NOTHING and exit: with no hook output CC just runs its own flow and shows the picker,
 *  which is exactly the "answer at your Mac" outcome, and silence cannot be converted into a deny on
 *  ANY path. Keeping the hold open instead would be worse still — the phone's decision record is
 *  terminal, so the hook would re-read the same unusable answer forever while the phone says "answered". */
export function emitDecision(
  agent: AgentKind,
  answer: { decision?: unknown; message?: unknown; answers?: unknown; mode?: unknown; other?: unknown; notes?: unknown },
  toolName: string,
  toolInput: Record<string, unknown>,
  suggestions: unknown,
  emit: (line: string) => void,
  trace: (event: object) => void,
): DecisionOutcome {
  const isQuestion = isAnswerTool(toolName, agent);
  switch (answer.decision) {
    case "allow":
      if (isQuestion) { trace({ event: "release", reason: "bare-allow-on-question" }); return "released"; }
      emit(allowLine(agent, toolName, toolInput)); trace({ event: "emit", decision: "allow" }); return "emitted";
    case "allow_always":
      if (isQuestion) { trace({ event: "release", reason: "bare-allow-on-question" }); return "released"; }
      emit(allowAlwaysLine(agent, toolName, toolInput, suggestions));
      trace({ event: "emit", decision: agent === "codex" ? "allow_always_degraded_to_allow" : "allow_always" });
      return "emitted";
    case "allow_mode":
      // A mode we do not know is a verb we do not know: keep polling (bounded), never guess.
      if (typeof answer.mode !== "string" || !ALLOW_MODES.has(answer.mode)) { trace({ event: "answer-unknown-decision" }); return "keep-polling"; }
      if (isQuestion) { trace({ event: "release", reason: "bare-allow-on-question" }); return "released"; }
      emit(allowModeLine(agent, toolName, toolInput, answer.mode));
      trace({ event: "emit", decision: adapterFor(agent).allowMode ? "allow_mode" : "allow_mode_degraded_to_allow", mode: answer.mode });
      return "emitted";
    case "deny":
      emit(denyLine(agent, answer.message));
      trace({ event: "emit", decision: "deny", hasMessage: typeof answer.message === "string" && answer.message.trim().length > 0 });
      return "emitted";
    case "answer": {
      // The phone picked option(s) for an AskUserQuestion. An answer we cannot turn into a REAL answers
      // map — a non-question tool, a missing/!array/empty answers, or a piece that re-matches no option
      // label — emits NOTHING and releases the hold (see THE RELEASE RULE above).
      const line = answerLine(agent, toolName, toolInput, answer.answers, answer.other, answer.notes);
      if (line === undefined) { trace({ event: "release", reason: "answer-unmappable", tool_name: toolName }); return "released"; }
      emit(line); trace({ event: "emit", decision: "answer" }); return "emitted";
    }
    default:
      trace({ event: "answer-unknown-decision" }); return "keep-polling"; // future phone, old plugin
  }
}

// ---- LAN loopback answer poll (NOM-44 phase 2) ----------------------------------------------
//
// The watchdog's LAN listener can be handed the phone's answer DIRECTLY over the local network
// (op:"answer"), which is ~100 ms instead of the ~5-12 s a worker round trip costs. But this hook is a
// SEPARATE, short-lived process with no IPC to that daemon, so it reads the store the only way it can:
// a loopback HTTP poll of the listener's `answer-poll` op, every ~300 ms.
//
// THE NON-NEGOTIABLE: the 3 s worker poll is the Mac's LIVENESS PROOF (30 s of silence and the worker
// expires the hold), so it is not slowed, skipped, or reordered by any of this. The loopback poller runs
// as its OWN detached ticker and the hold loop merely RACES its unchanged `sleep(interval + jitter())`
// against "an answer arrived" — the sleep still resolves at exactly the same moment it always did.
// Everything else follows from "LAN is additive": a loopback failure is silent (one trace line per hold,
// never per attempt), never counts toward MAX_CONSECUTIVE_MISSES or DEFINITIVE_POLL_STATUSES or a gone
// strike (those are worker-authority signals), and with no lan.json there is no ticker at all.

/** Loopback poll cadence. ~10 ticks inside one worker poll interval. */
const LOOPBACK_POLL_INTERVAL_MS = 300;
/** Per-attempt ceiling. The peer is a socket on this same machine: anything slower than this is a dead
 *  or wedged listener, and waiting longer only delays the next tick. */
const LOOPBACK_FETCH_TIMEOUT_MS = 250;
/** Consecutive loopback failures before this hold stops trying. The watchdog can die mid-hold (that is
 *  the whole robustness case) and the worker poll is still running, so there is nothing to recover. */
const LOOPBACK_MAX_CONSECUTIVE_ERRORS = 5;

export interface LoopbackAnswerPollerDeps {
  fetchFn: typeof fetch;
  now: () => number;
  trace: (event: object) => void;
  /** lan.json (the listener's port). `undefined` disables the poller outright — zero timers, zero HTTP,
   *  byte-identical behavior to the pre-phase-2 hook. */
  statePath?: string;
  /** The ticker's OWN pacing clock — a real unref'd timer by default and deliberately NOT the hook's
   *  injected `sleep`: the hold tests inject an INSTANT sleep for the worker cadence, and sharing it here
   *  would turn this ticker into a hot loop. */
  sleep?: (ms: number) => Promise<void>;
  intervalMs?: number;
  /** How often the ABSENCE of lan.json is re-checked. Defaults to the worker poll interval, so a watchdog
   *  that comes up mid-hold is picked up within one worker cycle — and never re-stat'ed per 300 ms tick. */
  discoverIntervalMs?: number;
}

export interface LoopbackAnswerPoller {
  /** Race the caller's OWN, untouched poll sleep against a LAN-delivered answer. Resolves with the
   *  sealed answerBlob when one arrived first, or undefined when the sleep simply finished. */
  wait(sleeping: Promise<void>): Promise<string | undefined>;
  /** ONE last look at the local answer store before the hold fails open on a TERMINAL worker status.
   *  Resolves with a sealed answerBlob if the phone's answer is already here, else undefined. */
  settle(): Promise<string | undefined>;
  /** Stop the ticker (always call from a `finally` — a hold can return from a dozen places). */
  stop(): void;
}

/** The loopback poller for ONE hold. Derives K_lan itself (the hook has config.e2eKey + pairingId) and
 *  seals every request with a fresh nonce and the current ts, exactly like the phone does. */
export function createLoopbackAnswerPoller(
  config: Config,
  requestId: string,
  deps: LoopbackAnswerPollerDeps,
): LoopbackAnswerPoller {
  const interval = deps.intervalMs ?? LOOPBACK_POLL_INTERVAL_MS;
  const discoverInterval = deps.discoverIntervalMs ?? POLL_INTERVAL_MS;
  const tick = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => {
    const timer = setTimeout(resolve, ms);
    (timer as unknown as { unref?: () => void }).unref?.();
  }));

  let live = deps.statePath !== undefined;
  let started = false;
  let port: number | undefined;
  let lastDiscoverAt = 0;
  let errors = 0;
  let traced = false;
  let pending: string | undefined;
  /** The one-shot wake. It is never re-armed, because the ticker delivers at most ONE answer per hold
   *  (see the ticker): after that the poller is retired and only the worker poll remains. */
  let wakeResolve: () => void = () => { /* replaced immediately below */ };
  let wake: Promise<void> = new Promise<void>((resolve) => { wakeResolve = resolve; });
  let keyPromise: Promise<Bytes> | undefined;

  /** ONE trace line per hold, never per attempt — a dead listener must not spam permission-trace.log. */
  const note = (result: string): void => {
    if (traced) return;
    traced = true;
    try { deps.trace({ event: "lan-poll", result }); } catch { /* diagnostics only */ }
  };

  const key = (): Promise<Bytes> => (keyPromise ??= deriveLanKey(config.e2eKey, config.pairingId));

  const readPort = async (): Promise<number | undefined> => {
    if (deps.statePath === undefined) return undefined;
    try {
      return parseLanState(await readFile(deps.statePath, "utf8"))?.port;
    } catch {
      return undefined; // no watchdog / no listener → nothing to poll, silently
    }
  };

  /** ONE loopback poll. Never throws; every failure just increments the strike counter. */
  const attempt = async (): Promise<string | undefined> => {
    try {
      const k = await key();
      const nonce = b64url(crypto.getRandomValues(new Uint8Array(16)));
      const body = JSON.stringify({
        p: await encryptBlob(k, {
          v: LAN_ENVELOPE_VERSION, op: "answer-poll", ts: deps.now(), nonce, payload: { requestId },
        }),
      });
      const res = await deps.fetchFn(`http://127.0.0.1:${port}${LAN_PATH}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body,
        signal: AbortSignal.timeout(LOOPBACK_FETCH_TIMEOUT_MS),
      });
      if (!res.ok) { errors += 1; return undefined; }
      const outer = (await res.json()) as { p?: unknown };
      if (typeof outer?.p !== "string") { errors += 1; return undefined; }
      const opened = (await decryptBlob(k, outer.p)) as {
        reqNonce?: unknown; payload?: { status?: unknown; answerBlob?: unknown };
      };
      // The sealed response echoes OUR nonce; anything else is a replayed response and is not an answer.
      if (opened.reqNonce !== nonce) { errors += 1; return undefined; }
      errors = 0; // a well-formed sealed answer-poll reply, pending or not, is a healthy listener
      const payload = opened.payload;
      if (payload?.status === "answered" && typeof payload.answerBlob === "string" && payload.answerBlob.length > 0) {
        return payload.answerBlob;
      }
      return undefined;
    } catch {
      errors += 1;
      return undefined; // timeout, refused socket, undecryptable reply — all silent, all the same
    }
  };

  /** The detached ticker. It is the ONLY thing that touches the network here, and nothing in the hold
   *  loop ever awaits it — that is what keeps the worker cadence provably untouched. */
  const ticker = async (): Promise<void> => {
    while (live) {
      await tick(interval);
      if (!live) return;
      if (port === undefined) {
        const t = deps.now();
        if (lastDiscoverAt !== 0 && t - lastDiscoverAt < discoverInterval) continue;
        lastDiscoverAt = t;
        port = await readPort();
        if (port === undefined) continue; // no listener yet: no HTTP at all, re-check next worker cycle
      }
      const blob = await attempt();
      if (!live) return;
      if (blob !== undefined) {
        // ONE delivery per hold. The consumer either ends the hold with it or (an unrecognized verb) keeps
        // waiting on the WORKER — re-serving the same stored blob every 300 ms would spin the hold loop.
        pending = blob;
        wakeResolve();
        return;
      }
      if (errors >= LOOPBACK_MAX_CONSECUTIVE_ERRORS) {
        note("give-up"); // the worker poll is still running; this hold simply stops trying locally
        live = false;
        return;
      }
    }
  };

  return {
    async wait(sleeping: Promise<void>): Promise<string | undefined> {
      if (!live) { await sleeping; return undefined; }
      if (!started) {
        started = true;
        void ticker().catch(() => { live = false; note("error"); });
      }
      await Promise.race([sleeping, wake]);
      if (pending === undefined) return undefined; // the worker sleep finished first — cadence unchanged
      const blob = pending;
      pending = undefined;
      live = false;
      return blob;
    },
    async settle(): Promise<string | undefined> {
      // THE LAST WORD BEFORE A TERMINAL WORKER STATUS (NOM-47 / field report R3). A worker
      // `superseded` is not independent evidence that the user did not answer — it is the ROUTINE
      // consequence of them answering over LAN: the listener stores the blob synchronously and the
      // watchdog's answer sink then echoes /v1/cc/decision/resolve, which retires the worker's pending
      // record. So before the hold fails open on that status, ask the local store once more.
      //
      // Two cases, both covered: the ticker had ALREADY read the answer into `pending` (it is simply
      // handed over — the field case, where the tick beat the worker response by 260 ms), or the answer
      // landed after the last tick, which the single extra `attempt()` below picks up. Best-effort by
      // construction: no listener, no port, or a failed read all return undefined and the caller fails
      // open exactly as before. This runs at most ONCE per hold, off the poll cadence entirely.
      if (pending !== undefined) {
        const blob = pending;
        pending = undefined;
        live = false;
        return blob;
      }
      if (!live) return undefined;
      live = false; // one shot, whatever it returns — the hold is ending either way
      if (port === undefined) port = await readPort();
      if (port === undefined) return undefined;
      return await attempt();
    },
    stop(): void {
      live = false;
      wakeResolve();
    },
  };
}

/** lan.json in production; nothing under `bun test`, where the developer's REAL listener would otherwise
 *  be polled by unit tests (same guard, same reason, as lan-listener's traceLan). Tests that exercise the
 *  loopback path inject `lanStatePath` explicitly. */
function defaultLanStatePath(): string | undefined {
  return lanRunningUnderTest() ? undefined : LAN_STATE_PATH;
}

/** The session-record tee for the unabridged permission detail (NOM-44 phase 4). The real writer in
 *  production; a NO-OP under `bun test`, where a unit test sees the developer's REAL home directory and
 *  must never patch their live session records — the same guard, and the same reason, as
 *  defaultLanStatePath above. Tests that exercise the tee inject `stampDetailFullFn`. */
function defaultStampDetailFull(): (
  sessionId: string, detailFull: string | undefined, questionsFull?: string, requestId?: string,
) => Promise<void> {
  return lanRunningUnderTest() ? async () => { /* never touch real records from a test */ } : stampPermissionDetailFull;
}

/** The hold-marker writer/clearer, under the SAME test guard and for the same reason as
 *  defaultStampDetailFull: a unit test must never stamp (or, worse, clear) a marker in the developer's
 *  live session store. Tests that exercise the hold inject `writeHoldFn` / `clearHoldFn`. */
export function defaultWriteHold(): (sessionId: string, hold: DecisionHold) => Promise<void> {
  return lanRunningUnderTest() ? async () => { /* never touch real records from a test */ } : writeDecisionHold;
}

function defaultClearHold(): (
  sessionId: string, pid: number, beforeUnlink?: () => Promise<void>, holdId?: string,
) => Promise<boolean> {
  return lanRunningUnderTest()
    // The test stand-in still RUNS the settle callback (which is itself a no-op under `bun test`, see
    // defaultSettleHoldRecord) so the production ordering is exercised rather than silently skipped.
    ? async (_sessionId: string, _pid: number, beforeUnlink?: () => Promise<void>) => {
      await beforeUnlink?.();
      return true;
    }
    : clearDecisionHold;
}

/** The record settle this process owes the LAN feed on its way out of a hold (see
 *  settleDecisionHoldRecordAt). Same test guard, same reason, as defaultWriteHold above: a unit test sees
 *  the developer's REAL home directory and must never rewrite their live session records. Tests that
 *  exercise the settle inject `settleHoldRecordFn`. */
function defaultSettleHoldRecord(): (sessionId: string, patch: Partial<SessionRecord>, heldSince?: number) => Promise<void> {
  return lanRunningUnderTest() ? async () => { /* never touch real records from a test */ } : settleDecisionHoldRecord;
}

/** Injectable seams so permission.test.ts drives the state machine with a scripted fetch, an instant
 *  sleep, a deterministic requestId, and a temp flag path — no real stdin/network/timers. Production
 *  uses every default. */
export interface PermissionHookDeps {
  fetchFn?: typeof fetch;
  /** Reads the hook JSON from stdin. */
  readInput?: () => Promise<string>;
  loadConfigFn?: () => Promise<Config | null>;
  readRecordFn?: (sessionId: string) => Promise<SessionRecord | null>;
  /** Persists the UNABRIDGED permission detail on the session record for the LAN `read` op (NOM-44
   *  phase 4). Defaults to the real record patcher in production and to a NO-OP under `bun test` — see
   *  defaultStampDetailFull. Called at most once per prompt, and only when the value would change. */
  stampDetailFullFn?: (sessionId: string, detailFull: string | undefined, questionsFull?: string, requestId?: string) => Promise<void>;
  /** Stamps / retires the on-disk hold marker the LAN frames feed serves the Allow/Deny card from (see
   *  shared.ts's DecisionHold header). Defaults to the real writers in production and to NO-OPs under
   *  `bun test` — see defaultWriteHold. Called exactly once each per granted hold. */
  writeHoldFn?: (sessionId: string, hold: DecisionHold) => Promise<void>;
  /** Retires the marker, and answers whether this process actually OWNED it. `beforeUnlink` — the record
   *  settle below — runs only when it did, and always BEFORE the unlink (see clearDecisionHoldAt). */
  clearHoldFn?: (
    sessionId: string, pid: number, beforeUnlink?: () => Promise<void>, holdId?: string,
  ) => Promise<boolean>;
  /** Moves the SESSION RECORD out of the state the hold overlaid, on the way out (field reports R2/R3 —
   *  see settleDecisionHoldRecordAt). Defaults to the real record patcher in production and to a NO-OP
   *  under `bun test` — see defaultSettleHoldRecord. Called at most once per granted hold, and only when
   *  the compare-and-clear accepts. */
  settleHoldRecordFn?: (sessionId: string, patch: Partial<SessionRecord>, heldSince?: number) => Promise<void>;
  /** The pid stamped as the hold's OWNER (defaults to this process). Injected so a test can drive the
   *  compare-and-clear rule without spawning processes. */
  holdPid?: number;
  /** OPTIONAL per-hold discriminator stamped alongside `holdPid`, for a caller whose concurrent holds
   *  all run in ONE process (OpenCode's resident plugin passes its decision id here). Absent for the
   *  Claude/Codex hooks — one hold per short-lived process, so the pid IS the discriminator and their
   *  marker keeps its exact byte shape. See DecisionHold.holdId. */
  holdId?: string;
  /** OPTIONAL override for the card's `permissionDetail`, for a caller whose tool name the shared
   *  `buildPermissionDetail` switch cannot render. OpenCode's resident plugin passes the joined
   *  `patterns` of a permission it has no PERMISSION_TOOL entry for (`external_directory`, `grep`,
   *  `skill`, an MCP tool id) — otherwise those cards offer Allow with no target at all. Absent for the
   *  Claude/Codex hooks and for OpenCode's mapped permissions, which all keep the built detail
   *  byte-for-byte. Uncapped, exactly like the built one: `fitPermissionDetail` owns the ceiling. */
  detail?: string;
  /** OPTIONAL Always-allow grant for the card's `permissionGrant` (wire format: see grantEntry), for a
   *  caller whose grant is not Claude Code's suggestions: OpenCode (its `always` patterns) and Devin
   *  (Nomo's own session grant). "" = the tap would be a one-time allow. Absent → derived for Claude
   *  Code, omitted for every other agent. */
  grant?: string;
  /** OPTIONAL extra card keys, sealed LAST on the decisionPending card (after permissionGrant). OpenCode
   *  2.x passes `permissionProjectGrant` (its Always is saved per project, which an older app would
   *  mislabel, so `permissionGrant` stays "" there) and `controls`. Absent → byte-identical card. */
  cardExtra?: Record<string, unknown>;
  /** Resolve Codex's effective per-turn approval policy from its rollout. Tests inject this so no
   *  local Codex state is touched; Claude never calls it. */
  loadCodexTurnPolicyFn?: (
    transcriptPath: string, turnId: string, sessionId: string,
  ) => Promise<CodexTurnPolicy | null>;
  /** Codex's requirements.toml for the prompt-user gate (defaults to CODEX_REQUIREMENTS_PATH). */
  codexRequirementsPath?: string;
  sleep?: (ms: number) => Promise<void>;
  /** Writes the ONE decision line to stdout. Called only on a genuine phone answer. */
  emit?: (line: string) => void;
  now?: () => number;
  randomUUID?: () => string;
  /** Extra ms added to each poll interval so many concurrent holds don't poll in lockstep. */
  jitter?: () => number;
  noHoldPath?: string;
  /** The free-mode marker (defaults to FREE_MODE_PATH); a fresh one takes the no-hold exit. */
  freeModePath?: string;
  /** The no-hold fire-and-forget path (defaults to the normal attention event via runHook). */
  delegate?: () => Promise<void>;
  pollIntervalMs?: number;
  /** Operational trace sink (one JSON event per call). Defaults to the append-only file appender at
   *  TRACE_PATH plus the signal/exit capture handlers; tests pass a collector or a noop so they touch
   *  neither the real filesystem nor global process handlers. */
  trace?: (event: object) => void;
  /** lan.json for the LAN loopback answer poll (NOM-44 phase 2). Defaults to the real path in
   *  production and to NOTHING under `bun test` — see defaultLanStatePath. */
  lanStatePath?: string;
  /** Transport for the loopback poll only. Defaults to `fetchFn`, so a test that scripts the worker also
   *  sees the loopback attempts; a test driving a REAL listener passes the real fetch here. */
  lanFetchFn?: typeof fetch;
  /** The loopback ticker's own pacing clock + cadence (never the hook's `sleep` — see the poller). */
  lanSleep?: (ms: number) => Promise<void>;
  lanIntervalMs?: number;
  /** Reads the tail of the session transcript for the local-answer watch (see localAnswerProbe).
   *  Defaults to the real bounded suffix read; tests script it. */
  readTailFn?: (path: string, maxBytes: number) => Promise<string>;
  /** Epoch ms (on the `now` clock) past which a GRANTED hold stops polling and exits with no decision,
   *  like an expiry. Absent = unbounded (Claude/Codex/OpenCode). Antigravity sets it because its hook
   *  timeout BLOCKS the tool when exceeded — see core/antigravity-approval.ts. */
  deadlineAt?: number;
  /** Polled once per hold round (~3 s): true = the phone pressed Stop on this session. The hold then
   *  denies with `stopReason`, retires the worker's card, and exits. Absent = never (Antigravity only —
   *  the other agents stop their turn without touching a held card). */
  stopRequested?: () => Promise<boolean>;
  stopReason?: string;
  /** Polled once per hold round (~3 s): true = nobody is waiting for this decision any more (the agent
   *  killed the hook's wrapper — it interrupted the turn or exited). The hold then withdraws the worker's
   *  card and exits with NO decision line. Absent = never (the other agents' hooks die with their parent).
   *  A catchable signal takes the same exit for every agent, without this seam (see defaultTrace). */
  abandoned?: () => boolean;
  /** Has a catchable signal arrived (SIGTERM/SIGINT/SIGHUP)? Test seam only: production reads the flag
   *  defaultTrace's handler sets. */
  signalled?: () => boolean;
}

async function readStdin(): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of process.stdin) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks).toString("utf8");
}

/** The PermissionRequest hook body. See the module header for the (deliberately) unbounded-wait
 *  contract and the absolute fail-open posture. Never throws across its boundary.
 *
 *  `agent` (positional, defaulting to "claude" — the file's style, matching buildBlob/runHook) is the
 *  ENTIRE per-agent seam: it tags the blob (`agent:"codex"`), picks the no-hold delegate's target, and
 *  selects the decision-line envelope (Codex wraps in `continue:true`). Everything else — the POST/poll
 *  state machine, the gates, fail-open — is agent-agnostic. cc-permission calls it with the default;
 *  codex-permission calls it with "codex". */
export async function runPermissionHook(
  deps: PermissionHookDeps = {}, agent: AgentKind = "claude",
): Promise<void> {
  const noHoldPath = deps.noHoldPath ?? NO_HOLD_PATH;
  const trace = deps.trace ?? defaultTrace();
  /** THE INVARIANT (NOM-234/235): a signal never yields a decision. After one, no card is posted, no
   *  answer is applied, nothing reaches stdout; a card already up is withdrawn. */
  const signalledNow = deps.signalled ?? ((): boolean => signalled);
  /** The hold's LAN loopback poller, once a hold is granted. Function-scoped ONLY so the `finally` below
   *  can stop its detached ticker no matter which of the loop's many exits fired. */
  let loopback: LoopbackAnswerPoller | undefined;
  /** The session whose on-disk hold marker THIS process owns, once one is stamped — function-scoped for
   *  the same reason as `loopback`: the `finally` clears it from every exit of the poll loop. */
  let heldSessionId: string | undefined;
  /** Is the session actually working after the emitted decision? An ordinary emitted allow/deny is done;
   *  a `released` exit left the user waiting at the Mac and must remain needsAttention. Set in
   *  applyAnswerBlob, read by `settleHeldRecord` at exit time. */
  let settleAsWorking = false;
  /** The record settle this process owes the LAN feed, built the moment a hold is granted so it closes
   *  over the config/blobs the `try` scope owns. Read `settleAsWorking` at CALL time — it describes the
   *  exit that actually happened, not the one we expected when we built it. */
  let settleHeldRecord: (() => Promise<void>) | undefined;
  try {
    // Cursor import guard, ahead of everything: Cursor runs the Claude plugin's PermissionRequest hook
    // itself. Exit with NO decision line so Cursor falls back to its own prompt. See cursorHostInvocation;
    // the payload half of the predicate is checked once stdin is parsed, below.
    if (agent === "claude" && cursorHostInvocation(undefined)) return;

    // Escape hatch FIRST (a file stat — no stdin consumed yet): if the user paused remote approvals
    // locally, behave exactly as the old fire-and-forget attention event (instant terminal dialog).
    // Delegating to runHook reuses the entire needs-attention pipeline (POST, tracking, watchdog) and
    // returns silently with exit 0 — it also no-ops cleanly when unpaired, so zero network in that case.
    // A FREE pairing (2.5.0) takes the same exit: it never holds for the phone. The prompt falls
    // through to the agent's own dialog at once, and the delegate tracks it locally with no POST (runHook
    // and postOcEvent both skip the relay in free mode) — nothing that could drive the Dynamic Island.
    if (await flagExists(noHoldPath) || await isFreeMode(Date.now(), deps.freeModePath)) {
      await (deps.delegate ?? (() => runHook(agent)))();
      return;
    }

    const [config, raw] = await Promise.all([
      (deps.loadConfigFn ?? loadConfig)(),
      (deps.readInput ?? readStdin)(),
    ]);
    trace({ event: "stdin-read", bytes: raw.length });
    if (!config) { trace({ event: "exit", reason: "unpaired" }); return; } // unpaired → exit 0, zero output, zero network

    // Parsed HERE rather than in the outer catch so the failure can be traced WITHOUT its message: a
    // JSON.parse SyntaxError quotes the offending input, and the input here is the raw hook payload
    // (Bash commands, plans, paths — potentially secrets). Class + reported position only.
    let input: Record<string, unknown>;
    try {
      input = JSON.parse(raw) as Record<string, unknown>;
    } catch (e) {
      trace({ event: "exit", reason: "bad-stdin", ...errorTag(e), pos: parseErrorPosition(e) });
      return; // unreadable hook input → fail open, silent
    }
    if (agent === "claude" && cursorHostInvocation(input)) return; // Cursor payload → no decision, no network
    if (agent === "claude" && devinHostInvocation(input)) return; // Devin payload → Devin's own prompt
    const sessionId = typeof input.session_id === "string" ? input.session_id : "";
    if (sessionId.length === 0) { trace({ event: "exit", reason: "no-session-id" }); return; }

    const toolName = typeof input.tool_name === "string" ? input.tool_name : "";
    const agentId = typeof input.agent_id === "string" ? input.agent_id : "";
    // Read ONCE here: both the Codex reviewer gate and the local-answer watch below key off it.
    const transcriptPath = typeof input.transcript_path === "string" ? input.transcript_path : "";
    const permissionMode = typeof input.permission_mode === "string" ? input.permission_mode : undefined;
    trace({ event: "start", session_id: sessionId, tool_name: toolName, permission_mode: permissionMode, hasAgentId: agentId.length > 0 });

    // PASS-THROUGH GATES — the hold must never block a non-interactive/auto flow. Both exit 0 with zero
    // output and zero network, so the normal permission flow applies (auto-approval rules still fire; a
    // dialog shows only if it would have anyway).
    //
    // 1. Subagent gate: `agent_id` is present ONLY inside a Task-tool sidechain (the documented way to
    //    tell a subagent call from a main-thread one). Subagent asks are not human-facing here — never hold.
    if (agentId.length > 0) {
      const agentType = typeof input.agent_type === "string" ? input.agent_type : undefined;
      trace({ event: "exit", reason: "subagent", agent_type: agentType });
      return;
    }
    // 2. Mode gate: hold ONLY for the interactive dialog modes. Claude reports "default",
    //    "acceptEdits", or "plan"; Codex's producer reports only "default" or "bypassPermissions" because
    //    Codex Plan is a separate collaboration mode, NOT a permission_mode. An absent/non-string mode
    //    preserves older-CC behavior. In "auto" the
    //    PermissionRequest path runs even when NO dialog would show, so the hook can't tell "would
    //    auto-run" from "would prompt" — it must not hold. "dontAsk"/"bypassPermissions" never prompt.
    //    Any unrecognized future value falls open too (fail-open bias).
    const interactiveMode = permissionMode === undefined
      || permissionMode === "default"
      || (agent === "claude" && (permissionMode === "acceptEdits" || permissionMode === "plan"));
    // Signal-only (no behavior change): if a future Codex starts reporting claude-style dialog modes,
    // the `agent === "claude"` narrowing above would silently stop holding for them. Tag that exit so
    // the trace names the cause instead of reading like an ordinary non-interactive mode. It ALSO
    // suppresses the question exemption below — a mode this hook cannot reason about must keep skipping.
    const codexDialogMode = agent === "codex" && (permissionMode === "acceptEdits" || permissionMode === "plan");
    //    …EXCEPT FOR A GENUINE QUESTION (field bug, traced live 2026-08-04: an AskUserQuestion in "auto"
    //    exited here, so a real question degraded to a plain yellow needsAttention row nobody could
    //    answer). Everything the paragraph above says is about PERMISSION prompts, which these modes
    //    auto-approve. A question is the one thing they cannot auto-answer: CC's evaluator forces
    //    `behavior:"ask"` for a `requiresUserInteraction()` tool ahead of every mode short-circuit, so
    //    the TUI blocks on a human in auto/bypassPermissions/dontAsk exactly as it does in default —
    //    which makes a question exactly the case that SHOULD hold in every mode. See isQuestionTool.
    const questionExempt = !interactiveMode && !codexDialogMode && isQuestionTool(toolName);
    if (!interactiveMode && !questionExempt) {
      trace({ event: "exit", reason: "mode", mode: permissionMode, ...(codexDialogMode ? { codex_dialog_mode: true } : {}) });
      return;
    }
    // Its own event, never an "exit": one grep separates "skipped because of the mode" (exit/mode) from
    // "the mode gate was bypassed because this is a question" (mode-gate-bypass) in the next field trace.
    if (questionExempt) trace({ event: "mode-gate-bypass", reason: "question", mode: permissionMode, tool_name: toolName });
    // 3. Codex reviewer gate: `permission_mode:"default"` is lossy — it covers BOTH manual review and
    //    "Approve for me". The exact turn_context records the effective reviewer after task/profile/UI
    //    overrides. In auto-review, silently return control to Codex BEFORE any Nomo POST so Codex's
    //    built-in reviewer can decide. Full Access normally took the mode gate above, but the rollout
    //    checks make that promise resilient to a producer that reports `default` by mistake.
    if (agent === "codex" && !toolName.startsWith("mcp__")) {
      const turnId = typeof input.turn_id === "string" ? input.turn_id : "";
      const policy = await (deps.loadCodexTurnPolicyFn ?? loadCodexTurnPolicy)(transcriptPath, turnId, sessionId);
      const reason = codexPassThroughReason(policy);
      if (reason) {
        trace({ event: "exit", reason });
        return;
      }
      trace({ event: "codex-reviewer", disposition: "hold", reason: "manual" });
    } else if (agent === "codex") {
      // MCP apps may override the thread-global reviewer per connector. Codex does not expose that
      // effective reviewer to hooks yet, so the rollout is not authoritative for these tool names.
      trace({ event: "codex-reviewer", disposition: "hold", reason: "mcp-reviewer-unknown" });
    }
    // (There is no longer a question gate here: AskUserQuestion HOLDS like every other tool — its
    // options ride the blob in `permissionQuestions` and the phone's `answer` verb injects the
    // selection through `updatedInput`. CLAUDE-ONLY in practice: Codex has no AskUserQuestion tool.)
    const toolInput = typeof input.tool_input === "object" && input.tool_input !== null
      ? (input.tool_input as Record<string, unknown>)
      : {};
    // 4. Codex prompt-user gate (NOM-165): a managed rule makes Codex ignore our Allow and re-ask at the
    //    terminal anyway, so hand the prompt straight back instead of showing a phone Allow that does
    //    nothing. A Deny would still work, but a card that can only deny is not worth the round trip.
    if (agent === "codex" && typeof toolInput.command === "string"
      && await codexPromptUserRuleMatches(toolInput.command, deps.codexRequirementsPath)) {
      trace({ event: "exit", reason: "codex-prompt-user" });
      return;
    }
    // CC's own narrowly-scoped rule suggestions (present on the PermissionRequest when it has them);
    // narrowed + forced to destination:session by allowAlwaysLine on an always-allow answer. Absent → whole-tool rule.
    const suggestions = input.permission_suggestions;
    // The Always-allow grant text: the caller's (OpenCode's `always` patterns, Devin's Nomo-side grant)
    // or, for Claude Code, derived from the same suggestions allowAlwaysLine will use. Absent for every
    // agent with no Always allow (Codex degrades it to a plain allow) and for question tools.
    const grant = isAnswerTool(toolName, agent) ? undefined
      : deps.grant !== undefined ? deps.grant
      : agent === "claude" ? claudeGrantText(toolName, suggestions)
      : undefined;
    const requestId = (deps.randomUUID ?? (() => crypto.randomUUID()))();
    const summary = buildPermissionSummary(toolName, toolInput);
    const now = (deps.now ?? Date.now)();
    const fetchFn = deps.fetchFn ?? fetch;

    // Build the SAME session frame the normal hook would (reuse buildBlob + the record the working
    // hooks already wrote), then seal TWO variants: `blob` carries status "decisionPending" plus the
    // permission fields appended LAST (the iOS decoder's append-only discipline; spread-override keeps
    // `status` in its original key position), and `fallbackBlob` is the untouched plain needsAttention
    // frame the worker stores when it declines the hold — so clients that never opted in never see the
    // new status. The worker is blind and can read neither; it just picks one.
    //
    // Append order is FROZEN: permissionSummary, permissionRequestId, permissionToolName, then the
    // OPTIONAL permissionDetail (omitted when empty — never an empty string, matching every other
    // optional blob key), then the OPTIONAL permissionDetailOmitted (absent unless text was dropped),
    // and LAST the OPTIONAL permissionQuestions (AskUserQuestion only — absent for every other tool, and
    // absent for a question whose option list could not fit the frame). permissionToolName lets the
    // phone key card layout off the tool; permissionDetail is the fuller sub-line (and, for
    // ExitPlanMode, the whole plan).
    //
    // BLOB SIZE: the worker rejects a decision POST whose base64 `blob` exceeds MAX_BLOB_CHARS (3072) —
    // enforced server-side, NOT by encryptBlob (which never hard-fails on size). The detail used to carry
    // a flat 400-char cap for this, which silently amputated every plan-mode plan (NOM-38). It now rides
    // UNCAPPED through `fitPermissionDetail`, which sizes the exact frame we are about to seal and keeps
    // the longest prefix that still fits — ~1.7 KB of plan instead of 400 chars — reporting the dropped
    // character count in `permissionDetailOmitted` so the phone can say so out loud instead of cutting
    // silently. If the frame ever needs to shed more, permissionDetail is still the field to shed.
    const record = await (deps.readRecordFn ?? readRecord)(sessionId);
    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    const plan: OpPlan = { op: "update", prio: 1, status: "needsAttention" };
    // `at` — the REAL event time in epoch SECONDS, computed exactly as runHook/buildEnvelope do
    // (Math.floor(now / 1000), NOT the envelope's ms `ts`). Held frames were the ONLY frames shipping
    // without it since v1.1.6, so a decisionPending row could not be aged/sorted honestly by the phone
    // (and the plugin never emitted the frame the codex E2E vector describes). buildBlob appends it LAST,
    // before the permission tail, so the append-only wire discipline is unchanged.
    const at = Math.floor(now / 1000);
    // The WHOLE record is the pin, not just its label: buildBlob reuses both halves of the session's
    // folder identity from it, so a held frame lands on the same phone folder card as every other
    // frame this session sends (and a mid-session `cd` cannot move it).
    const base = buildBlob(input, machine, record?.title, plan, agent, record?.turnStartedAt, record, record?.model, at);
    const permissionBase = {
      ...base, status: "decisionPending", permissionSummary: summary, permissionRequestId: requestId,
      permissionToolName: toolName,
      // What Always allow really grants (see claudeGrantText) — moved to the tail by permissionFrame.
      ...(grant !== undefined ? { permissionGrant: grant } : {}),
      ...(deps.cardExtra && Object.keys(deps.cardExtra).length > 0 ? { cardTail: deps.cardExtra } : {}),
    };
    // Built once: a Write's diff reads the file it overwrites and runs the bounded line diff.
    const diffFiles = buildPermissionDiff(toolName, toolInput);
    const rawDetail = deps.detail ?? buildPermissionDetail(toolName, toolInput, diffFiles);
    // NOM-166: the diff preview is fitted FIRST against the base plus the worst-case omitted count (so
    // the full-text pointer always fits beside it), then the detail takes what is left. Base keys are
    // never shed for it; a non-edit tool gets an empty tail and a byte-identical frame.
    const diffTail = fitPermissionDiff(
      { ...permissionBase, permissionDetailOmitted: Array.from(rawDetail).length },
      diffFiles,
    );
    const questionsFull = buildPermissionQuestions(toolInput, false);
    let fitted = fitPermissionDetail(
      permissionBase, rawDetail, BLOB_FIT_CHARS, buildPermissionQuestions(toolInput), diffTail, questionsFull,
    );
    // Shell cards: the command outranks the model-written description. If the description crowded the
    // command out entirely (the floor guard dropped the detail), give the summary back to the bare tool
    // name, the same fallback a summary uses when it has nothing to say, and fit again.
    if (fitted.detail === "" && rawDetail !== "" && summary !== toolName
      && (toolName === "Bash" || toolName === "shell" || toolName === "local_shell")) {
      permissionBase.permissionSummary = toolName;
      fitted = fitPermissionDetail(permissionBase, rawDetail);
    }
    // NOM-44 phase 4: the fit above is the WORKER's ceiling and stays exactly as it is, but a phone on
    // this network can pull from the Mac directly, where there is none — so tee the UNABRIDGED detail
    // (the whole ExitPlanMode plan, the whole multi-line Bash command) onto the 0600 session record for
    // the LAN listener's `read` op. `fullTextForRecord` returns undefined when nothing was cut, and
    // writing undefined DROPS the key — which is how a prompt that rode whole clears the copy an earlier
    // prompt in this session left behind. Skipped entirely when the record already holds the right value
    // (the overwhelmingly common case: no truncation, no stale copy), so an ordinary prompt pays no IO.
    // Awaited, not fired-and-forgotten: it is one small local write, and the phone must never be able to
    // see the card (POSTed just below) before the content it may ask for is on disk.
    const detailFull = fullTextForRecord(rawDetail, fitted.detail);
    // NOM-239: the uncut question set, teed and uploaded exactly like the detail, bound to this hold.
    const questionsFullTextValue = questionsFullText(questionsFull, fitted.questionsTruncated);
    if (record && permissionFullChanged(record, permissionFullPatch(detailFull, questionsFullTextValue, requestId))) {
      await (deps.stampDetailFullFn ?? defaultStampDetailFull())(sessionId, detailFull, questionsFullTextValue, requestId);
    }
    // The SAME cut text, sealed and pushed to the blind worker so a phone that is NOT on this network can
    // pull it too (NOM-44 phase 5). The disk tee above keeps its await — it is a local write, so ordering
    // it before the card costs nothing. This one CANNOT have that: a 5 s upload awaited here would sit
    // directly in front of the decision POST, and the decision POST is the thing that puts an answerable
    // card on the user's phone. So it is STARTED here — strictly before the card goes out — and awaited
    // only after, which buys the full head start without spending a millisecond of the card's latency.
    // The residual window (card up, upload still in flight) is closed by the phone, which falls back to
    // the LAN read and then to the truncated preview already on the card; nothing here retries.
    //
    // `requestId` is sealed IN with the text, and it is what makes that residual window safe rather than
    // merely slow: the worker's slot is per (session, what) and lives a day, so during the window — and
    // after a 429 or a timeout — the phone's pull would otherwise be answered with the PREVIOUS hold's
    // parked detail, which agrees about session and `what` and disagrees about nothing the phone could
    // see. It rejects a detail sealed under a different hold outright (see postFullText).
    //
    // A question card's detail is always "" (buildPermissionDetail), so at most one of the two ever
    // uploads; each has its own worker slot and its own sealed `what`, so they could not collide anyway.
    const fullUpload = Promise.all([
      postFullText(config, sessionId, "permission-detail", detailFull, fetchFn, trace, requestId),
      postFullText(config, sessionId, "permission-questions", questionsFullTextValue, fetchFn, trace, requestId),
    ]);
    // ONE card frame, built once: the worker's copy and the `.hold` marker's re-seal below are the SAME
    // object (the marker only adds a `dbg` tail), so the two channels can never drift apart (NOM-239).
    const cardFrame = permissionFrame(
      permissionBase, fitted.detail, fitted.omitted, fitted.questions, diffTail, fitted.questionsTruncated === true,
    );
    const blob = await encryptBlob(config.e2eKey, cardFrame);
    // OpenCode 2.x's session-level `controls` rides the plain frames too (the fallback and its stalled
    // twin), so no frame source of the row drops it (docs/opencode-2x-remote-contract.md).
    const plainBase: Record<string, unknown> = Array.isArray(deps.cardExtra?.controls)
      ? { ...base, controls: deps.cardExtra!.controls } : base;
    const fallbackBlob = await encryptBlob(config.e2eKey, plainBase);

    const pcHeaders = { "x-cc-pairing": config.pairingId, "x-cc-auth": config.pcSecret, "x-cc-version": PLUGIN_VERSION };
    const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((r) => setTimeout(r, ms)));

    // The initial POST is the one place this hook is ALLOWED to block, and it is bounded tightly (see
    // POST_FIRST_CONTACT_TIMEOUT_MS for the worst-case pre-dialog arithmetic). One retry after a FAST
    // transport failure; a non-ok HTTP status is a real answer and is never retried. `round` (1 =
    // initial, 2 = post-race re-ask) is threaded through the trace alongside `attempt` (the per-round
    // transport retry) so both rounds are legible in the log.
    //
    // A TIMEOUT is the one case that depends on WHAT THIS HOLD BLOCKS (HOLD_BLOCKS_DIALOG):
    //
    //   BLOCKING (claude, codex) — the terminal dialog is frozen behind us, so a second stall buys no
    //   new information and doubles the freeze for the same answer. The round ends at once.
    //     worst case: POST 6s + probe 4s = 10s to the dialog.
    //
    //   NON-BLOCKING (opencode) — OpenCode's own prompt is already up and nothing waits on us, so a
    //   timeout costs the user NOTHING while giving up costs them the whole remote path. Field trace
    //   2026-08-19, ses_fe0d…: one `TimeoutError` on round 1 attempt 1 (4 in that log's entire history —
    //   a blip, not a break) and the session's remote answer path was gone; the user tapped Allow into a
    //   void. So retry, on the SAME POST_MAX_ATTEMPTS ceiling every other failure mode uses.
    //     worst case: POST 6s + pause 1s + POST 6s + probe 4s = 17s before the hold either exists or is
    //     abandoned — all of it off the user's clock, and still bounded by POST_MAX_ATTEMPTS (2).
    //   The round-2 re-ask is called with maxAttempts 1, so this can never compound across rounds.
    //
    // FRESH `ts` PER ATTEMPT. Every POST must carry a STRICTLY NEWER timestamp than the last one this hook
    // sent. The hold:false path is not a no-op server-side: the worker stores/pushes the fallback frame,
    // which stamps the session row's `lastTs` with the ts we just sent. Re-POSTing the SAME ts then trips
    // the worker's ordering guard (`env.ts <= existing.lastTs` → drop "stale" → hold:false
    // "stale-session"), so the HOLD_RETRY_DELAY_MS re-ask — the ONE mechanism that recovers a fresh
    // session's first prompt from the island auto-add race — could never succeed. `lastPostTs + 1` also
    // covers a coarse/frozen clock, where two reads inside the retry window can return the same ms.
    let lastPostTs = 0;
    // Retire THIS hold's worker record (never "the session's active one" — a newer hold has its own
    // requestId). Best-effort: 3 s cap, errors swallowed, so no exit can hang or throw on it.
    // HOLD EXIT TRACE: the caller writes its `exit` line FIRST (so a SIGKILL inside the 3 s window still
    // leaves it), then this writes a SEPARATE `withdraw` line with the OUTCOME, tagged with the same
    // reason/seq/src: resolveSent = the relay answered 2xx; `status` = its HTTP code; `error` = no
    // response at all. No `withdraw` line after an exit = the process died during the attempt.
    const withdrawCard = async (tag: Record<string, unknown>): Promise<void> => {
      const outcome = await fetchFn(`${config.url}/v1/cc/decision/resolve`, {
        method: "POST", headers: { ...pcHeaders, "content-type": "application/json" },
        body: JSON.stringify({ requestId }), signal: AbortSignal.timeout(3_000),
      }).then(
        (res) => ({ resolveSent: res?.ok === true, status: res?.status }), // `?.`: a malformed reply must not throw out of an exit
        (e) => ({ resolveSent: false, error: (e as { name?: string })?.name === "TimeoutError" ? "timeout" : "network" }),
      );
      trace({ event: "withdraw", ...tag, ...outcome });
    };
    /** `signalled`: a signal arrived before this attempt, so no card was POSTed by it (see signalledNow). */
    const postDecision = async (
      round: number, maxAttempts: number,
    ): Promise<{ posted: boolean; hold: boolean; reason?: string; signalled?: true }> => {
      let hold = false;
      let posted = false;
      let reason: string | undefined;
      for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
        if (signalledNow()) return { posted, hold, reason, signalled: true };
        const ts = Math.max((deps.now ?? Date.now)(), lastPostTs + 1);
        lastPostTs = ts;
        try {
          const res = await fetchFn(`${config.url}/v1/cc/decision`, {
            method: "POST",
            headers: { "content-type": "application/json", ...pcHeaders },
            body: JSON.stringify({
              v: 2, sessionId, requestId, op: "update", prio: 1, ts, blob, fallbackBlob,
            }),
            signal: AbortSignal.timeout(POST_FIRST_CONTACT_TIMEOUT_MS),
          });
          if (res.ok) {
            // A 200 whose body we cannot read (captive portal, edge interposition) is NOT a transport
            // failure to retry behind another ceiling — it just isn't a hold.
            const body = (await res.json().catch(() => ({}))) as { hold?: unknown; reason?: unknown };
            hold = body.hold === true;
            if (typeof body.reason === "string") reason = body.reason;
          }
          // Not Pro → the next prompt skips the hold entirely; a 2xx clears free mode.
          await applyTierFromResponse(res);
          // The worker names the FIRST failing gate in `reason` (stale-session / toggle-off /
          // no-activity). Without it a field trace of a prompt that fell open is unfalsifiable — a
          // re-ask killed by the staleness guard looks exactly like the user having approvals off.
          trace({
            event: "posted", requestId, round, attempt, status: res.status, ts,
            ...(res.ok ? { hold } : {}), ...(reason !== undefined ? { reason } : {}),
          });
          posted = true;
          break; // any HTTP response (ok or not) is a real answer — do not retry
        } catch (e) {
          const name = (e as { name?: string })?.name ?? "Error";
          trace({ event: "posted", requestId, round, attempt, status: 0, ts, error: name });
          // A TIMEOUT means the network is stalled. Where a dialog is frozen behind us, retrying only
          // doubles that freeze for the same answer; where nothing is, the retry is free and the hold
          // is what is at stake. Anything else failed FAST, so one cheap retry is always worth it.
          if (name === "TimeoutError" && HOLD_BLOCKS_DIALOG[agent]) break;
          if (attempt < maxAttempts) { await sleep(POST_RETRY_PAUSE_MS); continue; }
        }
      }
      return { posted, hold, reason };
    };
    /** A signal stopped this hook before its hold began: nothing is printed, and a card one of our POSTs
     *  may have put up (any attempt so far — a timed-out POST can still have landed) is withdrawn. */
    const exitOnSignal = async (): Promise<void> => {
      trace({ event: "exit", reason: "abandoned", seq: 0 });
      // No POST went out → no card exists, so nothing is withdrawn (and the withdraw line says so).
      if (lastPostTs > 0) await withdrawCard({ reason: "abandoned", seq: 0 });
      else trace({ event: "withdraw", reason: "abandoned", seq: 0, resolveSent: false, skipped: "no-card" });
    };

    // The wall clock this hold measures its own round trips with. Wall, not monotonic, because `deps.now`
    // is the ONE clock seam this hook has and tests drive it; a backwards NTP step is discarded by
    // PollBudget.observe and a forward one is a single outlier its median window shrugs off.
    const clock = deps.now ?? Date.now;
    /** This process's own latency estimate for /v1/cc/decision — ONE per hold, shared by the did-it-land
     *  probe and every poll of the hold loop, because they are the same route over the same connection. */
    const pollBudget = createPollBudget();

    // ONE poll GET of this request's decision record. Shared by the post-timeout probe below and the hold
    // loop so both read the record exactly the same way. Returns the parsed body (only on a 2xx) plus the
    // HTTP status (0 = the fetch threw/timed out) — never throws.
    const pollDecision = async (seq: number): Promise<{ data?: { status?: string; answerBlob?: string }; status: number }> => {
      // THE BUDGET IS MEASURED, NOT ASSUMED. seq 0/1 are the FIRST fetch this short-lived process makes
      // on this route (the did-it-land probe after a stalled POST, and a freshly granted hold's first
      // GET), so they pay the proxy/tunnel handshake on the v1.6.6 first-contact floor with nothing yet
      // measured. From seq 2 on the ceiling is sized from what THIS process's own completed round trips
      // cost — a healthy Mac stays at the tight 2 s, a tunnel that answers in 3 s gets a budget it can
      // actually meet. See createPollBudget.
      const budgetMs = pollBudget.next(seq);
      // poll-begin/poll-end straddle the fetch so an abort or kill MID-FETCH is visible: a begin with
      // no matching end means the process died inside the GET (the prime suspect for a hold that
      // never completes its first poll). `budgetMs` rides along so a trace of consecutive TimeoutErrors
      // says which ceiling each one hit — and now also which ceiling the measurements bought.
      trace({ event: "poll-begin", seq, budgetMs });
      const startedAt = clock();
      // ONE completed round trip = one measurement, ok or not: a 429 or a 5xx still paid the whole
      // transport cost. A THROW measures nothing (see PollBudget.observe) and is deliberately not fed.
      const measure = (): number => {
        const ms = clock() - startedAt;
        pollBudget.observe(ms);
        return ms;
      };
      try {
        const res = await fetchFn(`${config.url}/v1/cc/decision/${requestId}`, {
          headers: pcHeaders,
          signal: AbortSignal.timeout(budgetMs),
        });
        if (!res.ok) {
          trace({ event: "poll-end", seq, outcome: "status", status: res.status, ms: measure() });
          return { status: res.status };
        }
        const data = (await res.json()) as { status?: string; answerBlob?: string };
        trace({ event: "poll-end", seq, outcome: "ok", ms: measure() });
        return { data, status: res.status };
      } catch (e) { // transient — counted by the caller, kept polling until the cap
        trace({ event: "poll-end", seq, outcome: "error", ...errorTag(e) });
        return { status: 0 };
      }
    };

    // ---- THE HONEST TRANSIENT STATE (NOM-45) ------------------------------------------------------
    // When this hook stops because THE WORKER WAS UNREACHABLE, the user is fine — fail-open hands them
    // the terminal dialog — but the PHONE is not: it keeps whatever attention row the last successful
    // POST painted, a yellow hand for a hold that no longer exists and that no tap can resolve. Field
    // report 2026-08-03 (pids 49753/49836): a Codex TUI question held fine, six consecutive polls timed
    // out through a stalled proxy, the retry hook's POST timed out too, and the phone was left on an
    // unanswerable `att/ans` row indistinguishable from a genuine dead end.
    //
    // So say so, on the record, where BOTH channels read it: `attentionStalledAt` gives
    // computeSessionState its `attn/net` code, and the blob is re-sealed from the SAME plain attention
    // frame plus a `reconnecting` key so the phone's row (worker envelope or LAN snapshot — one blob,
    // both legs) renders the auto-retrying treatment instead. The write goes through
    // settleDecisionHoldRecord, so it is a no-op unless the record is still the plain update/prio:1 row
    // this episode owned — a later hook that already moved the session on is never walked back.
    //
    // Set ONLY on the transport-failure exits. A definitive 401/403/404/410, a genuine answer, an
    // expiry/supersede and a thrown exception all leave the row telling the truth already.
    let attentionStalled = false;
    /** The stall patch: the plain attention frame the phone already has, plus the one key that turns a
     *  dead hand into "Reconnecting…". Best-effort seal — a frame that will not encrypt still settles
     *  with the plain fallback, because a missing breadcrumb is better than a frozen `ts`. */
    const stalledPatch = async (at: number): Promise<Partial<SessionRecord>> => {
      let stalledBlob = fallbackBlob;
      try {
        stalledBlob = await encryptBlob(config.e2eKey, { ...plainBase, reconnecting: Math.floor(at / 1000) });
      } catch { /* the plain attention frame is still honest, just less specific */ }
      return { ts: at, blob: stalledBlob, attentionStalledAt: at };
    };
    /** Stamp the stall on a session this hook never got to hold (the POST itself never landed). The
     *  holds' own exits ride settleHeldRecord below instead, so the marker is written exactly once. */
    const markAttentionStalled = async (): Promise<void> => {
      const at = (deps.now ?? Date.now)();
      try {
        await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord())(sessionId, await stalledPatch(at));
      } catch { /* best-effort, exactly like every other settle */ }
    };

    await writeGate(HOLD_GATE); // NOMO_TEST_HOLD_GATE (test seam): unset, no pause
    const first = await postDecision(1, POST_MAX_ATTEMPTS);
    let { posted, hold } = first;
    let holdReason = first.reason;
    // Settle the full-text upload started above. It has been in flight for the whole POST, so this is
    // almost always already resolved; it exists so a hook that exits immediately (hold:false) cannot kill
    // the request mid-upload. postFullText never rejects, so there is nothing to catch.
    await fullUpload;
    if (first.signalled) { await exitOnSignal(); return; }
    if (!posted) {
      // Both POSTs failed at the TRANSPORT layer — but a client-side timeout says nothing about whether
      // the request LANDED. If the first one did, the worker is holding a real record and the phone is
      // already showing the card: exiting here would fail open on the Mac while the phone still claims it
      // can decide, and a tap would be applied to nothing. So spend ONE cheap GET (seq 0, first-contact
      // ceiling) asking whether the record exists. A live record ⇒ honor the hold and fall into the normal
      // poll loop; anything else — no record, an error, a terminal status — ⇒ fail open exactly as before.
      const probe = await pollDecision(0);
      const live = probe.data?.status === "pending" || probe.data?.status === "answered";
      if (!live) {
        // TRANSPORT vs ANSWER. `status: 0` means the probe itself never reached the worker, so we do not
        // know what the phone is showing and must assume the worst (the field case). A real HTTP status
        // — 404 "no such record", 200 {expired} — is the worker SPEAKING: nothing was ever held, or it is
        // already retired, and the row is not lying. Only the first case is a stall.
        if (probe.status === 0) await markAttentionStalled();
        trace({ event: "exit", reason: "post-error", ...(probe.status === 0 ? { stalled: true } : {}) });
        return;
      }
      trace({ event: "post-timeout-landed", status: probe.data?.status });
      hold = true;
      holdReason = undefined;
    }
    trace({ event: "hold", hold, ...(holdReason !== undefined ? { reason: holdReason } : {}) });
    if (!hold) {
      // hold:false on the FIRST ask is usually genuine (session not on the phone), but a brand-new
      // session's first prompt can lose a race with the app's island auto-add. Re-ask ONLY when that
      // race is still possible — no local record yet, or the record is younger than FRESH_SESSION_MS;
      // an established session that says hold:false is genuinely off the phone and exits AT ONCE (no 4s
      // tax on every prompt).
      const fresh = !record || (now - record.ts) < FRESH_SESSION_MS;
      if (!fresh) { trace({ event: "exit", reason: "hold-false" }); return; } // established session → instant terminal dialog
      // Wait once, then re-POST the SAME requestId/blobs with a FRESH, strictly-newer `ts` (single
      // attempt, no transport retry): the first POST created no DECISION record, so this is a clean fresh
      // gate evaluation — but it DID stamp the session row, which is exactly why the new ts is load-bearing
      // (see postDecision). hold:true now → the session showed up, fall through to the poll loop; still
      // hold:false (or a transport error) → the genuine fall-open.
      trace({ event: "hold-retry-wait", delayMs: HOLD_RETRY_DELAY_MS });
      await sleep(HOLD_RETRY_DELAY_MS);
      const retry = await postDecision(2, 1);
      if (retry.signalled) { await exitOnSignal(); return; } // signalled during the wait: no second card
      if (!retry.posted) {
        // The re-ask failed at TRANSPORT → fall open. Round 1 already succeeded, which means the worker
        // stored and pushed the fallback attention frame — the phone IS showing a yellow row — and the
        // network then died under us. Same honest transient state as every other unreachable exit.
        await markAttentionStalled();
        trace({ event: "exit", reason: "hold-false", stalled: true });
        return;
      }
      hold = retry.hold;
      holdReason = retry.reason;
      trace({ event: "hold", hold, ...(holdReason !== undefined ? { reason: holdReason } : {}) });
      if (!hold) { trace({ event: "exit", reason: "hold-false" }); return; } // still not shown → worker applied the attention update → terminal dialog
    }

    // THE HOLD IS REAL — tell the LAN channel. The worker now stores the decisionPending frame and
    // defends it (it drops the plain prio:1 needsAttention CC's `Notification` hook fires seconds from
    // now); the LAN frames feed rebuilds its frames from the SESSION RECORD, which has never carried
    // either half. So stamp the same sealed frame beside the record, where the feed can find it, and
    // let its guards decide when it stops being the truth (see shared.ts's DecisionHold header and
    // lanHoldLive). Without this the phone's LAN row settles on a yellow "needs help" with no
    // Allow/Deny — field report, session bed2e681, 2026-08-02.
    //
    // AWAITED, and BEFORE the poll loop, for the same reason the detail tee is: the phone must never be
    // able to see the card before the local state that describes it is on disk. Best-effort inside.
    //
    // The MARKER's card is re-sealed with a `dbg` tail (see formatDecisionHoldDebug) — the SAME card,
    // plus the one line that tells a diagnosing user which channel painted the row on their phone. The
    // WORKER's copy (`blob`, already POSTed above) is deliberately left untouched: the two blobs differ
    // in exactly that line, which is what makes the difference legible. Best-effort by construction — a
    // seal that throws must not cost the user their approval, so the plain card is the fallback.
    const holdAt = (deps.now ?? Date.now)();
    const holdPid = deps.holdPid ?? process.pid;
    let holdBlob = blob;
    try {
      holdBlob = await encryptBlob(config.e2eKey, appendFittedPlanAndDebug(
        cardFrame, undefined, formatDecisionHoldDebug({ requestId, pid: holdPid }),
      ));
    } catch { /* the card without its breadcrumb is still the card */ }
    await (deps.writeHoldFn ?? defaultWriteHold())(
      // `holdId` is APPEND-LAST and omitted unless the caller supplied one, so the hook agents' marker
      // stays byte-for-byte what it was; see DecisionHold.holdId for who needs it and why.
      // `requestId` (NOM-165) lets the watchdog retire the worker's card if this process is SIGKILLed.
      sessionId, { blob: holdBlob, at: holdAt, pid: holdPid, ...(deps.holdId ? { holdId: deps.holdId } : {}), requestId },
    );
    heldSessionId = sessionId;

    // …AND THE PROCESS THAT OWNS THE HOLD OWNS THE RECORD'S EXIT FROM IT (field reports R2/R3, session
    // a51208e8). Retiring the marker alone hands the row back to the state CC's `Notification` hook left
    // there — op:update / prio:1 / needsAttention at a FROZEN ts — which the feed's monotonic `stamp`
    // ships at prevTs+1, where the phone ACCEPTS it. Answered, the next real hook advances the record a
    // second later (a yellow FLASH); superseded/expired/gave-up/threw, nothing EVER follows and the row
    // wedges yellow for good (it also pins the worker's `decact` overlay, which only clears on a
    // prio:0/done/end frame). So this hook writes the record itself, on its way out.
    //
    // TWO honest settles, and only two. A terminal approval/deny made the session active again →
    // prio:0/working with a freshly sealed `working` frame (also releases the worker's overlay).
    // Anything else — including a PreToolUse allow whose only job was to open Codex's native picker —
    // leaves the user blocked at the Mac: the SAME yellow, re-sealed from the plain attention frame and
    // freshly stamped. Claiming progress there would be a lie the phone renders as green.
    settleHeldRecord = async (): Promise<void> => {
      const settledAt = (deps.now ?? Date.now)();
      const patch: Partial<SessionRecord> = settleAsWorking
        ? {
          ts: settledAt, lastEvent: "working", op: "update", prio: 0, sentDone: false,
          // The approval episode is over; a stale marker would otherwise ride forward on every
          // record the watchdog rebuilds by spreading `...record`.
          attentionKind: undefined,
          // …and neither may a stall marker: the phone answered, so contact plainly exists.
          attentionStalledAt: undefined,
          blob: await encryptBlob(config.e2eKey, { ...base, status: "working", at: Math.floor(settledAt / 1000) }),
          // …and the relay is OWED this row (NOM-246 H8): the card left the phone on needsAttention, and an
          // exit no hook follows (a signal, a Mac answer) sends nothing else, so the helper's update-debt
          // net re-sends it. A hook that moves the session on first rewrites the record and drops the debt.
          updatePending: true,
        }
        // THREE honest settles now. `attentionStalled` is the third: the hold ended because the worker
        // went unreachable, so the same yellow gets the `reconnecting` breadcrumb and the phone reads it
        // as auto-retrying. Every other release re-stamps the plain attention frame and CLEARS any
        // marker a previous stalled episode left, so a row that has recovered cannot keep claiming it.
        : attentionStalled
          ? await stalledPatch(settledAt)
          : { ts: settledAt, blob: fallbackBlob, attentionStalledAt: undefined };
      // A WORKING settle also claims a prio:0 (or start-only) record no hook has written since the hold
      // began: a hold never flips the record itself, so for an agent with no hook that does, it otherwise
      // keeps a pre-hold stamp the phone's held card outranks — the purple hand outlived an app Stop
      // (NOM-96), a SIGTERMed Devin hold on a start-only row stayed yellow (NOM-246 H8). Antigravity,
      // Devin and Codex hooks have no such flip; Claude's `Notification` hook flips the row, and OpenCode
      // repaints its own, so their settle stays exactly as it was.
      const claims = agent === "antigravity" || agent === "devin" || agent === "codex";
      await (deps.settleHoldRecordFn ?? defaultSettleHoldRecord())(
        sessionId, patch, settleAsWorking && claims ? holdAt : undefined);
    };

    // HOLD: poll until the phone answers, the request leaves "pending", sustained failure trips the
    // give-up cap, or we're killed. Each fetch keeps its own measured ceiling; transient failures are
    // tolerated (keep polling). A decrypt failure or requestId mismatch exits silently (fail open).
    const jitter = deps.jitter ?? (() => Math.floor(Math.random() * POLL_JITTER_MAX_MS));
    const interval = deps.pollIntervalMs ?? POLL_INTERVAL_MS;
    const writeLine = deps.emit ?? ((line: string) => process.stdout.write(`${line}\n`));
    // The one way a decision reaches stdout, so the invariant holds on every path that prints one.
    const emit = (line: string): void => { if (!signalledNow()) writeLine(line); };
    // …and the FOURTH way a hold ends: the user answered it at the Mac. See localAnswerProbe.
    const answeredAtTheMac = localAnswerProbe(agent, toolName, transcriptPath, deps.readTailFn ?? readSuffix);

    /** Apply ONE sealed answer blob to this hold, from EITHER delivery channel — the 3 s worker poll or
     *  the ~300 ms LAN loopback poll. THE single answered-branch body, so the two sources cannot drift:
     *  decrypt → requestId match → emitDecision → THE RELEASE RULE (see emitDecision). "done" means the
     *  hold is over (exactly one line emitted, or deliberately zero); "keep-polling" is only ever an
     *  UNRECOGNIZED decision verb. A decrypt failure throws to the outer catch → silent exit 0 (fail
     *  open), unchanged and identical on both channels. */
    const applyAnswerBlob = async (answerBlob: string, src: "worker" | "lan"): Promise<"done" | "keep-polling"> => {
      const answer = (await decryptBlob(config.e2eKey, answerBlob)) as
        { requestId?: unknown; decision?: unknown; message?: unknown; answers?: unknown; mode?: unknown; other?: unknown; notes?: unknown };
      // A signal that arrived while this answer was on its way (a poll in flight, the LAN loopback, the
      // decrypt above) wins: it is the abandoned exit, not a decision. Checked after the last await, so
      // nothing can slip in between this and the emit.
      if (signalledNow()) {
        settleAsWorking = true;
        trace({ event: "exit", reason: "abandoned", src });
        await withdrawCard({ reason: "abandoned", src });
        return "done";
      }
      const match = answer.requestId === requestId;
      // A matched, KNOWN decision either emits one line ("emitted") or deliberately emits nothing and
      // lets the hold go ("released" — THE RELEASE RULE); both are DONE. A requestId MISMATCH is a
      // replay/stale answer (silent, done). The ONE keep-polling case is a matched but UNRECOGNIZED
      // decision verb (newer phone, older plugin): a decision we DO understand can still land.
      const outcome: DecisionOutcome = match
        ? emitDecision(agent, answer, toolName, toolInput, suggestions, emit, trace)
        : "released";
      // Only an emitted decision means WORKING. A `released` exit emitted nothing and left the user at
      // the Mac, so that row stays honestly attentive.
      if (outcome === "emitted") settleAsWorking = true;
      if (outcome !== "keep-polling") {
        trace({ event: "answered", match, outcome, src });
        trace({ event: "exit", reason: "answered" });
        return "done";
      }
      return "keep-polling";
    };

    // The LAN fast path, alongside (never instead of) the worker poll below. Inert when there is no
    // lan.json — i.e. no watchdog listener — which is byte-for-byte the pre-phase-2 hook. Held in the
    // function-scope handle so the outer `finally` can stop the ticker from EVERY exit of this loop.
    loopback = createLoopbackAnswerPoller(config, requestId, {
      fetchFn: deps.lanFetchFn ?? fetchFn,
      now: deps.now ?? Date.now,
      trace,
      statePath: deps.lanStatePath ?? defaultLanStatePath(),
      sleep: deps.lanSleep,
      intervalMs: deps.lanIntervalMs,
      discoverIntervalMs: interval,
    });
    let misses = 0;
    let definitiveFailures = 0;
    /** The answerBlob of the last UNRECOGNIZED decision, and how many times in a row it has been read —
     *  the bound that stops a terminal record we cannot understand from freezing the hold forever. */
    let unknownBlob: string | undefined;
    let unknownReads = 0;
    let seq = 0;
    for (;;) {
      seq += 1;
      if (deps.deadlineAt !== undefined && clock() >= deps.deadlineAt) {
        trace({ event: "exit", reason: "deadline" });
        return; // the caller's own fallback (Antigravity: defer to its local prompt) takes over
      }
      // ANSWERED AT THE MAC. Checked BEFORE the poll so the latch primes on round 1, and before the
      // network so a worker outage can never keep a settled card on the phone. Nothing goes to stdout —
      // CC already took the local answer and moved the turn on — but the record settles as WORKING,
      // which is what clears the worker's decision overlay and retires the phone's Allow/Deny card.
      // The clean exit leaves no dead-pid marker for the watchdog's prune, so tell the worker here —
      // otherwise the record stays `pending` until the silence sweep (30-90 s of a stale purple card).
      if (await answeredAtTheMac()) {
        settleAsWorking = true;
        trace({ event: "local-answer", seq });
        trace({ event: "exit", reason: "local-answer" });
        await withdrawCard({ reason: "local-answer" });
        return;
      }
      // ABANDONED: the agent gave up on this hook, or a signal arrived (defaultTrace). Nobody will read
      // a decision — withdraw the card and exit silent.
      if (signalledNow() || deps.abandoned?.()) {
        // Settled as WORKING (the `finally`): the tool call was cancelled, not necessarily the turn.
        settleAsWorking = true;
        trace({ event: "exit", reason: "abandoned", seq });
        await withdrawCard({ reason: "abandoned", seq });
        return; // nobody reads stdout any more; the `finally` retires the hold marker
      }
      // STOPPED FROM THE PHONE: the turn is being stopped, so the tool it is waiting on must not run.
      // Deny here (never the fallback: that would open the agent's own prompt and park the turn), then
      // retire the worker's pending card best-effort so the phone drops its Allow/Deny.
      if (deps.stopRequested && await deps.stopRequested().catch(() => false)) {
        emit(denyLine(agent, deps.stopReason));
        settleAsWorking = true;
        trace({ event: "exit", reason: "stopped", seq });
        await withdrawCard({ reason: "stopped", seq });
        return;
      }
      const { data, status: httpStatus } = await pollDecision(seq);

      if (data) {
        misses = 0;
        definitiveFailures = 0;
        if (data.status === "answered" && typeof data.answerBlob === "string") {
          // The SHARED answered branch (applyAnswerBlob above) — byte-identical handling whether this
          // blob came from the worker poll or the LAN loopback poll. A decrypt failure inside it throws
          // to the outer catch → silent exit 0 (fail open), never a retry.
          if (await applyAnswerBlob(data.answerBlob, "worker") === "done") {
            return; // done — exactly one line emitted, or zero (release / mismatch)
          }
          // UNKNOWN decision verb — keep polling, but BOUNDED. An `answered` record is TERMINAL on the
          // worker (a re-answer 409s and the identical blob is served for the record's 24h TTL), so if the
          // SAME blob keeps coming back the verb will never become one we understand: the forward-compat
          // wait would freeze this terminal for the hook's full 86400 s timeout while issuing ~26k doomed
          // GETs. Count consecutive reads of the same record and release once the bound is hit (fail open
          // — CC shows its own dialog). A DIFFERENT answerBlob resets the count, so a genuine later answer
          // is still honored, and `pending` polls never touch it.
          unknownReads = data.answerBlob === unknownBlob ? unknownReads + 1 : 1;
          unknownBlob = data.answerBlob;
          if (unknownReads >= MAX_UNKNOWN_ANSWER_READS) {
            trace({ event: "release", reason: "unknown-decision-terminal", reads: unknownReads });
            trace({ event: "exit", reason: "unknown-decision" });
            return; // a verb we will never understand on a record that will never change → fail open
          }
        } else if (typeof data.status === "string" && data.status !== "pending") {
          // A TERMINAL status is not independent evidence that the user did not answer. When the phone
          // answers over LAN, the watchdog's split-brain backstop echoes /v1/cc/decision/resolve, which
          // retires this very record as "superseded" — so the answer's OWN delivery is what produces the
          // status about to fail us open, and the loop returns here long before it reaches the
          // `loopback.wait` that would have handed the blob over. Ask the local store once, first.
          const settled = loopback === undefined ? undefined : await loopback.settle();
          if (settled !== undefined && await applyAnswerBlob(settled, "lan") === "done") return;
          trace({ event: data.status === "expired" ? "expired" : "superseded", status: data.status });
          trace({ event: "exit", reason: data.status });
          return; // expired/superseded/unknown → silent
        }
      } else {
        // DEFINITIVE vs transient. 401/403/404/410 mean this pairing cannot read this record at all
        // (unauthorized / revoked / GC'd), so every one of the remaining ~100 polls would fail identically
        // — a ~5.4 min frozen terminal for an outcome already known. Mirror runHook's gone strike: two
        // CONSECUTIVE definitive responses (a single one can be a racing delete/deploy) release at once.
        // Everything else — 429, 5xx, a transport throw — stays transient and rides the miss cap.
        if (DEFINITIVE_POLL_STATUSES.has(httpStatus)) {
          definitiveFailures += 1;
          if (definitiveFailures >= MAX_DEFINITIVE_POLL_FAILURES) {
            trace({ event: "giveup", reason: "definitive", status: httpStatus, strikes: definitiveFailures });
            trace({ event: "exit", reason: "definitive" });
            return; // unpaired/revoked → fail open immediately, not in 5 minutes
          }
        } else {
          definitiveFailures = 0;
        }
        if (++misses >= MAX_CONSECUTIVE_MISSES) {
          // SUSTAINED unreachability — ~5 min of consecutive unusable polls, transport throws and 429/5xx
          // alike (a definitive status released two strikes ago, above). Fail open at the Mac, and tell
          // the phone the truth on the way out: this row is not a question waiting for a tap, it is a
          // computer that lost contact and will ask again. The settle rides the `finally`'s
          // compare-and-clear, so it lands before the marker is retired.
          attentionStalled = true;
          trace({ event: "giveup", misses, stalled: true });
          trace({ event: "exit", reason: "giveup" });
          return; // sustained downlink failure → fail open silently
        }
      }
      // THE WORKER CADENCE IS THIS LINE, UNCHANGED: `sleep(interval + jitter())` is still what paces the
      // loop. The race only lets a LAN-delivered answer cut the wait SHORT — it can never extend it, and
      // the loopback ticker runs on its own stack, so a wedged listener cannot delay the next poll.
      const lanBlob = await loopback.wait(Promise.race([sleep(interval + jitter()), new Promise<void>((r) => { wakeHold = r; if (signalledNow()) r(); })]));
      if (lanBlob !== undefined) {
        // Same code path as a worker-delivered answer, by construction. An unrecognized verb here does
        // NOT keep the LAN channel open (the poller retires itself after one delivery): the worker poll
        // owns the bounded unknown-answer wait, exactly as before.
        if (await applyAnswerBlob(lanBlob, "lan") === "done") return;
      }
    }
  } catch (e) {
    // Silence + exit 0 is the contract — never surface into a Claude Code session, never block. The
    // error is recorded by CLASS (+ code) only — see errorTag: a thrown message can quote the hook
    // payload it choked on, and this trace is a plaintext file on disk.
    trace({ event: "exit", reason: "exception", ...errorTag(e) });
  } finally {
    // Stop the detached loopback ticker on EVERY exit (emitted, released, give-up, exception). The
    // process is normally about to exit anyway; this is what keeps it from outliving the hold in-process.
    try { loopback?.stop(); } catch { /* best-effort */ }
    // Retire this process's hold marker the same way — answered, released, expired, gave up, threw. It
    // is a compare-and-clear (a parallel tool's LATER hold must survive our exit), and it is NOT the
    // only release: a SIGKILL, or the SIGTERM a closed terminal sends, never reaches a `finally`, so the
    // feed's own holder-liveness and TTL guards are what make a marker impossible to wedge.
    //
    // The record settle rides INSIDE that compare-and-clear, which is the only place that knows both
    // things it depends on: that we still own the marker (a newer hold's card must not be walked back by
    // our exit), and that the record is written BEFORE the unlink (a reconcile pass must never observe
    // "marker gone + record stale" — see clearDecisionHoldAt). Best-effort, like everything here: a
    // failed settle must never cost the user their approval or surface into the session.
    if (heldSessionId !== undefined) {
      try {
        await (deps.clearHoldFn ?? defaultClearHold())(
          // `holdId` (undefined for the hook agents) is what keeps a sibling hold running in the SAME
          // process from being cleared by ours — the pid compare cannot tell those two apart.
          heldSessionId, deps.holdPid ?? process.pid, settleHeldRecord, deps.holdId,
        );
      } catch { /* best-effort */ }
    }
  }
}

// ---- local escape-hatch command (off/on/status) -------------------------------------------

export interface ApprovalsDeps {
  noHoldPath?: string;
  print?: (line: string) => void;
}

/** `cc-permission off|on|status`: toggle/report the local no-hold flag. `off` pauses remote approvals
 *  (creates the flag → prompts stay in the terminal); `on` resumes them (removes the flag); `status`
 *  reports which. Always exits 0. */
export async function approvalsCommand(sub: "off" | "on" | "status", deps: ApprovalsDeps = {}): Promise<number> {
  const path = deps.noHoldPath ?? NO_HOLD_PATH;
  const print = deps.print ?? ((line: string) => console.log(line));
  if (sub === "off") {
    await atomicWrite(path, "", 0o600);
    print("Remote approvals are OFF for this computer — Claude Code permission prompts will appear in the terminal as usual (your phone is not asked).");
    return 0;
  }
  if (sub === "on") {
    await unlink(path).catch(() => {}); // already on / never set — fine
    print("Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny.");
    return 0;
  }
  // status
  print(await flagExists(path)
    ? "Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run `on` to resume."
    : "Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run `off` to pause them here.");
  return 0;
}
