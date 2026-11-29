/** The OpenCode plugin entrypoint — nomo's third agent.
 *
 *  UNLIKE the Claude Code and Codex integrations, this is NOT a hook. OpenCode has no hook system: it
 *  discovers `{plugin,plugins}/*.{ts,js}` and `import()`s ONE resident module into its own server
 *  process, then feeds it a fire-and-forget event firehose. So there is no one-shot process, no
 *  `$PLUGIN_ROOT` staleness, no shim — and equally no free lunch: everything this file does happens
 *  inside the user's editor process and must never throw into it, never block it, and never print.
 *
 *  DEFENSIVE AT MODULE SCOPE. A throw during import kills this plugin permanently for the life of that
 *  OpenCode server (Bun caches the failed module resolution — a later, healthy import of the same
 *  specifier gets the cached failure). So this module does NO work at load: it declares functions and
 *  a default export, and every side effect lives inside `server()`/the hooks, each wrapped. The legacy
 *  loader also throws `TypeError` on any non-function NAMED export, so the module exports exactly one
 *  thing: the `{id, server, setup}` default.
 *
 *  ONE FILE, BOTH MAJORS. OpenCode 1.x reads `server` and ignores `setup`; 2.x rejects a default without
 *  `setup` (or `effect`) and ignores `server`. `setup` adapts the 2.x context onto `server()` — see v2.ts.
 *
 *  UNPAIRED IS THE COMMON CASE. `loadConfig()` returning null (no `~/.config/cc-status/config.json`)
 *  means this machine was never paired with the phone; we return `{}` and cost the user nothing.
 *  Pairing is shared across agents — pair once from Claude Code or Codex and this plugin is paired.
 */

import { execFile, spawn } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { hostname, scaled, timeScale } from "../core/test-seams"; // hostname: os.hostname(), or NOMO_TEST_HOSTNAME (test seam)
import { readReceipts } from "../core/antigravity-inbox";
import { buildEnvelope, markDoneDelivered, trackSession } from "../core/hook";
import {
  atomicWrite, Config, ensureWatchdog, folderIdentity, FolderIdentity, fullTextForRecord,
  lastHookPath, loadConfig, postFullText, runtimeArgs, SessionOrigin, SESSIONS_DIR, WATCHDOG_PATH, WATCHDOG_PID_PATH,
} from "../core/shared";
import {
  ocDecisionRequest, OcDecisionRequest, ocPost, ocResolvedRequestId, ocResolveOnRelay, ocTrace, runOcApproval,
} from "./approvals";
import { ocWatchRemote } from "./remote";
import {
  newOcState, ocCloseUnattended, ocEndFrames, ocForgetStatusFrame, OcFrame, ocPromptAsked, ocPromptFrame, ocPromptHeld,
  ocPromptResolved, ocPromptsEndedBy, ocRowHeld, OcState, ocUnattendedRoots, postOcEvent, reduceOcEvent,
} from "./state";
import {
  OC_V2_EVENT_TYPES, ocClientCount, ocV1Backfill, ocV1Events, ocV2Client, ocV2Scope, ocWatchClients, ocWatchdogServesUs, resolveRuntime,
} from "./v2";

/** The verified-live shape of OpenCode's `PluginInput` (1.18.15). Declared structurally rather than
 *  imported from `@opencode-ai/plugin`, which is not a dependency of this repo (the plugin ships as a
 *  bundle, and adding an npm dep to a zero-dependency plugin to get five field names is a bad trade).
 *  Note there is NO `app` key — the published docs' examples are out of date. */
interface OpenCodePluginInput {
  directory?: string;
  worktree?: string;
  /** OpenCode's own `OpencodeClient`. THE reply transport for the permission/question routes — the
   *  typed surface has no namespace for either, so `approvals.ts`'s `ocPost` goes through the
   *  generated SDK's `_client.post`. Untyped here for the same reason the rest of this interface is. */
  client?: unknown;
  /** A URL OBJECT ending in "/". LOOKS like this server's origin and IS NOT: OpenCode's getter
   *  fabricates `http://localhost:4096` whenever there is no TCP listener, which is every TUI session.
   *  Never reach for it without reading `ocPost` first — it is a fallback, not a route. */
  serverUrl?: unknown;
  /** OpenCode 2.x only (set by `setup`): its questions are forms, which no plugin route can answer, so a
   *  question is shown as "answer at your Mac" and never held. Absent on 1.x, which keeps holding. */
  questionsOnComputer?: boolean;
  /** OpenCode 2.x HEADLESS server only (set by `setup`) — see `isSharedServer`. Close a row parked on a
   *  prompt once no OpenCode window is attached to answer it (NOM-214). */
  watchClients?: boolean;
  /** OpenCode 2.x only (set by `setup`): the remote controls this OpenCode can honor — any of "reply",
   *  "interrupt", "denyNote" — sealed as the blob's `controls` on every frame and card. Its presence is
   *  also what turns on the 2.x-only state (honest-state keys, reply receipts); 1.x never sets it. */
  controls?: string[];
  /** OpenCode 2.x only: handed the row-repaint the remote pump calls after it delivers a reply. */
  onRepublish?: (republish: (sessionID: string) => void) => void;
}

