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
 *  THE ENGINE IS A CHILD PROCESS (plan 3.9). This bundle carries no sealing, no relay requests and no
 *  state-folder writes: it starts `nomo opencode-bridge` (bridge.ts) and asks it for all of that. What
 *  stays here is what needs OpenCode's in-process objects — event translation (v2.ts), the session
 *  reducer and prompt registry (state.ts), the send chain, the reply transport, `ctx.session.prompt` /
 *  `interrupt`, and the `lsof` window watcher.
 *
 *  UNPAIRED IS THE COMMON CASE. The bridge's hello answering `paired:false` (no
 *  `~/.config/cc-status/config.json`) means this machine was never paired with the phone; we return `{}`,
 *  the bridge exits, and the user pays one short process start. Pairing is shared across agents — pair
 *  once from Claude Code or Codex and this plugin is paired.
 */

import { execFile } from "node:child_process";
import { type OcApprovalResult, ocDecisionRequest, OcDecisionRequest, ocPost, ocResolvedRequestId, runOcApproval } from "./approvals";
import { type Bridge, connect } from "./bridge";
import { ocRemoteEvent } from "./remote";
import {
  newOcState, ocCloseUnattended, ocEndFrames, ocForgetStatusFrame, OcFrame, ocPromptAsked, ocPromptFrame, ocPromptHeld,
  ocPromptResolved, ocPromptsEndedBy, ocRowHeld, OcState, ocUnattendedRoots, reduceOcEvent,
} from "./state";
import { OC_V2_EVENT_TYPES, ocClientCount, type OcForm, ocForm, type OcFormRoute, ocV1Backfill, ocV1Events, ocV2Client, ocV2Scope, ocWatchClients } from "./v2";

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
  /** OpenCode 2.x without `ctx.session.form` (before 2.4.5; set by `setup`): its questions are forms, which
   *  no plugin route can answer there, so one is shown as "answer at your Mac" and never held. */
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
  /** OpenCode 2.x only: handed the bridge, whose `reply` / `interrupt` events the 2.x entry acts on. */
  onBridge?: (bridge: Bridge) => void;
}

interface OpenCodeHooks {
  event?: (input: { event: unknown }) => Promise<void>;
  dispose?: () => Promise<void>;
}

// The helper (`cc-watchdog`) is the bridge's business now: it checks it on every frame it sends (trusted
// for a minute once confirmed) and, on 2.x, keeps an idle guard that evicts an OLDER helper which would
// drop OpenCode-only phone commands (NOM-213). Being the engine binary itself, the bridge can always start
// the replacement it evicts for — the 2.5.3 "no runtime" churn cannot happen any more.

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
  bridge: Bridge;
  /** The instance's pinned directory: the bridge resolves (and caches) its folder identity from it. */
  dir?: string;
  state: OcState;
  /** 2.x: see OpenCodePluginInput.controls. Undefined on 1.x, whose blobs stay byte-identical. */
  controls?: string[];
}

/** The 2.x append-last blob keys for one frame (docs/opencode-2x-remote-contract.md), in wire order,
 *  minus `replies`: the bridge reads the receipts and appends them last. Undefined on 1.x. */
function ocExtraFields(ctx: OcContext, frame: OcFrame): Record<string, unknown> | undefined {
  if (!ctx.controls) return undefined;
  return {
    // A closed session takes no message. Never an empty list: the app keeps the last one it knew.
    ...(frame.op === "end" ? { controls: ["denyNote"] } : ctx.controls.length > 0 ? { controls: ctx.controls } : {}),
    ...(frame.phase ? { phase: frame.phase } : {}),
    ...(frame.retryAt !== undefined ? { retryAt: frame.retryAt } : {}),
    ...(frame.retryReason ? { retryReason: frame.retryReason } : {}),
    ...(frame.outcome ? { outcome: frame.outcome } : {}),
    ...(frame.outcomeReason ? { outcomeReason: frame.outcomeReason } : {}),
    ...(frame.stopCode ? { stopCode: frame.stopCode } : {}),
    ...(frame.resetAt !== undefined ? { resetAt: frame.resetAt } : {}),
    ...(frame.bgAgents ? { bgAgents: frame.bgAgents } : {}),
  };
}

/** Hand one planned frame to the bridge, which produces the same effects a hook does, in the same order:
 *  seal the envelope, write the session record (BEFORE the POST — `donePending` is stamped pessimistically
 *  so a lost `done` stays owed), check the helper, stamp `last-hook-opencode`, POST, and only on a
 *  confirmed 2xx clear the done debt. The record's pid is the OPENCODE SERVER's (told in hello): the
 *  helper reaps the row within ~5 s of this process dying.
 *
 *  NOT delivered (refused, timed out, unsealable, or no bridge) → the phone never saw this frame, so the
 *  reducer must stop believing it did (ocForgetStatusFrame). */
