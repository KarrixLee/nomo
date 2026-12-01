//! The LAN ops, run once an envelope has AUTHENTICATED (`lan-listener.ts` `handle`, the op branches;
//! TR-77..85), plus the two helper-side sinks they feed: the command channel (`acceptLanCommand`, TR-79)
//! and the answer echo (`acceptLanAnswer`, TR-81).
//!
//! Every op answers SEALED (the listener seals what [`dispatch`] returns); a payload that fails its
//! op's parser is the same opaque 400 every other rejection gets ([`Reject`]). An authenticated op this
//! build does not implement gets the sealed `{"ok":false,"err":"bad-op"}`, so a newer phone can tell "this
//! Mac is alive but older" from "unreachable"; only a holder of `K_lan` can ever see that answer.
//!
//! - `ping` → `{"ok":true}`, no side effects: proves the endpoint is this pairing's Mac.
//! - `command` → the still-sealed blob goes to the run loop's command channel (bounded 32, `try_send`,
//!   dropped when full like TypeScript's buffer); ALL command validation stays in the loop's drain, so a
//!   LAN command and its worker twin collapse on the SAME inner nonce. `{"ok":true}` without waiting.
//! - `answer` → stored FIRST in the shared answer store (so the loopback `answer-poll` and the in-process
//!   Codex relay already see it), first writer wins; a genuine store fires the echo; a duplicate is still
//!   `{"ok":true}` (the phone deliberately raced two channels).
//! - `answer-poll` (LOOPBACK ONLY) → `{"status":"pending"}` | `{"status":"answered","answerBlob"}`, the
//!   SAME shape as the worker's decision GET. An off-loopback caller gets `bad-op`: the op is invisible
//!   from the network.
//! - `frames` / `state` → the long-polled feeds (`lid` captured BEFORE the wait, so a teardown mid-hold
//!   still answers with the instance the phone was talking to).
//! - `read` → the unabridged pull; `not-found` is the ONE answer for every miss.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{mpsc, watch};

use crate::base::clock::Clock;
use crate::base::config::{PairingId, PcSecret};
use crate::base::json::to_js_json;
use crate::base::version::PluginVersion;
use crate::lan::answers::{AnswerStore, PutOutcome};
use crate::wire::relay::{Auth, RelayClient, decision_resolve_request};

use super::frames::{FrameClient, LanFrame, LanSessionState, PairingGen};
use super::listener::{LanAddress, LanTrace};
use super::wire::{
    AnswerError, LanEnvelope, LanOp, parse_answer, parse_command, parse_frames_request,
    parse_read_request, parse_request_id,
};

/// The worker echo's head start for the phone's own worker leg (`LAN_ANSWER_ECHO_DELAY_MS`, scaled by
/// `NOMO_TIME_SCALE`).
pub const LAN_ANSWER_ECHO_DELAY_MS: f64 = 5_000.0;
/// Budget for the echo POST (the watchdog's `POST_TIMEOUT_MS`).
const ECHO_POST_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a request got the opaque 400. The reason goes to the trace only, never the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    Method,
    Path,
    BodySize,
    Json,
    Shape,
    Unpaired,
    Decrypt,
    Envelope,
    Stale,
    Replay,
    /// The outer-nonce window is full of live nonces: refused rather than forget one (plan D82).
    ReplayFull,
    CommandPayload,
    AnswerRequestId,
    AnswerBlob,
    FramesPayload,
    StatePayload,
    ReadPayload,
    AnswerPollRequestId,
}