interface OpenCodeHooks {
  event?: (input: { event: unknown }) => Promise<void>;
  dispose?: () => Promise<void>;
}

/** THE LANDMINE (plan landmine #2). `ensureWatchdog`'s default spawner falls back to
 *  `process.execPath` — under OpenCode that is OpenCode's own single-file Bun executable, and
 *  `opencode …/cc-watchdog.mjs` is not a JS-runtime invocation, it is OpenCode being told to open a
 *  file. So we resolve a REAL runtime the same way `plugin/scripts/run.sh` does, in the same order:
 *  `$NOMO_RUNTIME` (the shim's own resolved interpreter, when a hook set it) → the `~/.config/
 *  cc-status/runtime` cache run.sh writes → give up in silence.
 *
 *  Giving up is not cosmetic: the watchdog's `kill(pid,0)` sweep (~5s) is the ONLY thing that retires
 *  a row when the OpenCode server dies without a `dispose()` (a SIGKILL, a crash, a closed terminal).
 *  Without it the phone holds a working row until the worker's one-hour eviction. */
function spawnWatchdog(): void {
  const runtime = resolveRuntime();
  if (!runtime) return; // silence is the contract; the worker's eviction is the remaining backstop
  spawn(runtime, runtimeArgs(runtime, [WATCHDOG_PATH]), { detached: true, stdio: "ignore" }).unref(); // NOM-133
}

/** How long a CONFIRMED-live watchdog is taken on trust before we look again. A hook pays the check
 *  once per process; this plugin is RESIDENT and calls it on every frame, and the check is not cheap —
 *  it hashes the whole ~341 KB watchdog bundle and forks a `ps` — all of it on the thread OpenCode
 *  runs its own server on. A minute of trust turns steady-state frames into no syscalls at all while
 *  still re-verifying often enough that a daemon killed mid-session is respawned long before the
 *  worker's one-hour eviction would matter. */
const WATCHDOG_TRUST_MS = scaled(60_000, timeScale()); // NOMO_TIME_SCALE: test seam (test-seams.ts)
/** When that trust expires. Only a POSITIVE verdict extends it (ensureWatchdog's return): a spawn, a
 *  failure, or the test opt-out leaves it in the past, so the very next frame checks again. */
let watchdogTrustedUntil = 0;

/** The resident twin of a hook's bare `ensureWatchdog()` call — same guarantee, TTL'd. */
function ensureWatchdogCached(now: number): void {
  if (now < watchdogTrustedUntil) return;
  watchdogTrustedUntil = ensureWatchdogIfSpawnable() ? now + WATCHDOG_TRUST_MS : 0;
}

/** ensureWatchdog, but NEVER when this process could not start the replacement: its eviction SIGTERMs an
 *  older daemon before spawning, and with no runtime that left no daemon at all until some hook started
 *  the older one again — over and over (the 2.5.3 field churn, a new watchdog every ~20 s). */
function ensureWatchdogIfSpawnable(): boolean {
  if (resolveRuntime() === undefined) return false;
  if (CHECK_LOG) try { appendFileSync(CHECK_LOG, "check\n"); } catch { /* test log only */ }
  return ensureWatchdog({ spawnWatchdog });
}
/** NOMO_TEST_WATCHDOG_CHECK_LOG (test seam, test-seams.ts): a line per full check above; unset, no log. */
const CHECK_LOG = process.env.NOMO_TEST_WATCHDOG_CHECK_LOG;

