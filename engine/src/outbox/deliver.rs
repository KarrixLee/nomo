//! The hook's hand-over of one sealed frame (`outbox.ts` `sendHookFrame`) and the ONE copy of the upload
//! bookkeeping shared by the hook's direct path (2 s) and the courier (5 s) (`deliverHookFrame`,
//! `traceSendFailure`, `hookEventHeaders`).
//!
//! THE HEADER RULE: a courier upload is a HOOK event relayed late, never a helper one, so it sends exactly
//! the hook's headers and never `x-cc-role` (the worker treats `watchdog` as bookkeeping: old `lastTs`,
//! no done over an open card, phone commands handed over). [`Role::Hook`] is the only role used here.
//!
//! The bookkeeping is split in two so the async courier (M6) shares it: [`settle_free`] before a request,
//! [`settle_delivery`] after one. [`deliver_hook_frame`] composes them around a blocking request.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::frame::{NewFrame, OUTBOX_FRAME_VERSION, write_outbox_frame};
use super::route::{
    FallbackReason, note_fallback, outbox_dir_problem, outbox_route, session_frame_files,
};
use crate::base::clock::Clock;
use crate::base::config::Config;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::seams::Seams;
use crate::base::tier::{self, GONE_STRIKE_LIMIT};
use crate::base::trace::TraceFile;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::helper::ownership::{self, HelperStatus};
use crate::session::SessionId;
use crate::session::record::{mark_done_delivered_at, mark_update_pending_at};
use crate::wire::envelope::{Op, Prio};
use crate::wire::relay::{self, Auth, RelayError, Response, Role};

/// A direct upload: the agent waits on it, so it stays short.
pub const HOOK_POST_TIMEOUT: Duration = relay::HOOK_POST_TIMEOUT;
/// One courier upload: nobody waits; 17.7% of real uploads on a slow network took over 2 s, all < 5 s.
pub const COURIER_POST_TIMEOUT: Duration = Duration::from_millis(5000);

/// What one delivery attempt came to (`DeliverOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliverOutcome {
    /// 2xx.
    Delivered,
    /// A free pairing: nothing sent, a done settled.
    Free,
    /// No usable answer (no response, or a non-2xx that is not "gone").
    Failed,
    /// One 404/410 strike.
    Gone,
    /// The strike limit was reached and THIS pairing's local config was removed.
    Teardown,
}

impl DeliverOutcome {
    /// Did the frame reach the relay, or is nothing owed (`delivered` or `free`)?
    pub const fn settled(self) -> bool {
        matches!(self, DeliverOutcome::Delivered | DeliverOutcome::Free)
    }
}

/// Why no response came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostError {
    Timeout,
    Network,
}

impl PostError {
    pub const fn as_str(self) -> &'static str {
        match self {
            PostError::Timeout => "timeout",
            PostError::Network => "network",
        }
    }

    /// The request's failure as the trace names it (`TimeoutError` → timeout, anything else → network).
    pub const fn from_relay(e: &RelayError) -> Self {
        match e {
            RelayError::Timeout => PostError::Timeout,
            RelayError::Setup | RelayError::Transport | RelayError::BodyTooLarge => {
                PostError::Network
            }
        }
    }
}

/// The full answer (`DeliverResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliverResult {
    pub outcome: DeliverOutcome,
    pub status: Option<u16>,
    pub error: Option<PostError>,
    pub ms: u64,
    /// A failure worth trying again later: no response, 409 (still pending on one relay location), 429,
    /// or 5xx. A start/update becomes `updatePending` on exactly these; the courier keeps a failed `end`.
    pub retryable: bool,
}

/// Who uploaded (`by` in the trace).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poster {
    Hook,
    Courier,
}

impl Poster {
    pub const fn as_str(self) -> &'static str {
        match self {
            Poster::Hook => "hook",
            Poster::Courier => "courier",
        }
    }
}