impl Reject {
    pub const fn as_str(self) -> &'static str {
        match self {
            Reject::Method => "method",
            Reject::Path => "path",
            Reject::BodySize => "body-size",
            Reject::Json => "json",
            Reject::Shape => "shape",
            Reject::Unpaired => "unpaired",
            Reject::Decrypt => "decrypt",
            Reject::Envelope => "envelope",
            Reject::Stale => "stale",
            Reject::Replay => "replay",
            Reject::ReplayFull => "replay-full",
            Reject::CommandPayload => "command-payload",
            Reject::AnswerRequestId => "answer-request-id",
            Reject::AnswerBlob => "answer-blob",
            Reject::FramesPayload => "frames-payload",
            Reject::StatePayload => "state-payload",
            Reject::ReadPayload => "read-payload",
            Reject::AnswerPollRequestId => "answer-poll-request-id",
        }
    }
}

/// One authenticated LAN `op:"command"`: the OUTER envelope nonce (the run loop stamps the command id
/// `lan:<nonce>`) and the untouched e2eKey-sealed command, byte-identical to what the worker piggybacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanCommand {
    pub nonce: String,
    pub blob: String,
}

/// The pairing credentials the answer echo authenticates with (the config the listener was last synced
/// with). Holds a copy of the PC secret in a zeroizing type; `Debug` never shows it.
#[derive(Debug)]
pub struct EchoAuth {
    pub url: String,
    pub pairing_id: PairingId,
    pub pc_secret: PcSecret,
}

/// What the ops need. Shared by every request task (`Arc`); nothing in it is mutated except through the
/// answer store's own handle and the channels.
#[derive(Debug)]
pub struct OpsContext {
    pub answers: AnswerStore,
    pub commands: mpsc::Sender<LanCommand>,
    pub frames: FrameClient,
    pub address: watch::Receiver<Option<LanAddress>>,
    pub auth: watch::Receiver<Option<Arc<EchoAuth>>>,
    pub relay: RelayClient,
    pub version: PluginVersion,
    pub echo_delay: Duration,
    pub clock: Clock,
    pub trace: LanTrace,
}

#[derive(Serialize)]
struct OkReply {
    ok: bool,
}

#[derive(Serialize)]
struct ErrReply {
    ok: bool,
    err: &'static str,
}

#[derive(Serialize)]
struct Poll<'a> {
    status: &'static str,
    #[serde(rename = "answerBlob", skip_serializing_if = "Option::is_none")]
    answer_blob: Option<&'a str>,
}

#[derive(Serialize)]
#[expect(clippy::struct_field_names, reason = "the wire's key is `frames`")]
struct Frames<'a> {
    ok: bool,
    seq: u64,
    lid: &'a str,
    frames: &'a [LanFrame],
}

#[derive(Serialize)]
struct States<'a> {
    ok: bool,
    seq: u64,
    lid: &'a str,
    at: i64,
    complete: bool,
    sessions: &'a [LanSessionState],
}

#[derive(Serialize)]
struct Read<'a> {
    ok: bool,
    content: &'a str,
    complete: bool,
    #[serde(rename = "requestId", skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
}

#[derive(Serialize)]
struct ResolveBody<'a> {
    #[serde(rename = "requestId")]
    request_id: &'a str,
}

fn json<T: Serialize>(value: &T) -> String {
    // Strings, bools and integers always serialise; the fallback keeps this total without a panic.
    to_js_json(value).unwrap_or_else(|_| String::from("{}"))
}

fn ok() -> String {
    json(&OkReply { ok: true })
}

fn bad_op() -> String {
    json(&ErrReply {
        ok: false,
        err: "bad-op",
    })
}

/// The pairing a request was authenticated under (the listener's key epoch): every store read it makes
/// is scoped to it, so a re-pair landing mid-request can never mix two pairings' data and keys.
#[derive(Debug)]
pub struct RequestScope {
    pub generation: PairingGen,
    pub pairing_id: PairingId,
}