/** How often the idle guard looks. A phone command an OLDER daemon receives is dropped (it does not know
 *  OpenCode's Reply/Interrupt), so this bounds that window; the phone re-sends a reply until it sees a
 *  receipt, so a reply lands within about one interval of the older daemon being replaced. */
const WATCHDOG_GUARD_MS = scaled(15_000, timeScale()); // NOMO_TIME_SCALE: test seam (test-seams.ts)

/** NOM-213 field bug: an idle OpenCode 2.x session posts no frames, so the per-frame ensureWatchdog never
 *  ran, and a watchdog spawned meanwhile by an OLDER plugin (Claude Code's marketplace copy often lags)
 *  owned the command queue and dropped OpenCode-only commands. So while this plugin is resident, re-check
 *  every WATCHDOG_GUARD_MS with the cheap test, and only when it fails pay for the full ensureWatchdog —
 *  whose highest-version-wins rule evicts the older daemon (and an older plugin's hooks then leave this
 *  one alone). Never throws. Returns `stop`. */
function guardWatchdog(): () => void {
  const timer = setInterval(() => {
    try {
      let raw: string | undefined;
      try { raw = readFileSync(WATCHDOG_PID_PATH, "utf8"); } catch { /* no daemon */ }
      if (ocWatchdogServesUs(raw)) return;
      watchdogTrustedUntil = ensureWatchdogIfSpawnable() ? Date.now() + WATCHDOG_TRUST_MS : 0;
    } catch { /* never into OpenCode */ }
  }, WATCHDOG_GUARD_MS);
  (timer as { unref?: () => void }).unref?.();
  return () => clearInterval(timer);
}

/** How many OpenCode windows are attached to THIS server process — see ocClientCount. Async and
 *  bounded (~30 ms, 2 s cap): it runs inside OpenCode's own server and must never block it. */
function serverClients(): Promise<number | undefined> {
  return new Promise((resolve) => {
    try {
      execFile("lsof", ["-nP", "-a", "-p", String(process.pid), "-iTCP", "-FnT"], { timeout: 2000 },
        (_error, stdout) => resolve(ocClientCount(String(stdout ?? ""))));
    } catch { resolve(undefined); }
  });
}

/** Is this the 2.x server every window SHARES — `opencode serve --service` (the default background
 *  service) or a plain `opencode serve`? There, closing a window kills no process, so the watchdog's
 *  pid reap never fires (NOM-214), and every window reaches it over TCP, so the socket table can tell
 *  whether one is still attached. NOT `--standalone`, which is a private `serve --stdio` child that
 *  talks to its one TUI over stdio (it listens too, so its TCP table would read "no window" while the
 *  TUI is open) and exits with it, where the pid reap already works. */
function isSharedServer(argv: readonly string[] = process.argv): boolean {
  return argv.includes("serve") && !argv.includes("--stdio");
}

interface OcContext {
  config: Config;
  machine: string;
  folder: FolderIdentity;
  origin: SessionOrigin;
  state: OcState;
  /** 2.x: see OpenCodePluginInput.controls. Undefined on 1.x, whose blobs stay byte-identical. */
  controls?: string[];
}

/** The 2.x append-last blob keys for one frame (docs/opencode-2x-remote-contract.md), in wire order.
 *  Undefined on 1.x. */
async function ocExtraFields(ctx: OcContext, frame: OcFrame): Promise<Record<string, unknown> | undefined> {
  if (!ctx.controls) return undefined;
  const replies = await readReceipts(SESSIONS_DIR, frame.sessionId).catch(() => ({}));
  return {
    ...(ctx.controls.length > 0 ? { controls: ctx.controls } : {}),
    ...(frame.phase ? { phase: frame.phase } : {}),
    ...(frame.retryAt !== undefined ? { retryAt: frame.retryAt } : {}),
    ...(frame.retryReason ? { retryReason: frame.retryReason } : {}),
    ...(frame.outcome ? { outcome: frame.outcome } : {}),
    ...(frame.outcomeReason ? { outcomeReason: frame.outcomeReason } : {}),
    ...(frame.bgAgents ? { bgAgents: frame.bgAgents } : {}),
    ...(Object.keys(replies).length > 0 ? { replies } : {}),
  };
}

/** Turn one planned frame into the same three effects a hook produces, in the same order: seal the
 *  envelope, write the session record (BEFORE the POST — `donePending` is stamped pessimistically so
 *  a lost `done` stays owed), then POST and, only on a confirmed 2xx, clear the done debt.
 *
 *  The record's pid is `process.pid` — the OPENCODE SERVER's pid. That is the whole liveness contract:
 *  the watchdog reaps this row within ~5s of that process dying. */