/// What the bookkeeping needs to know about one frame (`HookFrame`).
#[derive(Debug, Clone, Copy)]
pub struct FrameRef<'a> {
    pub session_id: &'a str,
    pub op: Op,
    /// The envelope's sealed blob: the key the record bookkeeping binds to.
    pub blob: Option<&'a str>,
    /// The agent's wire literal and the hook event, for the trace.
    pub agent: &'a str,
    pub event: &'a str,
    /// The sealing hook's version (`x-cc-version`).
    pub version: &'a PluginVersion,
    /// The envelope's exact JSON text.
    pub body_json: &'a str,
}

/// How one delivery runs.
#[derive(Debug, Clone, Copy)]
pub struct DeliverOpts {
    pub timeout: Duration,
    pub by: Poster,
    pub queued_ms: Option<u64>,
    /// Print the "pairing gone" line on a teardown: only the Claude/Codex hook's own upload (the courier
    /// has no terminal; Cursor/Devin/Antigravity hooks promise silent stdio).
    pub stderr: bool,
}

/// The pairing and process facts every delivery reads.
#[derive(Debug, Clone, Copy)]
pub struct DeliverCtx<'a> {
    pub paths: &'a StatePaths,
    pub config: &'a Config,
    pub clock: Clock,
    pub trace: &'a TraceFile,
}

/// `retryableStatus`: 409, 429 or 5xx.
pub const fn retryable_status(status: u16) -> bool {
    status == 409 || status == 429 || status >= 500
}

/// The `post-failed` trace line (`{event, sessionId, agent, hook_event_name, op, by, queuedMs?, …}`).
#[derive(Serialize)]
struct PostFailed<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'a str,
    hook_event_name: &'a str,
    op: &'static str,
    by: &'static str,
    #[serde(rename = "queuedMs", skip_serializing_if = "Option::is_none")]
    queued_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

/// `traceSendFailure`: one `post-failed` line per failure STREAK (failures since the last delivered hook
/// frame), not per event: the streak opens when `last-send-fail` is absent or older than `last-send`,
/// which the success path already writes. Returns whether it traced.
fn trace_send_failure(
    paths: &StatePaths,
    line: &PostFailed<'_>,
    clock: Clock,
    trace: &TraceFile,
) -> bool {
    let stamp = |path: &std::path::Path| -> f64 {
        fsx::read_limited(path, 64)
            .ok()
            .and_then(|t| crate::base::jsstr::js_parse_int(crate::base::jsstr::js_trim(&t)))
            .filter(|n| *n != 0.0 && n.is_finite())
            .unwrap_or(0.0)
    };
    let streak_start = stamp(&paths.send_fail());
    if streak_start > 0.0 && streak_start > stamp(&paths.last_send()) {
        return false;
    }
    let now = clock.now();
    if fsx::atomic_write(&paths.send_fail(), now.0.to_string().as_bytes(), None).is_err() {
        return false;
    }
    trace.write(now, line);
    true
}

/// Before a request: a free pairing sends nothing (a frame written just before the flip is treated as
/// delivered), and a done is settled on the spot. `None`: go ahead and send.
pub fn settle_free(ctx: &DeliverCtx<'_>, frame: &FrameRef<'_>) -> Option<DeliverResult> {
    let paths = ctx.paths;
    if !tier::is_free_mode(paths, ctx.clock.now()) {
        return None;
    }
    if frame.op == Op::Done
        && let Some(id) = SessionId::parse(frame.session_id)
    {
        let _ = mark_done_delivered_at(&paths.sessions_dir(), &id, frame.blob);
    }
    Some(DeliverResult {
        outcome: DeliverOutcome::Free,
        status: None,
        error: None,
        ms: 0,
        retryable: false,
    })
}