/// Run one authenticated op; the sealed payload's JSON text, or the reason for the opaque 400.
/// `peer_is_loopback` is the `answer-poll` gate (the socket's peer address, checked by the listener).
///
/// # Errors
///
/// The [`Reject`] of a payload its op refuses.
pub async fn dispatch(
    ctx: &OpsContext,
    envelope: &LanEnvelope<'_>,
    peer_is_loopback: bool,
    scope: &RequestScope,
) -> Result<String, Reject> {
    let payload = envelope.payload;
    match envelope.op {
        LanOp::Ping => Ok(ok()),
        LanOp::Command => {
            let blob = parse_command(payload).ok_or(Reject::CommandPayload)?;
            // Full queue: dropped, like TypeScript's 32-entry buffer. The worker leg still delivers it.
            let _ = ctx.commands.try_send(LanCommand {
                nonce: envelope.nonce.clone().into_owned(),
                blob,
            });
            Ok(ok())
        }
        LanOp::Answer => {
            let answer = parse_answer(payload).map_err(|e| match e {
                AnswerError::RequestId => Reject::AnswerRequestId,
                AnswerError::Blob => Reject::AnswerBlob,
            })?;
            if ctx
                .answers
                .put(&answer.request_id, &answer.answer_blob, ctx.clock.now())
                == PutOutcome::Stored
            {
                spawn_echo(ctx, &answer.request_id);
            }
            Ok(ok()) // a duplicate is still ok: the phone deliberately raced two channels
        }
        LanOp::AnswerPoll if peer_is_loopback => {
            let request_id = parse_request_id(payload).ok_or(Reject::AnswerPollRequestId)?;
            let hit = ctx.answers.peek(&request_id, ctx.clock.now());
            Ok(json(&match &hit {
                Some(a) => Poll {
                    status: "answered",
                    answer_blob: Some(&a.answer_blob),
                },
                None => Poll {
                    status: "pending",
                    answer_blob: None,
                },
            }))
        }
        LanOp::Frames => {
            let request = parse_frames_request(payload).ok_or(Reject::FramesPayload)?;
            let lid = lid_of(ctx);
            let slice = ctx
                .frames
                .frames(scope.generation, request.since_seq, request.wait_ms)
                .await;
            // `ok:true` is load-bearing beside the data: the phone classifies EVERY reply on `payload.ok`,
            // and a data-bearing reply without it reads as "listener too old for this op".
            Ok(json(&Frames {
                ok: true,
                seq: slice.seq,
                lid: &lid,
                frames: &slice.frames,
            }))
        }
        LanOp::State => {
            // THE v2 FEED: same parser, same ceiling, byte-identical request shape on purpose. A NEW OP
            // because an old Mac answering `bad-op` is a fallback the phone already knows how to take.
            let request = parse_frames_request(payload).ok_or(Reject::StatePayload)?;
            let lid = lid_of(ctx);
            let slice = ctx
                .frames
                .states(scope.generation, request.since_seq, request.wait_ms)
                .await;
            Ok(json(&States {
                ok: true,
                seq: slice.seq,
                lid: &lid,
                at: slice.at,
                complete: slice.complete,
                sessions: &slice.sessions,
            }))
        }
        LanOp::Read => {
            let request = parse_read_request(payload).ok_or(Reject::ReadPayload)?;
            let hit = ctx
                .frames
                .read_full(&scope.pairing_id, request.session_id, request.what)
                .await;
            Ok(match &hit {
                Some(r) => json(&Read {
                    ok: true,
                    content: &r.content,
                    complete: r.complete,
                    request_id: r.request_id.as_deref(),
                }),
                None => json(&ErrReply {
                    ok: false,
                    err: "not-found",
                }),
            })
        }
        // `answer-poll` off loopback lands here too: byte-identical to any unknown op.
        LanOp::AnswerPoll | LanOp::Unknown => Ok(bad_op()),
    }
}