async function send(ctx: OcContext, frame: OcFrame): Promise<void> {
  const now = Date.now();
  // There is no hook payload on this path — the frame IS the payload — so the input carries only what
  // buildBlob genuinely needs from it (the session id and the cwd the folder identity is pinned to) and
  // the free-text sub-status rides the `detailOverride` seam instead of a hook shape reverse-engineered
  // to produce it.
  const input: Record<string, unknown> = { session_id: frame.sessionId, cwd: ctx.folder.cwd };
  /** The `plan` the blob actually ended up carrying — appendFittedPlan may truncate a long todo list
   *  (or drop it) to stay inside the worker's 3072-char sealed ceiling. Captured from the tee so the
   *  overflow can be parked for the LAN `read` op and the remote /v1/cc/full pull. */
  let fittedPlan: string | undefined;
  const envelope = await buildEnvelope(
    input, ctx.machine, now, frame.title, ctx.config.e2eKey, false, "opencode",
    frame.startedAt, frame.turnStartedAt, ctx.folder, frame.model,
    { op: frame.op, prio: frame.prio, status: frame.status },
    undefined, frame.plan, undefined, (plain) => { fittedPlan = plain.plan; }, frame.detail,
    await ocExtraFields(ctx, frame),
  );
  // An unsealable frame reaches the phone exactly as little as a failed POST does — retract the skip
  // key for the same reason (see ocForgetStatusFrame).
  if (!envelope) { ocForgetStatusFrame(ctx.state, frame.sessionId); return; }
  /** The WHOLE todo list, capped, parked on the session record — even when it fitted the blob whole.
   *  This is the only copy of an OpenCode plan any REBUILT frame has: a watchdog corrective or a LAN
   *  record-terminal frame re-seals a fresh plaintext from the record and would otherwise ship the row
   *  with no plan at all until the next plugin-authored frame (see the adapter's `ambientPlan`). It
   *  also serves the LAN `read` op, which simply returns the same text the blob already carries when
   *  nothing was cut. */
  const planFull = fullTextForRecord(frame.plan, undefined);
  // Started BEFORE the event POST and awaited after, exactly like the permission hold's own upload: a
  // parked list must never sit in front of the frame that puts the row on the phone. The UPLOAD is
  // still gated on something actually having been CUT (`fullTextForRecord` against the fitted copy →
  // undefined when the blob already carries the whole list), which is the overwhelmingly common case —
  // a real todo list maxes at ~972 chars against an 1800 budget — and is a no-op inside postFullText:
  // no upload, no KV write.
  const fullUpload = postFullText(ctx.config, frame.sessionId, "plan", fullTextForRecord(frame.plan, fittedPlan));
  await trackSession(
    frame.sessionId, frame.op, frame.prio, frame.status, envelope.blob as string | undefined,
    ctx.machine, ctx.folder,
    "", // no transcript: OpenCode's history is SQLite, and every reader guards an empty path
    "opencode", frame.startedAt, frame.turnStartedAt, undefined, frame.title, ctx.config.pairingId,
    frame.model, false, process.pid, ctx.origin, false, undefined, undefined, planFull,
  );
  ensureWatchdogCached(now);
  // Liveness stamp — the OpenCode twin of the one runHook writes for Claude/Codex (core/hook.ts). It
  // is the ONLY on-disk proof this resident plugin is loaded and producing frames: OpenCode has no
  // hooks to count and no transcript directory to date, so without it `nomo status` cannot tell "the
  // plugin is running, you just haven't started a turn" from "the plugin never loaded". Best-effort
  // and swallowed, like every other write on this path — the editor must never see it fail.
  await atomicWrite(lastHookPath("opencode"), String(now)).catch(() => {});
  const delivered = await postOcEvent(ctx.config, envelope);
  if (delivered && frame.op === "done") await markDoneDelivered(frame.sessionId);
  // NOT delivered → the phone never saw this frame, so the reducer must stop believing it did.
  if (!delivered) ocForgetStatusFrame(ctx.state, frame.sessionId);
  await fullUpload;
}

