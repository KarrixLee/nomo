/** OpenCode 2.x remote control — the phone's Reply and Interrupt, delivered INSIDE OpenCode (2.5.3).
 *
 *  The phone's commands reach this Mac at the helper (relay responses + the LAN listener), which
 *  authenticates them and leaves them on disk the way it does for every agent:
 *
 *    Reply      `<session>.<mid>.agy-inbox` + receipt `<session>.<mid>.agy-reply`
 *    Interrupt  `<session>.oc-interrupt` = {"at": <epoch ms>}
 *
 *  The bridge (the engine half, plan 3.9) watches those files for this server's sessions and announces
 *  each session with something waiting (`pending`). The instance that owns the session claims it with
 *  `take`, and only then does the bridge consume the files (the interrupt flag first, so nothing re-fires;
 *  a stale interrupt is dropped there) and hand them over. An announcement no instance claims leaves the
 *  files on disk (NOM-258). Only THIS process can act on them: it holds the 2.x context, whose
 *  `session.prompt` / `session.interrupt` are exactly the two calls needed. This module is that last step.
 *
 *  ONLY ON 2.x: the 1.x entry has no such context, and the phone offers the controls only where a frame
 *  carried `controls` (see the contract doc). Never throws into OpenCode.
 */

import type { Bridge, BridgeEvent } from "./bridge";

export interface OcRemoteDeps {
  /** Is this OpenCode session this plugin instance's (its location)? */
  owns: (sessionID: string) => boolean;
  /** `ctx.session.prompt`, or undefined when this OpenCode has none (every message is refused). */
  prompt?: (input: { sessionID: string; text: string; delivery: "steer"; id: string }) => Promise<unknown>;
  /** `ctx.session.interrupt`, or undefined (the bridge then never hands an interrupt over). */
  interrupt?: (input: { sessionID: string }) => Promise<unknown>;
  /** A session's reply receipts changed — repaint its row so the phone sees them. */
  published: (sessionID: string) => void;
  bridge: Pick<Bridge, "take" | "receipt" | "trace">;
}

/** OpenCode's own message id for a phone message: deterministic, so a retried delivery of the same mid
 *  is admitted once (OpenCode reconciles a repeated id instead of adding a second message). Must start
 *  with `msg_` (schema/session-message.ts); history is ordered by `seq`, not by id. */
export const ocMessageId = (mid: string): string => `msg_nomo_${mid}`;

/** Claim one `pending` session if this instance owns it: `take` what waits (only now does it leave the
 *  disk — THE CLAIM RULE, proto.rs), then act on it, the interrupt first. Returns whether it was ours. */
export function ocRemoteEvent(event: BridgeEvent, d: OcRemoteDeps, run: (task: () => Promise<void>) => void): boolean {
  if (event.type !== "pending" || !d.owns(event.sessionId)) return false;
  const sessionID = event.sessionId;
  run(async () => {
    const taken = await d.bridge.take(sessionID);
    if (!taken) return; // no bridge, or a take that found nothing to answer: the files stay for the next tick
    if (taken.interrupt) await interruptSession(sessionID, d);
    for (const { mid, text } of taken.replies) await deliverReply(sessionID, mid, text, d);
  });
  return true;
}

async function interruptSession(sessionID: string, d: OcRemoteDeps): Promise<void> {
  if (!d.interrupt) { d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: "unsupported" }); return; }
  try {
    const out = await d.interrupt({ sessionID }) as { interrupted?: unknown } | undefined;
    d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: out?.interrupted === true ? "interrupted" : "not-running" });
  } catch (e) {
    d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: "failed", error: (e as { name?: string })?.name ?? "Error" });
  }
}

async function deliverReply(sessionID: string, mid: string, text: string, d: OcRemoteDeps): Promise<void> {
  let receipt: "d" | "x" = "x";
  if (d.prompt) {
    try {
      // `steer`: before the agent's next model call even mid-turn; on an idle session it starts one.
      await d.prompt({ sessionID, text, delivery: "steer", id: ocMessageId(mid) });
      receipt = "d";
    } catch (e) {
      // A conflict on OUR deterministic id means this very message was admitted already.
      const name = String((e as { name?: unknown; _tag?: unknown })?._tag ?? (e as { name?: unknown })?.name ?? "");
      if (/Conflict/.test(name)) receipt = "d";
      d.bridge.trace({ event: "reply", sessionId: sessionID, agent: "opencode", result: receipt === "d" ? "duplicate" : "failed", error: name || "Error" });
    }
  }
  await d.bridge.receipt(sessionID, mid, receipt);
  if (receipt === "d") d.bridge.trace({ event: "reply", sessionId: sessionID, agent: "opencode", result: "delivered", mid });
  d.published(sessionID);
}
