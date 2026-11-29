// codex-notify — a BACKSTOP that turns Codex CLI's `notify` channel into a "done" push, so a turn
// still reaches the phone even when the lifecycle hooks fail to fire (upstream openai/codex#16430,
// #30835). `notify` is a separate, stable, fire-and-forget channel: Codex runs the configured program
// with ONE trailing JSON argument on turn completion — NOT stdin — so this entry reads its payload
// from the LAST argv, unlike codex-status.ts (which reads a hook JSON from stdin).
//
// Verified payload (codex-cli 0.142.5 binary strings, legacy_notify path):
//   {"type":"agent-turn-complete","thread-id":…,"turn-id":…,"cwd":…,"client":…,
//    "input-messages":[…],"last-assistant-message":…}
// We act ONLY on agent-turn-complete, map `thread-id` → session_id, and synthesize a Stop-equivalent
// through the SAME shared pipeline the hooks use (buildEnvelope → trackSession → POST). It reuses the
// exported pieces of hook.ts + the codex adapter rather than runHook (which reads stdin).
//
// DEDUPE: if the session record already shows a sent Stop (sentDone), or Stop delegated an incomplete
// Plan completion to the watchdog, the hooks ARE working for this turn — exit silently, never race
// their decision. With NO record (hooks never fired at all), send a best-effort completion anyway.
// Contract, like the hooks: NOTHING on stdout, exit 0 always, 2-second net ceiling.
//
// PORTABILITY: bun AND node >= 18 — no `Bun.*` APIs; build.ts bundles this to dist/codex-notify.mjs,
// invoked via `plugin/scripts/hook-shim.sh codex-notify` (which also chains any pre-existing notify
// program). The shim — not a path inside the version-pinned plugin root — is what config.toml's
// `notify` names, because that file is written once at pairing and never rewritten; see core/notify-wire.

import { hostname } from "../core/test-seams"; // os.hostname(), or NOMO_TEST_HOSTNAME (test seam)
import { cleanPromptTitle, codexAdapter } from "../core/adapter";
import { buildEnvelope, markDoneDelivered, sessionOrigin, trackSession } from "../core/hook";
import { atomicWrite, ensureWatchdog, folderIdentity, formatPlanPickerDebug, fullTextForRecord, isFreeMode, LAST_SEND_PATH, loadConfig, localApprovalsState, applyTierFromResponse, pidCommand, PLUGIN_VERSION, readRecord, tracePlanPickerDecision } from "../core/shared";

/** Map the notify JSON onto the runHook/planOp Stop-hook input shape. Null for any payload that isn't
 *  an agent-turn-complete carrying a non-empty thread-id (the only kind we back-stop) or isn't JSON. */
export function synthStopInput(raw: string): Record<string, unknown> | null {
  let parsed: unknown;
  try { parsed = JSON.parse(raw); } catch { return null; }
  if (typeof parsed !== "object" || parsed === null) return null;
  const p = parsed as Record<string, unknown>;
  if (p.type !== "agent-turn-complete") return null;
  const threadId = typeof p["thread-id"] === "string" ? p["thread-id"] : "";
  if (threadId.length === 0) return null;
  return {
    session_id: threadId,
    hook_event_name: "Stop",
    cwd: typeof p.cwd === "string" ? p.cwd : "",
    turn_id: typeof p["turn-id"] === "string" ? p["turn-id"] : "",
    last_assistant_message: typeof p["last-assistant-message"] === "string" ? p["last-assistant-message"] : "",
    "input-messages": Array.isArray(p["input-messages"]) ? p["input-messages"] : [],
  };
}

/** FALLBACK title (used when the session_index thread_name isn't written yet): the first usable user
 *  input-message, cleaned exactly like the transcript first-prompt path. Skips empty / command-UI
 *  (`<…>`) / skill-plugin (`[$…`, `[@…`) artifacts. Undefined when nothing usable — the blob then
 *  shows just the cwd-basename label. */