/// After a request (`deliverHookFrame`'s bookkeeping):
/// - no response → `updatePending` for a start/update, one `post-failed` line per streak;
/// - every response → the tier marker (a not-Pro 403 marks free mode, a 2xx clears it);
/// - 2xx → `last-send`, gone strikes reset, and for a done `markDoneDeliveredAt` — still THE ONLY place
///   a hook done is confirmed;
/// - 404/410 → one strike for the pairing the frame was sent with; at the limit, THIS pairing's config is
///   torn down (a pairing re-made in between survives, and the frame is just gone);
/// - anything else → gone strikes reset; a retryable failure of a start/update marks `updatePending`.
pub fn settle_delivery(
    ctx: &DeliverCtx<'_>,
    frame: &FrameRef<'_>,
    opts: &DeliverOpts,
    result: Result<Response, RelayError>,
    ms: u64,
) -> DeliverResult {
    let DeliverCtx {
        paths,
        config,
        clock,
        trace,
    } = *ctx;
    let session = SessionId::parse(frame.session_id);
    let sessions_dir = paths.sessions_dir();
    let owes_update = frame.op != Op::Done && frame.op != Op::End;
    let mark_update_pending = || {
        if owes_update && let Some(id) = &session {
            let _ = mark_update_pending_at(&sessions_dir, id, frame.blob);
        }
    };
    let line = |status: Option<u16>, error: Option<PostError>| PostFailed {
        event: "post-failed",
        session_id: frame.session_id,
        agent: frame.agent,
        hook_event_name: frame.event,
        op: frame.op.as_str(),
        by: opts.by.as_str(),
        queued_ms: opts.queued_ms,
        status,
        ms,
        error: error.map(PostError::as_str),
    };
    let response = match result {
        Ok(response) => response,
        Err(e) => {
            // The POST never got an answer (the budget, DNS, offline). A done already carries its own
            // `donePending` debt and an end has no record; anything else would simply be LOST.
            let error = PostError::from_relay(&e);
            mark_update_pending();
            trace_send_failure(paths, &line(None, Some(error)), clock, trace);
            return DeliverResult {
                outcome: DeliverOutcome::Failed,
                status: None,
                error: Some(error),
                ms,
                retryable: true,
            };
        }
    };
    let status = response.status;
    let ok = (200..300).contains(&status);
    if !ok {
        trace_send_failure(paths, &line(Some(status), None), clock, trace);
    }
    let signal = tier::tier_signal(status, || Some(response.body_text().into_owned()));
    tier::apply_tier(paths, signal, clock.now());
    let result = |outcome, retryable| DeliverResult {
        outcome,
        status: Some(status),
        error: None,
        ms,
        retryable,
    };
    if ok {
        let _ = fsx::atomic_write(
            &paths.last_send(),
            clock.now().0.to_string().as_bytes(),
            None,
        );
        tier::reset_gone_strikes(paths);
        if frame.op == Op::Done
            && let Some(id) = &session
        {
            let _ = mark_done_delivered_at(&sessions_dir, id, frame.blob);
        }
        return result(DeliverOutcome::Delivered, false);
    }
    if status == 404 || status == 410 {
        // Gone server-side (404 deleted, 410 dormant-GC'd). One gone can be a transient or racing delete,
        // so GONE_STRIKE_LIMIT consecutive ones are needed; the helper counts against the same streak.
        let strikes = tier::record_gone_strike(paths, &config.pairing_id);
        if strikes >= GONE_STRIKE_LIMIT && tier::remove_revoked_config(paths, &config.pairing_id) {
            if opts.stderr {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "[nomo-cc] pairing gone server-side (HTTP {status}) — removed local pairing; re-pair with `nomo-cc pair` to reconnect"
                );
            }
            return result(DeliverOutcome::Teardown, false);
        }
        return result(DeliverOutcome::Gone, false);
    }
    // 401/403/409/429/5xx: ambiguous or transient. Never a teardown; any gone streak is broken.
    tier::reset_gone_strikes(paths);
    let retryable = retryable_status(status);
    if retryable {
        mark_update_pending();
    }
    result(DeliverOutcome::Failed, retryable)
}