/// The payload half of [`dispatch`] with no side effects: whether this op's payload parser accepts it
/// (the `lan_request` / `lan_ops` fuzz targets drive every parser through it).
///
/// # Errors
///
/// The [`Reject`] [`dispatch`] would answer.
pub fn check_payload(op: LanOp, payload: &serde_json::value::RawValue) -> Result<(), Reject> {
    match op {
        LanOp::Ping | LanOp::Unknown => Ok(()),
        LanOp::Command => parse_command(payload)
            .map(drop)
            .ok_or(Reject::CommandPayload),
        LanOp::Answer => parse_answer(payload).map(drop).map_err(|e| match e {
            AnswerError::RequestId => Reject::AnswerRequestId,
            AnswerError::Blob => Reject::AnswerBlob,
        }),
        LanOp::AnswerPoll => parse_request_id(payload)
            .map(drop)
            .ok_or(Reject::AnswerPollRequestId),
        LanOp::Frames => parse_frames_request(payload)
            .map(drop)
            .ok_or(Reject::FramesPayload),
        LanOp::State => parse_frames_request(payload)
            .map(drop)
            .ok_or(Reject::StatePayload),
        LanOp::Read => parse_read_request(payload)
            .map(drop)
            .ok_or(Reject::ReadPayload),
    }
}

fn lid_of(ctx: &OpsContext) -> String {
    ctx.address
        .borrow()
        .as_ref()
        .map_or_else(String::new, |a| a.lid.clone())
}

/// THE SPLIT-BRAIN BACKSTOP (`acceptLanAnswer`). The phone dispatches its answer down both legs; if its
/// worker leg failed while the LAN leg succeeded, the worker still holds a `pending` decision and the
/// island keeps live Allow/Deny buttons for an answered prompt. Echoing the blob-free
/// `/v1/cc/decision/resolve` retires it.
///
/// - OFF THE REQUEST PATH: a detached task; the phone's sealed `{"ok":true}` never waits for it.
/// - NEVER A GONE STRIKE: a 404/410 here means "already gone", the NORMAL case when the phone's own leg
///   won; this path never touches the gone-strike ladder.
/// - AND IT MUST LOSE THE RACE IT WAS NEVER MEANT TO ENTER (fixed 2026-08-05): on a real LAN this machine
///   is one hop away and Cloudflare a round trip, so an immediate echo landed FIRST on essentially every
///   answer and stamped the record `superseded` before the phone's own answer made it `answered` (the
///   phone's leg came back 409 and the row read "Replaced by a newer request" for the user's OWN tap).
///   Waiting [`LAN_ANSWER_ECHO_DELAY_MS`] first costs nothing: a resolve on an already-`answered` record is
///   a documented no-op.
fn spawn_echo(ctx: &OpsContext, request_id: &str) {
    let Some(auth) = ctx.auth.borrow().clone() else {
        return;
    };
    let request = decision_resolve_request(
        &auth.url,
        Auth {
            pairing_id: &auth.pairing_id,
            pc_secret: &auth.pc_secret,
        },
        &ctx.version,
        json(&ResolveBody { request_id }),
        ECHO_POST_TIMEOUT,
    );
    // `RelayClient` is a handle on one shared connection pool; this clone is a reference-count bump.
    let relay = ctx.relay.clone();
    let delay = ctx.echo_delay;
    // Moved into the detached task with the request id: a path and a clock (`LanTrace` is cheap to clone).
    let trace = ctx.trace.clone();
    let request_id = request_id.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        // Fail open as ever (the worker's own ~30 s poll-liveness sweep expires the record), but an echo
        // that got NO RESPONSE is traced (plan D40): TypeScript's `resolveOnRelay` swallowed every error, so
        // its `echo-failed` line could never fire. Any HTTP answer, 404/410 included ("already gone", the
        // normal case when the phone's own leg won), is a response and writes nothing.
        if relay.send(&request).await.is_err() {
            trace.write(&EchoFailed {
                event: "lan",
                result: "echo-failed",
                request_id: &request_id,
            });
        }
    });
}

/// `{event:"lan",result:"echo-failed",requestId}` (plan D40): the answer echo got no response.
#[derive(Serialize)]
struct EchoFailed<'a> {
    event: &'static str,
    result: &'static str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
}