const server = async (input: OpenCodePluginInput): Promise<OpenCodeHooks> => {
  try {
    const config = await loadConfig();
    if (!config) return {}; // not paired — no-op in silence, the same contract as the hooks

    const directory = typeof input?.directory === "string" && input.directory.length > 0
      ? input.directory
      : typeof input?.worktree === "string" ? input.worktree : undefined;
    const ctx: OcContext = {
      config,
      machine: config.machineName ?? hostname().replace(/\.local$/, ""),
      // The `event` hook is DIRECTORY-SCOPED by OpenCode itself, so one plugin instance only ever
      // sees one project's sessions: the folder identity is resolved once, at init, and pinned for
      // every session this instance reports.
      folder: folderIdentity(directory),
      origin: { hook_event_name: "opencode", ...(directory ? { cwd: directory } : {}), ppid: process.ppid },
      state: newOcState(input?.controls !== undefined),
      ...(input?.controls !== undefined ? { controls: input.controls } : {}),
    };

    // Serialize every send. Frames for one session must reach the worker in order, and OpenCode
    // dispatches the `event` hook WITHOUT awaiting it (`void hook.event(...)`), so two events ~10ms
    // apart would otherwise race through two 2s POSTs. ponytail: one global chain, not per-session —
    // the volume is a handful of frames per turn; split it if a busy multi-session server ever lags.
    let chain: Promise<void> = Promise.resolve();
    const enqueue = (task: () => Promise<void>): Promise<void> => {
      chain = chain.then(task).catch(() => { /* never surface into the user's editor */ });
      return chain;
    };

    // The reply transport, resolved ONCE at init. Without it a hold could put an Allow button on the
    // phone that this process has no route to honor, which is strictly worse than not holding at all —
    // so no transport, no approvals, and the TUI dialog stays the only way to answer.
    const serverUrl = input?.serverUrl === undefined || input.serverUrl === null
      ? undefined
      : String(input.serverUrl);
    const canReply = ocPost(input?.client, serverUrl) !== undefined;

    /** OpenCode request id (`per_…` / `que_…`) → the decision id its hold is polling the worker for.
     *  The map IS the hold registry: an entry means "a hold for this request is still running", which
     *  is what makes the reject/always cascades resolvable (see ocResolveOnRelay). */
    const holds = new Map<string, string>();

    /** Repaint a session's ROOT row from the pending-prompt registry: needsAttention while a prompt is
     *  up, working again once the last one is gone. Called on every edge (asked, replied, hold ended)
     *  and it READS the answer each time, so no edge has to know what the others did. Paints nothing
     *  while a hold's card owns the row — see ocPromptHeld. `workingOnly` is for the one caller that
     *  must never repaint attention (a GRANTED hold's exit, below).
     *
     *  THE FRAME IS DECIDED WHEN IT IS SENT, inside the chain — not when the edge fired. The chain can be
     *  seconds deep (each send is a POST with a 2 s budget), and a hold posts its card on a different
     *  route entirely: a "working" decided at enqueue time for an answered prompt landed AFTER the next
     *  prompt's card and, being a prio:0 frame, took that card down. */
    const repaint = (sessionID: string, workingOnly = false): Promise<void> => enqueue(async () => {
      const frame = ocPromptFrame(ctx.state, sessionID);
      if (frame && !(workingOnly && frame.status !== "working")) await send(ctx, frame);
    });

    /** Send one REDUCER-planned frame — unless it is a working update and a hold's card has gone up on
     *  its row while it sat in the chain (the same hazard repaint has; the reducer mutes working only for
     *  prompts that were already up when it planned). Only `update`/working is dropped: a `start` opens
     *  the row the hold needs, and done/end are the truth whatever is held. The skip key is retracted so
     *  the busy that follows the hold is sent rather than taken for a repeat. */
    const sendPlanned = async (frame: OcFrame): Promise<void> => {
      if (frame.op === "update" && frame.status === "working" && ocRowHeld(ctx.state, frame.sessionId)) {
        ocForgetStatusFrame(ctx.state, frame.sessionId);
        return;
      }
      await send(ctx, frame);
    };

    /** Start ONE hold, detached. Deliberately NOT on `enqueue`: a hold is unbounded by design (the
     *  phone owns the dialog), and putting it on the send chain would freeze every session frame on
     *  this server behind one unanswered prompt. */
    const hold = (request: OcDecisionRequest): void => {
      if (holds.has(request.id)) return;
      // A SUBAGENT's prompt is SHOWN, not held: its root row goes needsAttention ("answer at your
      // Mac") instead of sitting on working while OpenCode waits on a human. It gets no Allow/Deny
      // card — the hold machinery (marker, record, settle) is keyed by the session that asked, and
      // that session has no row. The same plain attention covers a server we have no reply route to.
      if (!canReply || (request.kind === "question" && input?.questionsOnComputer === true)
        || ctx.state.children.has(request.sessionID)) { void repaint(request.sessionID); return; }
      const requestId = crypto.randomUUID();
      holds.set(request.id, requestId);
      ocPromptHeld(ctx.state, request.id, true);
      let delegated = false;
      void runOcApproval(request, {
        config: ctx.config,
        client: input?.client,
        serverUrl,
        cwd: ctx.folder.cwd,
        requestId,
        ...(ctx.controls && ctx.controls.length > 0 ? { cardExtra: { controls: ctx.controls } } : {}),
        // The local no-hold escape hatch: report the session as blocked on the user and let OpenCode's
        // own dialog take it, exactly like the hooks' fire-and-forget delegate.
        delegate: async () => {
          delegated = true;
          ocPromptHeld(ctx.state, request.id, false); // paused = no card, so the row is ours to paint
          await repaint(request.sessionID);
        },
      }).catch(() => ({ answered: false, granted: false }) /* runOcApproval swallows everything; this is the belt */)
        .then(({ answered, granted }) => {
          holds.delete(request.id);
          ocPromptHeld(ctx.state, request.id, false);
          if (answered) return; // the hold re-sealed the record as working itself
          // A GRANTED HOLD'S UNANSWERED EXIT RE-SEALS THE RECORD AS needsAttention (runPermissionHook's
          // settle), up to one poll (~3 s) AFTER the `permission.replied` that already repainted the
          // row working when the user answered at the Mac — a stale yellow the watchdog/LAN feed would
          // then re-ship. So re-assert working if that is what the registry says, and never attention:
          // that settle already wrote it, with its `reconnecting` marker when the hold gave up. The
          // paused path painted its own attention in `delegate`, so it is working-only here too.
          //
          // A HOLD THAT WAS NEVER GRANTED (the worker refused it, or the POST never landed) wrote
          // NOTHING: no marker, so no settle — while the registry mutes every busy for as long as the
          // prompt is pending. Paint whatever the registry says, which is the plain needsAttention
          // ("answer at your Mac") until OpenCode reports the prompt gone.
          void repaint(request.sessionID, granted || delegated);
        });
    };

    /** A prompt is over (replied, its tool finished, its session ended): forget it and repaint. */
    const settle = (opencodeId: string): void => {
      const root = ocPromptResolved(ctx.state, opencodeId);
      if (root !== undefined) void repaint(root);
    };

    /** OpenCode resolved a request without us — the user answered at the Mac, or a reject/always
     *  cascade took it down with a sibling. Retire the phone's card so it cannot be left hanging. */
    const retire = (opencodeId: string): void => {
      const requestId = holds.get(opencodeId);
      if (requestId === undefined) return;
      holds.delete(opencodeId);
      void ocResolveOnRelay(ctx.config, requestId);
    };

    // 2.x: a phone reply was delivered (or refused) — repaint the row so its receipt reaches the phone.
    // Whatever the registry says the row shows now (working / attention); an idle row gets the receipt
    // on the turn the reply itself starts, and a held card keeps the card (its next frame carries it).
    input?.onRepublish?.((sessionID) => void repaint(sessionID));

    /** NOM-214: on the shared 2.x server, close every row parked on a prompt with no window left to
     *  answer it. Decided inside the chain, at send time, like repaint. */
    const stopWatching = input?.watchClients === true
      ? ocWatchClients({
        count: serverClients,
        pending: () => ocUnattendedRoots(ctx.state).length > 0,
        close: () => void enqueue(async () => { for (const frame of ocCloseUnattended(ctx.state)) await send(ctx, frame); }),
      })
      : undefined;
    // 2.x only (1.x has no OpenCode-only phone commands): keep a daemon that can serve them running.
    const stopGuard = ctx.controls ? guardWatchdog() : undefined;

    return {
      event: async ({ event }) => {
        try {
          // The approval channels first, and they are EXCLUSIVE of the lifecycle reducer: neither
          // `permission.asked` nor `question.asked` is a session frame — each opens a hold that POSTs
          // its own decisionPending frame on a different route entirely.
          const request = ocDecisionRequest(event);
          if (request) { ocPromptAsked(ctx.state, event); hold(request); return; }
          const resolved = ocResolvedRequestId(event);
          if (resolved) { retire(resolved); settle(resolved); return; }
          const frame = reduceOcEvent(ctx.state, event);
          // AFTER the reducer (a turn end plans its done first, and then there is nothing to repaint)
          // and BEFORE the await (state must be folded in arrival order; sends are ordered by the chain).
          const sent = frame ? enqueue(() => sendPlanned(frame)) : undefined;
          for (const ended of ocPromptsEndedBy(ctx.state, event)) {
            // Only a finished TOOL retires a card: that is per-call proof the request is gone. A turn
            // end just stops the prompt muting the row — a hold is never taken down on inference.
            if (ended.byTool) retire(ended.id);
            settle(ended.id);
          }
          await sent;
        } catch { /* one malformed event must never break the firehose */ }
      },
      dispose: async () => {
        try {
          stopWatching?.();
          stopGuard?.();
          // Every pending question/permission is auto-rejected by OpenCode's own service finalizer at
          // shutdown, and it publishes no event for that — so the cards have to be retired from here or
          // they outlive the server that could have answered them.
          for (const opencodeId of [...holds.keys()]) retire(opencodeId);
          const frames = ocEndFrames(ctx.state);
          await enqueue(async () => { for (const frame of frames) await send(ctx, frame); });
        } catch { /* teardown is best-effort; the watchdog's pid sweep is the backstop */ }
      },
    };
  } catch {
    return {}; // a broken init must never take the editor down with it
  }
};