export function notifyFallbackTitle(inputMessages: unknown): string | undefined {
  if (!Array.isArray(inputMessages)) return undefined;
  for (const m of inputMessages) {
    if (typeof m !== "string") continue;
    const cleaned = m.replace(/\s+/g, " ").trim();
    if (!cleaned || cleaned.startsWith("<") || /^\[[$@]/.test(cleaned)) continue;
    return cleanPromptTitle(cleaned);
  }
  return undefined;
}

/** Default deferral before the notify backstop sends its `done`: long enough for a concurrently-firing
 *  Stop hook (which reads the transcript + encrypts before it writes sentDone) to win the race and set
 *  sentDone, so on a HEALTHY machine the hook — not notify — delivers the done and we never double-send.
 *  Overridable via NOMO_NOTIFY_DEFER_MS (tests shrink it to 0, or set a window they can write into). */
const DEFAULT_NOTIFY_DEFER_MS = 3000;

/** The deferral window: the env override when a valid non-negative number, else the default. */
function notifyDeferMs(): number {
  const env = process.env.NOMO_NOTIFY_DEFER_MS;
  if (env !== undefined) {
    const n = Number(env);
    if (Number.isFinite(n) && n >= 0) return n;
  }
  return DEFAULT_NOTIFY_DEFER_MS;
}

/// The backstop body. Inert when unpaired. Reads the session record for the dedupe gate + the cached
/// start/turn anchors (notify carries no transcript path, so those can only come from a record an
/// earlier hook wrote); with no record it still sends a best-effort done. Same POST + trackSession +
/// ensureWatchdog tail as runHook, so a backstop-delivered done behaves identically downstream. The
/// `deferMs`/`sleep` params are injectable so tests can drive the race deterministically without a
/// real 3-second wait (the entry below leaves them defaulted).
export async function runNotify(raw: string, deferMs = notifyDeferMs(), sleep: (ms: number) => Promise<void> = (ms) => new Promise((r) => setTimeout(r, ms))): Promise<void> {
  try {
    const config = await loadConfig();
    if (!config) return; // never paired → fully inert, like the hooks
    const input = synthStopInput(raw);
    if (!input) return;
    const sessionId = input.session_id as string;
    // The notify payload's turn-id (synthStopInput maps `turn-id` → turn_id). Undefined when absent —
    // the stale-turn guards below are then inert (they only bail on a DIFFERING known turn).
    const payloadTurnId = typeof input.turn_id === "string" && input.turn_id.length > 0 ? input.turn_id : undefined;

    // STALE-TURN GUARD: a delayed notify from an old turn must never clobber a newer turn. If the
    // record is already bound to a DIFFERENT turn (the next UserPromptSubmit re-stamped turnId and
    // reset sentDone), this notify belongs to a turn that's over — bail silently.
    let record = await readRecord(sessionId);
    if (record?.turnId && payloadTurnId && record.turnId !== payloadTurnId) return;

    // DEDUPE: a record showing a sent Stop means the hooks already delivered this turn's done — the
    // backstop must not double-send. (sentDone is set only by an op:done and cleared by the next
    // start/update, so it's true iff the last POSTed event for this session was a done.)
    if (record?.sentDone === true || record?.planPickerVerificationPending === true) return;

    // DEFERRAL BACKSTOP: on a healthy machine the Stop hook fires concurrently and writes sentDone LATE
    // (after transcript reads + encryption), so notify would otherwise win the race and double-send.
    // Wait, then re-read: if the Stop hook won (sentDone now true) OR the turn advanced (turnId changed)
    // while we waited, bail. Otherwise proceed — including the never-had-a-record case, the true
    // hooks-are-dead backstop this whole entry exists for.
    if (deferMs > 0) {
      await sleep(deferMs);
      const after = await readRecord(sessionId);
      if (after?.sentDone === true || after?.planPickerVerificationPending === true) return;
      if (after?.turnId && payloadTurnId && after.turnId !== payloadTurnId) return; // turn advanced under us
      // Keep the freshest same-turn anchors/pid/transcript. In particular, a concurrently-firing Stop
      // may have created the first record as a Plan-picker attention update (sentDone stays false).
      if (after) record = after;
    }

    const machine = config.machineName ?? hostname().replace(/\.local$/, "");
    // Title: the codex adapter's resolver (notify carries no transcript, so with prefix "" and a Stop
    // input this reduces to the PRIMARY session_index thread_name lookup — same as the hook path) →
    // first user input-message → (nothing; the blob's cwd-basename label carries the session).
    const title = (await codexAdapter.title({ sessionId, prefix: "", input })) ?? notifyFallbackTitle(input["input-messages"]);

    // Thread the cached start/turn anchors from the record (an earlier hook parsed them); notify has no
    // transcript to re-derive them, so with no record they're simply omitted and the widget falls back.
    const startedAt = typeof record?.sessionStartedAt === "number" && Number.isFinite(record.sessionStartedAt)
      ? record.sessionStartedAt : undefined;
    const turnStartedAt = typeof record?.turnStartedAt === "number" && Number.isFinite(record.turnStartedAt)
      ? record.turnStartedAt : undefined;
    // The cached model id (an earlier hook resolved it, v0.8.5). The notify payload carries no model
    // field, so like the anchors it's threaded from the record — omitted when there is none.
    const model = typeof record?.model === "string" && record.model.length > 0 ? record.model : undefined;

    const now = Date.now();
    // The model turn is complete, but Codex's TUI may now be blocked on its hookless Plan picker.
    // Ask the adapter before emitting done. A prior hook record supplies the stable TUI pid + exact
    // rollout; with no record this remains best-effort through the notify process's pid locator.
    const sessionPid = typeof record?.pid === "number" && Number.isFinite(record.pid) ? record.pid : process.ppid;
    const transcriptPath = typeof record?.transcript === "string" ? record.transcript : "";
    // EVIDENCE, never bare state: `state` alone decides needsAttention-vs-done, but only the evidence
    // carries the picker's `plan` text, and that is what becomes the phone's pull-the-full-plan
    // affordance below. This used to fall back to `completedTurnWaitState?.()` when the richer probe
    // "was missing" — a branch that can never run (this is the codex adapter, which implements both)
    // and that silently dropped `proposedPlan` if it ever did.
    const evidence = await codexAdapter.completedTurnWaitEvidence({ pid: sessionPid, transcriptPath });
    const wait = evidence.state;
    const pendingPlanPicker = wait === "pending";
    const planPickerVerificationPending = wait === "incomplete";
    const plan = pendingPlanPicker
      ? { op: "update" as const, prio: 1 as const, status: "needsAttention" as const }
      : planPickerVerificationPending
        ? { op: "update" as const, prio: 0 as const, status: "working" as const }
      : { op: "done" as const, prio: 0 as const, status: "done" as const };
    const attentionKind = pendingPlanPicker ? "userInput" as const : undefined;
    const dbg = formatPlanPickerDebug({
      event: "notify",
      classifier: wait ?? "unknown",
      marker: pendingPlanPicker ? "p" : planPickerVerificationPending ? "v" : "0",
      ttl: pendingPlanPicker || planPickerVerificationPending ? "0m" : "-",
      by: "n",
    });
    // The UNABRIDGED plan for the LAN `read` op (NOM-44 phase 4) — kept only when the blob's fitted
    // `plan` key differs from the whole thing. Same tee the hook path uses, so both producers of a
    // picker frame leave the phone the same pull-the-full-plan affordance.
    const proposedPlan = pendingPlanPicker ? evidence.plan : undefined;
    let planFull: string | undefined;
    // The session's folder identity, pinned EXACTLY as runHook pins it: the record's existing pin wins
    // over the notify payload's cwd (a mid-session `cd` must not rename the phone row or move it to
    // another folder card), and only a session with no record yet derives from the event's cwd. It is
    // ONE call because label/folderKey/cwd/gitDir travel together or not at all (see folderIdentity) —
    // deriving the label inline here instead handed trackSession a BARE STRING, which rebuilds the
    // record with no folderKey/cwd/gitDir at all, so every notify erased the pin the Codex status hook
    // had just written (and the sealed blob lost both `folderKey` and `branch` with it). The no-cwd,
    // no-record fallback is unchanged: folderIdentity yields the same literal "session" label.
    const folder = folderIdentity(input.cwd, record);
    const envelope = await buildEnvelope(input, machine, now, title, config.e2eKey, false, "codex", startedAt, turnStartedAt, folder, model, plan, attentionKind,
      proposedPlan, dbg, (plaintext) => { planFull = fullTextForRecord(proposedPlan, plaintext.plan); });
    if (!envelope) return;

    await trackSession(sessionId, plan.op, plan.prio, plan.status, envelope.blob as string | undefined, machine, folder,
      transcriptPath, "codex", startedAt, turnStartedAt, payloadTurnId,
      title ?? record?.title, config.pairingId, model, pendingPlanPicker, sessionPid,
      record?.origin ?? sessionOrigin(input, sessionPid, pidCommand(sessionPid)),
      planPickerVerificationPending, dbg,
      // Same discriminator the envelope above carries, cached on the record for the LAN frames feed.
      attentionKind,
      // The unabridged plan for the LAN `read` op — undefined unless the blob's copy was truncated.
      planFull);
    const clearedPickerMarker = !pendingPlanPicker && !planPickerVerificationPending
      && (record?.pendingPlanPicker === true || record?.planPickerSettled === true);
    tracePlanPickerDecision(sessionId, {
      source: "notify",
      classifier: wait ?? "unknown",
      marker: pendingPlanPicker ? "set-pending" : planPickerVerificationPending ? "set-verification" : clearedPickerMarker ? "cleared" : "none",
      ...(plan.op === "done" ? { doneBy: "notify" as const } : {}),
    });
    ensureWatchdog();

    // Free pairing (2.5.0): tracked locally above, never POSTed; nothing is owed, so a done settles here.
    if (await isFreeMode()) {
      if (plan.op === "done") await markDoneDelivered(sessionId);
      return;
    }

    const res = await fetch(`${config.url}/v1/cc/event`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "x-cc-pairing": config.pairingId,
        "x-cc-auth": config.pcSecret,
        "x-cc-version": PLUGIN_VERSION,
        // This computer's local remote-approvals pause (`$nomo-approvals off`) — same plaintext
        // report every /cc/event POSTer sends; the worker literal-matches "on"/"off".
        "x-cc-approvals": await localApprovalsState(),
      },
      body: JSON.stringify(envelope),
      signal: AbortSignal.timeout(2000),
    });
    // Same write-before-POST ordering as runHook, so the same ack discipline applies: trackSession above
    // stamped a done record donePending, and only a confirmed 2xx clears it. A failed backstop done is
    // then re-POSTed by the watchdog's correctPendingDone instead of silently claiming it landed.
    await applyTierFromResponse(res);
    if (res.ok) {
      await atomicWrite(LAST_SEND_PATH, String(now));
      if (plan.op === "done") await markDoneDelivered(sessionId);
    }
  } catch {
    // Silence is the contract — a notify backstop must never surface into a Codex session.
  }
}

// import.meta.main is true under bun and node >= 24 when this file is the entry; build.ts rewrites it
// for older nodes. The notify payload is the LAST argv (codex appends exactly one JSON arg).
if (import.meta.main) {
  await runNotify(process.argv[process.argv.length - 1] ?? "");
  process.exit(0);
}