/// `deliverHookFrame` from synchronous code: free check, one blocking request with `opts.timeout`, and
/// the bookkeeping. Never fails.
pub fn deliver_hook_frame(
    ctx: &DeliverCtx<'_>,
    frame: &FrameRef<'_>,
    opts: &DeliverOpts,
) -> DeliverResult {
    if let Some(free) = settle_free(ctx, frame) {
        return free;
    }
    let config = ctx.config;
    let mut request = relay::event_request(
        &config.url,
        Auth {
            pairing_id: &config.pairing_id,
            pc_secret: &config.pc_secret,
        },
        frame.version,
        tier::local_approvals(ctx.paths),
        Role::Hook,
        frame.body_json.to_owned(),
    );
    request.timeout = opts.timeout;
    let started = Instant::now();
    let result = relay::send_blocking(&request);
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    settle_delivery(ctx, frame, opts, result, ms)
}

/// What [`send_hook_frame`] did: queued for the courier, or the direct upload's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendResult {
    Queued,
    Direct(DeliverOutcome),
}

/// What a producer says about the frame it hands over (`SendHookFrameMeta`).
#[derive(Debug, Clone, Copy)]
pub struct SendMeta<'a> {
    /// The agent's wire literal and the hook event name, for the frame and the trace.
    pub agent: &'a str,
    pub event: &'a str,
    /// What `ensure_helper` said THIS run (`None`: nothing confirmed).
    pub helper: Option<&'a HelperStatus>,
    /// A frame that must never overtake its session's queued frames (the `/clear` retire's blob-less end,
    /// the relay's hard delete): queued behind them whenever any is still in the outbox, whatever the route.
    pub queue_behind_session: bool,
    /// Print the teardown line on a direct upload (Claude and Codex hooks only).
    pub stderr: bool,
}

/// One sealed envelope as the hand-over needs it.
#[derive(Debug, Clone, Copy)]
pub struct Envelope<'a> {
    pub session_id: &'a str,
    pub op: Op,
    pub prio: Prio,
    pub blob: Option<&'a str>,
    /// The envelope's exact JSON text.
    pub json: &'a str,
}

/// Everything the hand-over reads from its process.
#[derive(Debug, Clone, Copy)]
pub struct SendEnv<'a> {
    pub paths: &'a StatePaths,
    pub seams: &'a Seams,
    pub trace: &'a TraceFile,
    /// The real uid (`process.getuid()`), unless `NOMO_TEST_UID` stands in for another owner.
    pub uid: Option<u32>,
}

/// `sendHookFrame`: hand one sealed frame over. In order:
/// 1. A free pairing writes no file (nothing would ever leave the computer), and nor does a state dir this
///    user does not own (`outbox_dir_problem`): a direct upload, which in free mode sends nothing.
/// 2. The route verdict; a `queue_behind_session` frame is queued whenever its session still has a frame
///    in the outbox.
/// 3. Outbox: write the frame file, make sure a helper will drain it → [`SendResult::Queued`].
/// 4. Otherwise (refused, or the write failed): count the reason, run `before_direct`, and upload directly
///    with 2 s and the shared bookkeeping.
pub fn send_hook_frame(
    env: &SendEnv<'_>,
    config: &Config,
    envelope: &Envelope<'_>,
    meta: &SendMeta<'_>,
    before_direct: impl FnOnce(),
) -> SendResult {
    let clock = env.seams.clock;
    let version = PluginVersion::current();
    if !tier::is_free_mode(env.paths, clock.now())
        && outbox_dir_problem(env.paths, env.uid).is_none()
    {
        let mut route = outbox_route(
            env.paths,
            env.seams.outbox_mode,
            meta.helper,
            clock.now(),
            env.trace,
        );
        if route.is_err()
            && meta.queue_behind_session
            && !session_frame_files(env.paths, envelope.session_id).is_empty()
        {
            route = Ok(());
        }
        match route {
            Ok(()) => {
                if queue_frame(env, config, envelope, meta).is_ok() {
                    ensure_drainer_after_write(env, meta.helper);
                    return SendResult::Queued;
                }
                note_fallback(env.paths, FallbackReason::WriteFailed);
            }
            Err(reason) => note_fallback(env.paths, reason),
        }
    }
    before_direct();
    let frame = FrameRef {
        session_id: envelope.session_id,
        op: envelope.op,
        blob: envelope.blob,
        agent: meta.agent,
        event: meta.event,
        version: &version,
        body_json: envelope.json,
    };
    let opts = DeliverOpts {
        timeout: HOOK_POST_TIMEOUT,
        by: Poster::Hook,
        queued_ms: None,
        stderr: meta.stderr,
    };
    let ctx = DeliverCtx {
        paths: env.paths,
        config,
        clock,
        trace: env.trace,
    };
    SendResult::Direct(deliver_hook_frame(&ctx, &frame, &opts).outcome)
}