/** The verified 2.x plugin context (v2.4.1 `@opencode/plugin` promise `Context`), structurally — the
 *  four members this plugin touches. */
interface OpenCodeV2Context {
  location?: { directory?: unknown };
  session?: {
    get?: (input: { sessionID: string }) => Promise<unknown>;
    /** v2.x `SessionDomain.prompt` — admits a user message; `delivery:"steer"` reaches the model before
     *  its next call (and wakes an idle session); a repeated `id` is reconciled, never added twice. */
    prompt?: (input: { sessionID: string; text: string; delivery: "steer"; id: string }) => Promise<unknown>;
    /** v2.x `SessionDomain.interrupt` → `{interrupted}` (false = nothing was running). */
    interrupt?: (input: { sessionID: string }) => Promise<unknown>;
  };
  event?: { subscribe?: (options: { types: readonly string[]; signal: AbortSignal }) => AsyncIterable<unknown> };
  permission?: {
    reply?: (input: { sessionID: string; requestID: string; decision: string; message?: string }) => Promise<unknown>;
  };
}

/** OpenCode 2.x entry. Runs `server()` with the 2.x reply seam dressed as a 1.x client, then pumps the
 *  2.x event stream through the translator into the very same `event` hook. MUST NOT await the pump:
 *  OpenCode awaits `setup` while loading plugins, and the stream never ends on its own. Returns the
 *  cleanup OpenCode calls on unload (dispose + stop the pump). */