async function send(ctx: OcContext, frame: OcFrame): Promise<void> {
  const { phase: _p, retryAt: _r, retryReason: _rr, outcome: _o, outcomeReason: _or, stopCode: _s, resetAt: _ra, bgAgents: _b, ...wire } = frame;
  const reply = await ctx.bridge.send(ctx.dir, wire, ocExtraFields(ctx, frame));
  if (!reply?.delivered) ocForgetStatusFrame(ctx.state, frame.sessionId);
}

const server = async (input: OpenCodePluginInput): Promise<OpenCodeHooks> => {
  try {
    const connected = await connect(input?.controls !== undefined ? { controls: input.controls } : {});
    if (!connected) return {}; // not paired (or no engine) — no-op in silence, the same contract as the hooks

    const directory = typeof input?.directory === "string" && input.directory.length > 0
      ? input.directory
      : typeof input?.worktree === "string" ? input.worktree : undefined;
    const ctx: OcContext = {
      bridge: connected.bridge,
      // The `event` hook is DIRECTORY-SCOPED by OpenCode itself, so one plugin instance only ever
      // sees one project's sessions: every frame names this one directory, and the bridge pins its
      // folder identity for every session this instance reports.
      ...(directory ? { dir: directory } : {}),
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
      // Nor is there a card for a form it cannot show or answer (an MCP server's, for one).
      if (!canReply || request.onComputer || (request.kind === "question" && input?.questionsOnComputer === true)
        || ctx.state.children.has(request.sessionID)) { void repaint(request.sessionID); return; }
      const requestId = crypto.randomUUID();
      holds.set(request.id, requestId);
      ocPromptHeld(ctx.state, request.id, true);
      void runOcApproval(request, {
        bridge: ctx.bridge,
        client: input?.client,
        serverUrl,
        ...(directory ? { cwd: directory } : {}),
        requestId,
        ...(ctx.controls && ctx.controls.length > 0 ? { cardExtra: { controls: ctx.controls } } : {}),
      }).catch((): OcApprovalResult => ({ answered: false, granted: false, delegated: false }) /* runOcApproval swallows everything; this is the belt */)
        .then(async ({ answered, granted, delegated, lost }) => {
          // The local no-hold escape hatch: report the session as blocked on the user and let OpenCode's
          // own dialog take it, exactly like the hooks' fire-and-forget delegate.
          if (delegated) {
            ocPromptHeld(ctx.state, request.id, false); // paused = no card, so the row is ours to paint
            await repaint(request.sessionID);
          }
          holds.delete(request.id);
          ocPromptHeld(ctx.state, request.id, false);
          if (answered) { // the hold re-sealed the record as working itself, true only if OpenCode took it
            if (lost) void repaint(request.sessionID);
            return;
          }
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
      void ctx.bridge.resolve(requestId);
    };

    // 2.x: a phone reply was delivered (or refused) — repaint the row so its receipt reaches the phone.
    // Whatever the registry says the row shows now (working / attention); an idle row gets the receipt
    // on the turn the reply itself starts, and a held card keeps the card (its next frame carries it).
    input?.onRepublish?.((sessionID) => void repaint(sessionID));
    input?.onBridge?.(ctx.bridge);

    /** NOM-214: on the shared 2.x server, close every row parked on a prompt with no window left to
     *  answer it. Decided inside the chain, at send time, like repaint. */
    const stopWatching = input?.watchClients === true
      ? ocWatchClients({
        count: serverClients,
        pending: () => ocUnattendedRoots(ctx.state).length > 0,
        close: () => void enqueue(async () => { for (const frame of ocCloseUnattended(ctx.state)) await send(ctx, frame); }),
      })
      : undefined;

    return {
      event: async ({ event }) => {
        try {
          ctx.bridge.revive(); // a bridge that died is started again, once per event (and by its own timer)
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
          // Every pending question/permission is auto-rejected by OpenCode's own service finalizer at
          // shutdown, and it publishes no event for that — so the cards have to be retired from here or
          // they outlive the server that could have answered them.
          for (const opencodeId of [...holds.keys()]) retire(opencodeId);
          const frames = ocEndFrames(ctx.state);
          await enqueue(async () => { for (const frame of frames) await send(ctx, frame); });
        } catch { /* teardown is best-effort; the watchdog's pid sweep is the backstop */ }
        ctx.bridge.release();
      },
    };
  } catch {
    return {}; // a broken init must never take the editor down with it
  }
};

/** The verified 2.x plugin context (v2.4.1 `@opencode/plugin` promise `Context`; `session.form` v2.6.7),
 *  structurally — the members this plugin touches. */
interface OpenCodeV2Context {
  location?: { directory?: unknown };
  session?: {
    get?: (input: { sessionID: string }) => Promise<unknown>;
    /** v2.x `SessionDomain.prompt` — admits a user message; `delivery:"steer"` reaches the model before
     *  its next call (and wakes an idle session); a repeated `id` is reconciled, never added twice. */
    prompt?: (input: { sessionID: string; text: string; delivery: "steer"; id: string }) => Promise<unknown>;
    /** v2.x `SessionDomain.interrupt` → `{interrupted}` (false = nothing was running). */
    interrupt?: (input: { sessionID: string }) => Promise<unknown>;
    /** v2.4.5 and newer: answer or dismiss a form. Rejects when it is already over. */
    form?: Partial<Pick<OcFormRoute, "reply" | "cancel">>;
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
    /** Open forms the phone may answer, by id: only this folder's, only those ocForm reads whole. */
    const forms = new Map<string, OcForm>();
    const form = ctx.session?.form;
    const formReply = form?.reply;
    const formCancel = form?.cancel;
    const formRoute: OcFormRoute | undefined = typeof formReply === "function" && typeof formCancel === "function"
      ? {
        reply: (i) => formReply.call(form, i),
        cancel: (i) => formCancel.call(form, i),
        take: (id) => { const open = forms.get(id); forms.delete(id); return open; },
      }
      : undefined;
    // What THIS OpenCode can honor from the phone — only what its context really exposes.
    const controls = [
      ...(typeof prompt === "function" ? ["reply"] : []),
      ...(typeof interrupt === "function" ? ["interrupt"] : []),
      ...(typeof reply === "function" ? ["denyNote"] : []),
    ];
    let republish: (sessionID: string) => void = () => {};
    let bridge: Bridge | undefined;
    const hooks = await server({
      directory,
      client: typeof reply === "function"
        ? ocV2Client((i) => reply.call(ctx.permission, i), (id) => sessions.get(id), formRoute)
        : undefined,
      questionsOnComputer: formRoute === undefined,
      watchClients: isSharedServer(),
      controls,
      onRepublish: (fn) => { republish = fn; },
      onBridge: (b) => { bridge = b; },
    });
    const onEvent = hooks.event;
    if (!onEvent || !bridge) return undefined; // not paired — no subscription, nothing to clean up
    const engine = bridge;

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
      engine.revive(); // a bridge that died is started again, once per event (and by its own timer)
      const scope = ocV2Scope(event, directory, known, foreign);
      if (scope === "theirs") return;
      const e = event as { type?: unknown; data?: { id?: unknown; requestID?: unknown; sessionID?: unknown; form?: { id?: unknown; sessionID?: unknown } } };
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
      } else if (e.type === "form.created" && typeof e.data?.form?.id === "string") {
        const open = ocForm(e.data.form);
        if (open) forms.set(e.data.form.id, open);
      } else if ((e.type === "form.replied" || e.type === "form.cancelled") && typeof e.data?.id === "string") {
        forms.delete(e.data.id); // answered on the computer: a phone answer still on its way finds nothing
      } else if (e.type === "session.deleted") {
        for (const [id, open] of forms) if (open.sessionID === e.data?.sessionID) forms.delete(id);
      }
      // NOT awaited, exactly like OpenCode 1.x's `void hook.event(...)`: the hook folds state
      // synchronously and orders its sends on its own chain, and a slow reader overflows the 2.x stream.
      for (const translated of ocV1Events(event)) void onEvent({ event: translated });
    };
    // Phone Reply / Interrupt: the helper leaves them on disk, the bridge announces this server's sessions
    // that have some, and this instance claims (`take`s) and acts on the ones in its own location (see
    // remote.ts). One at a time, in arrival order, like the 1 s pump they replace.
    let remoteChain: Promise<void> = Promise.resolve();
    const stopRemote = engine.subscribe((event) => ocRemoteEvent(event, {
      owns: (sessionID) => known.has(sessionID),
      ...(typeof prompt === "function" ? { prompt: (i: Parameters<typeof prompt>[0]) => prompt.call(ctx.session, i) } : {}),
      ...(typeof interrupt === "function" ? { interrupt: (i: Parameters<typeof interrupt>[0]) => interrupt.call(ctx.session, i) } : {}),
      published: (sessionID) => republish(sessionID),
      bridge: engine,
    }, (task) => { remoteChain = remoteChain.then(task).catch(() => { /* never into OpenCode */ }); }));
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
      forms.clear();
      await hooks.dispose?.();
    };
  } catch {
    return undefined; // a broken init must never take the editor down with it
  }
};

export default { id: "nomo", server, setup };