/// The write gate (test seam), then the frame file, stamped with the time of the write.
fn queue_frame(
    env: &SendEnv<'_>,
    config: &Config,
    envelope: &Envelope<'_>,
    meta: &SendMeta<'_>,
) -> std::io::Result<String> {
    if let Some(gate) = &env.seams.write_gate {
        wait_at_write_gate(gate);
    }
    let body: &serde_json::value::RawValue =
        serde_json::from_str(envelope.json).map_err(std::io::Error::other)?;
    write_outbox_frame(
        env.paths,
        &NewFrame {
            v: OUTBOX_FRAME_VERSION,
            session_id: envelope.session_id,
            op: envelope.op,
            prio: envelope.prio,
            pairing_id: config.pairing_id.as_str(),
            agent: meta.agent,
            event: meta.event,
            version: PLUGIN_VERSION,
            written_at: env.seams.clock.now(),
            body,
        },
    )
}

/// `NOMO_TEST_WRITE_GATE`: create the file, then wait while it exists, at most 10 s.
fn wait_at_write_gate(gate: &std::path::Path) {
    if std::fs::write(gate, "").is_err() {
        return;
    }
    let until = Instant::now() + Duration::from_secs(10);
    while gate.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `ensureDrainerAfterWrite`: after the write, make sure some helper will drain it. An idle-exiting helper
/// hands its pidfile back FIRST and reads the folder one last time AFTER, while this check runs only after
/// the write, so one side always sees the other. The pid this run confirmed was identity-checked moments
/// ago, so for it liveness is enough; a different live helper holding the pidfile is its successor.
/// Skipped when nothing was confirmed (this run already spawned one, or `NOMO_OUTBOX=force`).
fn ensure_drainer_after_write(env: &SendEnv<'_>, helper: Option<&HelperStatus>) {
    let Some(confirmed_pid) = helper.filter(|h| h.confirmed).and_then(|h| h.pid) else {
        return;
    };
    let pidfile_path = env.paths.watchdog_pid();
    let live = ownership::read_pidfile(&pidfile_path).is_some_and(|holder| {
        if holder.pid == confirmed_pid {
            crate::base::procs::alive(holder.pid)
        } else {
            ownership::holder_is_live(&holder)
        }
    });
    if !live {
        let _ = ownership::ensure_helper(&pidfile_path, env.seams.skip_helper);
    }
}

#[cfg(test)]
// Unix only for now: delivery bookkeeping reads owner-checked state files, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::config::parse_config;
    use crate::base::fsx::testdir::TestDir;
    use crate::session::record::Record;

    const CONFIG: &str = r#"{"url":"http://127.0.0.1:9","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"s","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#;

    #[expect(
        clippy::unnecessary_wraps,
        reason = "builds the request result settle_delivery takes"
    )]
    fn response(status: u16, body: &str) -> Result<Response, RelayError> {
        Ok(Response {
            status,
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn the_bookkeeping_of_every_answer() {
        let dir = TestDir::new("deliver");
        let paths = StatePaths::at(dir.path());
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        std::fs::write(paths.config(), CONFIG).unwrap();
        let config = parse_config(CONFIG).unwrap();
        let trace = TraceFile::new(paths.session_trace());
        let ctx = DeliverCtx {
            paths: &paths,
            config: &config,
            clock: Clock::real(),
            trace: &trace,
        };
        let version = PluginVersion::current();
        let record = |op: &str| {
            format!(r#"{{"pid":1,"op":"{op}","blob":"B","donePending":true,"sentDone":true}}"#)
        };
        let frame = |op: Op| FrameRef {
            session_id: "s1",
            op,
            blob: Some("B"),
            agent: "claude",
            event: "Stop",
            version: &version,
            body_json: "{}",
        };
        let opts = DeliverOpts {
            timeout: HOOK_POST_TIMEOUT,
            by: Poster::Hook,
            queued_ms: None,
            stderr: false,
        };
        let id = SessionId::parse("s1").unwrap();
        let read = || Record::read(&paths.sessions_dir(), &id).unwrap();

        // A delivered done clears its debt and writes last-send.
        std::fs::write(paths.sessions_dir().join("s1.json"), record("done")).unwrap();
        let r = settle_delivery(&ctx, &frame(Op::Done), &opts, response(200, "{}"), 3);
        assert_eq!((r.outcome, r.retryable), (DeliverOutcome::Delivered, false));
        assert!(!read().done_pending() && paths.last_send().exists());

        // A retryable failure of an update leaves updatePending; a 401 does not.
        std::fs::write(paths.sessions_dir().join("s1.json"), record("update")).unwrap();
        let r = settle_delivery(&ctx, &frame(Op::Update), &opts, response(401, ""), 3);
        assert_eq!((r.outcome, r.retryable), (DeliverOutcome::Failed, false));
        assert!(!read().update_pending());
        let r = settle_delivery(&ctx, &frame(Op::Update), &opts, response(503, ""), 3);
        assert_eq!((r.outcome, r.retryable), (DeliverOutcome::Failed, true));
        assert!(read().update_pending());

        // No response: retryable, one post-failed line per streak.
        let r = settle_delivery(
            &ctx,
            &frame(Op::Update),
            &opts,
            Err(RelayError::Timeout),
            2000,
        );
        assert_eq!(
            (r.outcome, r.error),
            (DeliverOutcome::Failed, Some(PostError::Timeout))
        );

        // A not-Pro 403 marks free mode; the next delivery then sends nothing.
        settle_delivery(
            &ctx,
            &frame(Op::Update),
            &opts,
            response(403, r#"{"error":"entitlement suspended"}"#),
            3,
        );
        assert!(settle_free(&ctx, &frame(Op::Update)).is_some());
        std::fs::remove_file(paths.free_mode()).unwrap();

        // Two consecutive 404s tear down THIS pairing.
        let r = settle_delivery(&ctx, &frame(Op::Update), &opts, response(404, ""), 3);
        assert_eq!(r.outcome, DeliverOutcome::Gone);
        assert!(paths.config().exists());
        let r = settle_delivery(&ctx, &frame(Op::Update), &opts, response(410, ""), 3);
        assert_eq!(r.outcome, DeliverOutcome::Teardown);
        assert!(!paths.config().exists() && !paths.gone_strikes().exists());
        let trace_text = std::fs::read_to_string(paths.session_trace()).unwrap();
        assert!(trace_text.contains(r#""event":"post-failed","sessionId":"s1","agent":"claude","hook_event_name":"Stop","op":"update","by":"hook","status":401,"ms":3}"#), "{trace_text}");
    }
}