const setup = async (ctx: OpenCodeV2Context): Promise<(() => Promise<void>) | undefined> => {
  try {
    const subscribe = ctx?.event?.subscribe;
    const reply = ctx?.permission?.reply;
    if (typeof subscribe !== "function") return undefined;
    const directory = typeof ctx.location?.directory === "string" && ctx.location.directory.length > 0
      ? ctx.location.directory
      : undefined;
    /** permission requestID → its session, because the 2.x reply needs both. */
    const sessions = new Map<string, string>();
    /** Sessions that are ours / another directory's — see ocV2Scope. */
    const known = new Set<string>();
    const foreign = new Set<string>();
    const getSession = ctx.session?.get;
    const prompt = ctx.session?.prompt;
    const interrupt = ctx.session?.interrupt;
    // What THIS OpenCode can honor from the phone — only what its context really exposes.
    const controls = [
      ...(typeof prompt === "function" ? ["reply"] : []),
      ...(typeof interrupt === "function" ? ["interrupt"] : []),
      ...(typeof reply === "function" ? ["denyNote"] : []),
    ];
    let republish: (sessionID: string) => void = () => {};
    const hooks = await server({
      directory,
      client: typeof reply === "function"
        ? ocV2Client((i) => reply.call(ctx.permission, i), (id) => sessions.get(id))
        : undefined,
      questionsOnComputer: true,
      watchClients: isSharedServer(),
      controls,
      onRepublish: (fn) => { republish = fn; },
    });
    const onEvent = hooks.event;
    if (!onEvent) return undefined; // not paired — no subscription, nothing to clean up

    const abort = new AbortController();
    /** A session we have never seen: look it up once. Ours → replay its `session.created` first (parent,
     *  title, start); elsewhere → remember that. A failed lookup falls back to the event's own location. */
    const adopt = async (event: unknown, sessionID: string): Promise<boolean> => {
      let info: Record<string, unknown> | undefined;
      try {
        const got = typeof getSession === "function" ? await getSession.call(ctx.session, { sessionID }) : undefined;
        // The promise adapter hands back the Session.Info itself (seen live on 2.4.1), though the HTTP
        // route wraps it in `{data}` — take either.
        const record = got as { id?: unknown; data?: Record<string, unknown> } | undefined;
        info = record?.id !== undefined ? record as Record<string, unknown> : record?.data;
      } catch { /* not found / not reachable — decided below */ }
      const at = (info?.location as { directory?: unknown } | undefined)?.directory
        ?? (event as { location?: { directory?: unknown } }).location?.directory;
      if (typeof at !== "string" || (directory !== undefined && at !== directory)) { foreign.add(sessionID); return false; }
      known.add(sessionID);
      foreign.delete(sessionID);
      if (info && (event as { type?: unknown }).type !== "session.deleted") {
        for (const replayed of ocV1Backfill(sessionID, info)) void onEvent({ event: replayed });
      }
      return true;
    };
    const dispatch = async (event: unknown): Promise<void> => {
      const scope = ocV2Scope(event, directory, known, foreign);
      if (scope === "theirs") return;
      const e = event as { type?: unknown; data?: { id?: unknown; requestID?: unknown; sessionID?: unknown; form?: { sessionID?: unknown } } };
      if (scope === "ask") {
        // Awaited, so this session's next events wait behind its replayed `session.created`. Once per
        // new session, and in-process, so the stream never backs up on it.
        const sessionID = e.data?.sessionID ?? e.data?.form?.sessionID;
        if (typeof sessionID !== "string" || !await adopt(event, sessionID)) return;
      }
      if (e.type === "permission.asked" && typeof e.data?.id === "string" && typeof e.data.sessionID === "string") {
        sessions.set(e.data.id, e.data.sessionID);
      } else if (e.type === "permission.replied" && typeof e.data?.requestID === "string") {
        sessions.delete(e.data.requestID);
      }
      // NOT awaited, exactly like OpenCode 1.x's `void hook.event(...)`: the hook folds state
      // synchronously and orders its sends on its own chain, and a slow reader overflows the 2.x stream.
      for (const translated of ocV1Events(event)) void onEvent({ event: translated });
    };
    // Phone Reply / Interrupt, left on disk by the watchdog (see remote.ts). Ownership is this plugin
    // instance's location — a session never seen here is looked up once, like any event's.
    const stopRemote = ocWatchRemote({
      dir: SESSIONS_DIR,
      owns: async (sessionID) => known.has(sessionID)
        || (!foreign.has(sessionID) && await adopt({ type: "remote", data: { sessionID } }, sessionID)),
      prompt: typeof prompt === "function" ? (i) => prompt.call(ctx.session, i) : undefined,
      interrupt: typeof interrupt === "function" ? (i) => interrupt.call(ctx.session, i) : undefined,
      published: (sessionID) => republish(sessionID),
      trace: ocTrace,
    });
    void (async () => {
      // A failed stream (overflow, reload) is resubscribed; the events in between are lost, which the
      // reducer already tolerates (it adopts sessions it first sees mid-flight).
      while (!abort.signal.aborted) {
        try {
          for await (const event of subscribe.call(ctx.event, { types: OC_V2_EVENT_TYPES, signal: abort.signal })) {
            try { await dispatch(event); } catch { /* one malformed event must never break the stream */ }
          }
        } catch { /* fall through to the resubscribe */ }
        if (!abort.signal.aborted) await new Promise((resolve) => setTimeout(resolve, 1000));
      }
    })();
    return async () => {
      abort.abort();
      stopRemote();
      await hooks.dispose?.();
    };
  } catch {
    return undefined; // a broken init must never take the editor down with it
  }
};

export default { id: "nomo", server, setup };
