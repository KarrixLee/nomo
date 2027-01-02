//! The approval hold's state machine, shared by every agent that holds a prompt for the phone
//! (`permission.ts` `runPermissionHook`, `defaultTrace`): Claude and Codex here (M4), Devin and Antigravity
//! through the same [`run_hold`] (M5), the OpenCode bridge later (M10).
//!
//! gates → card → `POST /v1/cc/decision` → poll `GET /v1/cc/decision/:id` (3 s + jitter, adaptive budget)
//! with the LAN loopback poller racing the wait → one decision line, or nothing.
//!
//! CONTRACT: every fetch is bounded, but the total wait once a hold is granted is not: the hold polls until
//! the phone answers, the record goes terminal, sustained failure trips a give-up rule, the user answers at
//! the Mac, or the process is signalled. Fail-open is absolute: any error, timeout or signal ends it with
//! nothing printed (exit 0 is the entry's job), so the agent's own dialog appears.
//!
//! THE ONE SIGNAL PATH (NOM-234): SIGTERM/SIGINT/SIGHUP are caught for the whole run. A signal is traced,
//! marks the hold abandoned and wakes every wait at once (D18: TypeScript woke only the poll sleep); the
//! hold then withdraws its card (`/v1/cc/decision/resolve`, 3 s cap), settles the row and returns. A
//! signalled process exits within 10 s whatever happens. A signal NEVER yields a decision (NOM-235): no
//! card is posted after one, no answer is applied, nothing is emitted.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::agents::Agent;
use crate::base::clock::{Clock, UnixMillis};
use crate::base::config::{Config, load_config};
use crate::base::fsx;
use crate::base::json::{
    JsonObject, LenientStr, Present, from_object_text, parse_object, to_js_json,
};
use crate::base::jsstr::utf16_len;
use crate::base::paths::{StatePaths, codex_home};
use crate::base::seams::Seams;
use crate::base::tier::{apply_tier, is_free_mode, tier_signal};
use crate::base::trace::TraceFile;
use crate::base::version::PluginVersion;
use crate::crypto::{SymmetricKey, blob, random_bytes};
use crate::hook::HookInput;
use crate::hook::plan::{HookEvent, OpPlan, compose_frame};
use crate::outbox::frame::NewResolveFrame;
use crate::outbox::resolve::{Claim, QueuedResolve, RESOLVE_CLAIM_POLL, Refused, queue_resolve};
use crate::session::SessionId;
use crate::session::marker::{DecisionHold, clear_decision_hold, held_call, write_decision_hold};
use crate::session::record::{
    FieldValue, PermissionFull, Record, settle_decision_hold_record_at, stamp_permission_full_at,
    turn_keys,
};
use crate::wire::blob::{Status, format_decision_hold_debug, record_full_text_is_complete};
use crate::wire::envelope::{Op, Prio};
use crate::wire::relay::{
    Auth, RelayClient, RelayError, Response, decision_poll_request, decision_request,
    decision_resolve_request, full_text_request,
};

use super::card::{CardInput, Part, Spread, assemble};
use super::codex_policy::{load_turn_policy, pass_through, prompt_user_rule_matches};
use super::emit::{
    AnswerError, Outcome, Request as AnswerRequest, decide, is_answer_tool, parse_phone_answer,
    stop_deny_line,
};
use super::grant::claude_grant_text;
use super::local_answer::{LocalAnswerProbe, ToolResultProbe};
use super::loopback::LoopbackPoller;
use super::poll::{
    FRESH_SESSION_MS, HoldWaits, MAX_CONSECUTIVE_MISSES, MAX_DEFINITIVE_POLL_FAILURES,
    MAX_UNKNOWN_ANSWER_READS, POST_FIRST_CONTACT_TIMEOUT, POST_MAX_ATTEMPTS, PollBudget, PollReply,
    RESOLVE_TIMEOUT, is_definitive, parse_poll_reply, parse_post_reply,
};
use super::{Either, Exit, Trace, Tracer, Withdraw, race};

/// A signalled process exits by this deadline even if the hold's withdraw never finishes.
#[cfg(unix)]
const SIGNAL_EXIT_GRACE: Duration = Duration::from_secs(10);
/// How long an exit waits for the signal task to trace a signal the handler already caught.
const SIGNAL_TRACE_WAIT: Duration = Duration::from_millis(500);

/// Where the hold's event comes from.
#[derive(Debug)]
pub enum Stdin {
    /// The process's own stdin (Claude, Codex): read only after the pre-stdin gates.
    Process,
    /// Already read and translated by the caller (Devin and Antigravity build a Claude-shaped event).
    Given(String),
}

/// A phone Stop the caller can see (Antigravity): the hold then denies with `reason`.
pub struct Stop<'a> {
    pub requested: &'a mut dyn FnMut() -> bool,
    pub reason: &'a str,
}

impl std::fmt::Debug for Stop<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stop")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// One hold, as an agent's entry asks for it (`PermissionHookDeps`, the parts a caller sets).
pub struct HoldCall<'a> {
    pub agent: Agent,
    pub stdin: Stdin,
    /// Paused approvals or a free pairing: the hold steps aside and this runs instead (Claude and Codex:
    /// the plain attention event; Antigravity: nothing; Devin: its status hook).
    pub delegate: &'a mut dyn FnMut(),
    /// The ONE way a decision line leaves the hold (never called after a signal).
    pub emit: &'a mut dyn FnMut(String),
    /// Past this instant a granted hold stops polling and returns with no decision (Antigravity, Devin).
    pub deadline_at: Option<UnixMillis>,
    /// Polled each round: nobody waits for this decision any more (Devin/Antigravity parent changed).
    pub abandoned: Option<&'a mut dyn FnMut() -> bool>,
    pub stop: Option<Stop<'a>>,
    /// The Always-allow grant text, when the caller's is not Claude Code's suggestions (Devin, OpenCode).
    pub grant: Option<String>,
    /// The card's detail, when the shared builder cannot render the tool (OpenCode).
    pub detail: Option<String>,
    /// Extra card keys sealed last (OpenCode 2.x); `controls` also rides the plain frames.
    pub card_extra: Option<JsonObject>,
    /// What gives way first when the card is full (Muse Code).
    pub exact: Option<super::card::ExactCard>,
    /// A per-hold discriminator for holds that share one process (OpenCode).
    pub hold_id: Option<String>,
    /// The decision id, when the CALLER minted it so it can retire the card later (OpenCode: the plugin
    /// resolves a card the user answered at the Mac). `None` mints a fresh v4 UUID. The caller vouches for
    /// its shape: it lands in a URL path and the `.hold` marker.
    pub request_id: Option<String>,
    /// Called once, right before the `.hold` marker is stamped: the worker GRANTED the hold, so its exit
    /// settle will write the record (OpenCode's `granted`, which tells the plugin who paints the row).
    pub on_granted: Option<&'a mut dyn FnMut()>,
}

impl std::fmt::Debug for HoldCall<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HoldCall")
            .field("agent", &self.agent)
            .field("deadline_at", &self.deadline_at)
            .finish_non_exhaustive()
    }
}

/// Everything a hold reads from its surroundings (injected, so every source is one place).
pub struct HoldEnv<'e> {
    pub paths: StatePaths,
    pub seams: Seams,
    pub env: &'e dyn Fn(&str) -> Option<String>,
}

impl std::fmt::Debug for HoldEnv<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HoldEnv")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

/// Run one hold to its end (gates, card, poll, the marker's retirement and the record's settle). The
/// decision line, if any, has already gone through `call.emit`. Never fails: every error is traced and
/// the hold steps aside. The caller exits 0 and writes `exit-event` ([`trace_exit_event`]).
pub fn run_hold(call: &mut HoldCall<'_>, env: &HoldEnv<'_>) {
    let trace_agent = super::trace_agent_tag(call.agent);
    let tracer = Tracer::new(
        TraceFile::new(env.paths.permission_trace()),
        env.seams.clock,
    )
    .tagged(trace_agent);
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        tracer.trace(&Trace::Exit(Exit {
            error: Some("RuntimeError"),
            ..Exit::reason("exception")
        }));
        return;
    };
    let step = runtime.block_on(async {
        let signals = Signals::install(&env.paths, env.seams.clock, trace_agent);
        Hold::new(call, env, &tracer, &signals).run().await
    });
    // The loopback ticker and any upload still in flight die with the runtime; a blocking stdin read
    // (never left running on a normal path) must not hold the process open either.
    runtime.shutdown_background();
    // The delegate is a whole status hook, which may build its own runtime for a direct upload: it runs
    // off this one. The signal handlers stay installed, so a signal meanwhile is not fatal (TypeScript's
    // handler also let the delegate finish), though it is no longer traced.
    if step == Step::Delegate {
        (call.delegate)();
    }
}

/// What remains after the async part of a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Done,
    /// Paused approvals or a free pairing: the caller's plain flow runs instead.
    Delegate,
}

/// `{event:"exit-event", code}`: the last line of every hook-mode run (TypeScript's `process.on("exit")`).
pub fn trace_exit_event(paths: &StatePaths, clock: Clock, code: i32) {
    Tracer::new(TraceFile::new(paths.permission_trace()), clock).trace(&Trace::ExitEvent { code });
}

// ---- signals -------------------------------------------------------------------------------------

/// Shared between the signal handler, the signal task and the hold. Shared ownership is the point (the
/// handler, a task and the hold all hold it), and nothing contends: writers only store, readers only load.
#[derive(Debug, Default)]
struct SignalState {
    /// Set INSIDE the signal handler (`signal_hook::flag`), so it is true the instant a signal arrives,
    /// whatever the runtime is doing. Tokio's stream only reports a signal once its driver turns, and the
    /// stretch from the stdin read to the first card POST is synchronous: checked against the stream alone,
    /// a SIGTERM landing there was missed and the card went up (rust/hold-signal-gap).
    caught: Arc<AtomicBool>,
    /// Set by the signal task once it has traced the signal (`{event:"signal"}`).
    traced: AtomicBool,
    wake: tokio::sync::Notify,
}

/// THE ONE SIGNAL PATH for the hold entries. Installed once per hold, before stdin is read.
#[derive(Debug)]
struct Signals {
    state: Arc<SignalState>,
    /// The handler flags this hold registered, given back when it ends. A hook runs one hold and exits,
    /// but the OpenCode bridge runs every hold of its server in one long-lived process: kept, each hold
    /// left three registrations (and a clone of its flag) in the process-wide registry (NOM-264).
    #[cfg(unix)]
    registered: Vec<signal_hook::SigId>,
}

impl Signals {
    fn install(paths: &StatePaths, clock: Clock, trace_agent: Option<&'static str>) -> Self {
        let state = Arc::new(SignalState::default());
        // Windows: no console-signal path yet (Ctrl+C, Ctrl+Break, a closed window: NOM-328), so a hold there
        // ends only by its answer or its deadline.
        #[cfg(windows)]
        let _ = (paths, clock, trace_agent);
        #[cfg(unix)]
        let registered = Self::install_unix(&state, paths, clock, trace_agent);
        Self {
            state,
            #[cfg(unix)]
            registered,
        }
    }

    /// The Unix half of [`Signals::install`]: the handler flags (returned, to be given back on drop) and the
    /// task that traces a signal, wakes every wait and arms the exit grace.
    #[cfg(unix)]
    fn install_unix(
        state: &Arc<SignalState>,
        paths: &StatePaths,
        clock: Clock,
        trace_agent: Option<&'static str>,
    ) -> Vec<signal_hook::SigId> {
        use tokio::signal::unix::{SignalKind, signal};
        // Registered beside tokio's own handler (the registry runs both). Failing to register only costs
        // the synchronous flag; the stream below still catches the signal at the next turn.
        let registered = [
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
            signal_hook::consts::SIGHUP,
        ]
        .into_iter()
        .filter_map(|signum| signal_hook::flag::register(signum, Arc::clone(&state.caught)).ok())
        .collect();
        let kinds = [
            (SignalKind::terminate(), "SIGTERM"),
            (SignalKind::interrupt(), "SIGINT"),
            (SignalKind::hangup(), "SIGHUP"),
        ];
        let streams: Vec<_> = kinds
            .into_iter()
            .filter_map(|(kind, name)| signal(kind).ok().map(|s| (s, name)))
            .collect();
        let task_state = Arc::clone(state);
        let trace_path = paths.permission_trace();
        let exit_paths = paths.clone();
        tokio::spawn(async move {
            let tracer = Tracer::new(TraceFile::new(trace_path), clock).tagged(trace_agent);
            let mut streams = streams;
            let mut grace_armed = false;
            loop {
                let name = std::future::poll_fn(|cx| {
                    for (stream, name) in &mut streams {
                        if let std::task::Poll::Ready(Some(())) = stream.poll_recv(cx) {
                            return std::task::Poll::Ready(Some(*name));
                        }
                    }
                    std::task::Poll::Pending
                })
                .await;
                let Some(name) = name else { return };
                tracer.trace(&Trace::Signal { signal: name });
                task_state.caught.store(true, Ordering::SeqCst);
                task_state.traced.store(true, Ordering::SeqCst);
                task_state.wake.notify_waiters();
                if !grace_armed {
                    grace_armed = true;
                    let paths = exit_paths.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(SIGNAL_EXIT_GRACE).await;
                        trace_exit_event(&paths, clock, 0);
                        std::process::exit(0);
                    });
                }
            }
        });
        registered
    }

    /// Has a signal arrived? Exact at any moment (the handler's own flag).
    fn signalled(&self) -> bool {
        self.state.caught.load(Ordering::SeqCst)
    }

    /// `signalledNow()` at a decision point that then EXITS: when a signal arrived, first let the signal
    /// task write its `signal` line (one runtime turn, bounded), so the trace reads signal → exit as in
    /// TypeScript, whose handler always ran before the check saw its flag.
    async fn caught(&self) -> bool {
        if !self.signalled() {
            return false;
        }
        if !self.state.traced.load(Ordering::SeqCst) {
            let mut traced = std::pin::pin!(self.state.wake.notified());
            traced.as_mut().enable();
            if !self.state.traced.load(Ordering::SeqCst) {
                let mut bound = std::pin::pin!(tokio::time::sleep(SIGNAL_TRACE_WAIT));
                let _ = race(&mut traced, &mut bound).await;
            }
        }
        true
    }

    /// Resolves once a signal has arrived (a wait or the first card POST races it).
    async fn arrived(&self) {
        loop {
            let mut woken = std::pin::pin!(self.state.wake.notified());
            woken.as_mut().enable();
            if self.signalled() {
                return;
            }
            woken.await;
        }
    }

    /// Sleep, or return the moment a signal arrives (D18: every wait, not only the poll sleep).
    async fn sleep(&self, duration: Duration) {
        let mut arrived = std::pin::pin!(self.arrived());
        let mut sleeping = std::pin::pin!(tokio::time::sleep(duration));
        let _ = race(&mut sleeping, &mut arrived).await;
    }
}

impl Drop for Signals {
    /// Tokio's own handler stays (tokio never removes one), so a signal after this is still not fatal: the
    /// delegate that may run after the hold keeps TypeScript's "finish, then exit" behaviour.
    fn drop(&mut self) {
        #[cfg(unix)]
        for id in self.registered.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

// ---- the hook input ------------------------------------------------------------------------------

/// The `PermissionRequest` fields the hold reads beyond the status pipeline's [`HookInput`].
#[derive(Default, Deserialize)]
struct PermissionFields<'a> {
    #[serde(borrow, default)]
    permission_mode: LenientStr<'a>,
    #[serde(borrow, default)]
    permission_suggestions: Option<&'a RawValue>,
    /// Presence is what counts (`"cursor_version" in input`), so a JSON `null` value is present too
    /// (NOM-264: an `Option` read `null` as absent).
    #[serde(default)]
    cursor_version: Present,
    /// As `cursor_version`: `!("transcript_path" in input)` is the Devin check.
    #[serde(default)]
    transcript_path: Present,
    /// As `cursor_version`: `"sessionId" in input` is the Grok check.
    #[serde(default, rename = "sessionId")]
    camel_session_id: Present,
}

/// Why the hold ended with an error (traced by class, never by message).
#[derive(Debug, Clone, Copy, thiserror::Error)]
enum HoldError {
    /// A sealed answer that does not open (wrong key, tampered).
    #[error("OperationError")]
    Decrypt,
    /// An opened answer that is not JSON.
    #[error("SyntaxError")]
    AnswerSyntax,
    /// An opened answer that is JSON `null` (`null.requestId`).
    #[error("TypeError")]
    AnswerNull,
    /// The OS random source failed (nothing is sealed with a guessable IV).
    #[error("CryptoError")]
    Seal,
    /// A frame that could not be serialised (never for strings and integers).
    #[error("SerializeError")]
    Json,
}

impl HoldError {
    fn class(self) -> &'static str {
        match self {
            HoldError::Decrypt => "OperationError",
            HoldError::AnswerSyntax => "SyntaxError",
            HoldError::AnswerNull => "TypeError",
            HoldError::Seal => "CryptoError",
            HoldError::Json => "SerializeError",
        }
    }
}

impl From<crate::base::json::JsonError> for HoldError {
    fn from(_: crate::base::json::JsonError) -> Self {
        HoldError::Json
    }
}

/// The error name a fetch failure carries (`e.name`): only `TimeoutError` changes behaviour.
fn fetch_error_name(e: &RelayError) -> &'static str {
    match e {
        RelayError::Timeout => "TimeoutError",
        RelayError::Transport | RelayError::Setup => "TypeError",
        RelayError::BodyTooLarge => "RangeError",
    }
}

/// `NOMO_TEST_HOLD_GATE`: create the file, then wait while it exists, at most 10 s. A BLOCKING wait on
/// purpose: in this engine the stretch from the stdin read to the first card POST is synchronous code, so
/// the gate widens exactly that stretch (no runtime turn happens inside it).
fn wait_at_hold_gate(gate: &std::path::Path) {
    if std::fs::write(gate, "").is_err() {
        return;
    }
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while gate.exists() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `crypto.randomUUID()`: a v4 UUID, lowercase.
pub(crate) fn random_uuid() -> Option<String> {
    let mut b = random_bytes::<16>().ok()?;
    let six = b.get_mut(6)?;
    *six = (*six & 0x0f) | 0x40;
    let eight = b.get_mut(8)?;
    *eight = (*eight & 0x3f) | 0x80;
    let h = crate::crypto::hex(&b);
    Some(format!(
        "{}-{}-{}-{}-{}",
        h.get(..8)?,
        h.get(8..12)?,
        h.get(12..16)?,
        h.get(16..20)?,
        h.get(20..)?
    ))
}

/// The byte offset a JSON syntax error was reported at (digits only, never the text around it).
fn syntax_error_position(text: &str, e: &serde_json::Error) -> usize {
    let line = e.line().saturating_sub(1);
    let before: usize = text.split('\n').take(line).map(|l| l.len() + 1).sum();
    before + e.column().saturating_sub(1)
}

/// Read the process's stdin off the runtime thread (a signal is still caught and traced meanwhile).
/// `None` = an event over the stdin cap (read to the end, ignored: plan 5.6 D13).
async fn read_process_stdin() -> Option<String> {
    tokio::task::spawn_blocking(|| crate::hook::read_stdin_event(std::io::stdin().lock()))
        .await
        .ok()
        .flatten()
}

// ---- the hold ------------------------------------------------------------------------------------

/// How the row is settled when this process gives up the hold (TypeScript's three honest settles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// The session is active again (an emitted answer, a local answer, abandoned, stopped).
    Working,
    /// The worker went unreachable: the attention frame with the `reconnecting` breadcrumb.
    Stalled,
    /// Everything else: the plain attention frame, freshly stamped, any old stall marker cleared.
    Attention,
}

/// What `postDecision` learned.
#[derive(Debug, Default)]
struct PostResult {
    /// Some POST got an HTTP response.
    posted: bool,
    hold: bool,
    reason: Option<String>,
    /// A signal arrived before an attempt: that attempt posted nothing.
    signalled: bool,
    /// Attempts that timed out client-side: any one may have landed all the same.
    timeouts: u8,
}

/// One GET's result: the parsed 2xx body, and the HTTP status (0 = no response).
#[derive(Debug)]
struct PollResult {
    data: Option<PollReply>,
    status: u16,
}

/// Where the applied answer leaves the hold.
#[derive(Debug, PartialEq, Eq)]
enum Applied {
    Done,
    KeepPolling,
}

struct Hold<'h, 'c> {
    call: &'h mut HoldCall<'c>,
    env: &'h HoldEnv<'h>,
    tracer: &'h Tracer,
    signals: &'h Signals,
}

/// The card and its context, fixed once the request is built.
struct Granted<'g> {
    config: &'g Config,
    session: &'g SessionId,
    request_id: &'g str,
    client: RelayClient,
    version: PluginVersion,
    blob: String,
    fallback_blob: String,
    /// The plain attention frame (`base`, plus OpenCode's `controls`).
    plain: &'g JsonObject,
    /// The buildBlob frame (the working settle re-seals it).
    base: &'g JsonObject,
    last_post_ts: i64,
    budget: PollBudget,
}

impl Granted<'_> {
    /// The plain attention frame plus `reconnecting` (seconds): the phone's "Reconnecting…" row. A seal
    /// failure keeps the plain frame (a missing breadcrumb beats a frozen `ts`).
    fn stalled_blob(&self, at: i64) -> String {
        Spread {
            base: self.plain,
            parts: vec![("reconnecting", Part::Int(UnixMillis(at).to_seconds().0))],
        }
        .to_json()
        .ok()
        .and_then(|json| blob::seal(&self.config.e2e_key, json.as_bytes()).ok())
        .unwrap_or_else(|| self.fallback_blob.clone())
    }
}

/// A full-text upload in flight: what, its UTF-16 length (for the trace), and the request task.
type Upload = (
    &'static str,
    usize,
    tokio::task::JoinHandle<Result<Response, RelayError>>,
);

/// The sealed plaintext of a full-text upload, in the frozen order.
#[derive(Serialize)]
struct FullTextSealed<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'a str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    content: &'a str,
    complete: bool,
}

/// `POST /v1/cc/full`'s clear body.
#[derive(Serialize)]
struct FullTextBody<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'a str,
    blob: &'a str,
}

/// `POST /v1/cc/decision`'s body: `v, sessionId, requestId, op, prio, ts, blob, fallbackBlob`.
#[derive(Serialize)]
struct DecisionBody<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    op: &'a str,
    prio: u8,
    ts: i64,
    blob: &'a str,
    #[serde(rename = "fallbackBlob")]
    fallback_blob: &'a str,
}

/// `POST /v1/cc/decision/resolve`'s body.
#[derive(Serialize)]
struct ResolveBody<'a> {
    #[serde(rename = "requestId")]
    request_id: &'a str,
}

/// What the hold's `finally` needs once a hold is granted: when it began, and how the exit that actually
/// happened settles the record.
#[derive(Debug)]
struct Finally {
    hold_at: UnixMillis,
    settle: Settle,
}

impl<'h, 'c> Hold<'h, 'c> {
    fn new(
        call: &'h mut HoldCall<'c>,
        env: &'h HoldEnv<'h>,
        tracer: &'h Tracer,
        signals: &'h Signals,
    ) -> Self {
        Self {
            call,
            env,
            tracer,
            signals,
        }
    }

    fn trace(&self, event: &Trace<'_>) {
        self.tracer.trace(event);
    }

    fn exit(&self, exit: Exit<'_>) {
        self.trace(&Trace::Exit(exit));
    }

    fn now(&self) -> i64 {
        self.env.seams.clock.now().0
    }

    fn emit(&mut self, line: String) {
        if !self.signals.signalled() {
            (self.call.emit)(line);
        }
    }

    async fn run(mut self) -> Step {
        match self.body().await {
            Ok(step) => step,
            Err(e) => {
                self.exception(e);
                Step::Done
            }
        }
    }

    /// The catch-all: an error ends the hold silently, traced by its class only.
    fn exception(&self, e: HoldError) {
        self.exit(Exit {
            error: Some(e.class()),
            ..Exit::reason("exception")
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the gate order is the contract (HD-06..17); one straight sequence, like runPermissionHook, keeps it readable"
    )]
    async fn body(&mut self) -> Result<Step, HoldError> {
        let env = self.env;
        let agent = self.call.agent;
        // Cursor runs the Claude plugin's hooks itself: step aside before stdin is read.
        if agent == Agent::Claude && (env.env)("CURSOR_VERSION").is_some() {
            return Ok(Step::Done);
        }
        // Paused approvals, or a free pairing: the plain attention flow, never a hold.
        if fsx::flag_exists(&env.paths.no_hold()) || is_free_mode(&env.paths, env.seams.clock.now())
        {
            return Ok(Step::Delegate);
        }
        let config = load_config(&env.paths);
        let raw = match std::mem::replace(&mut self.call.stdin, Stdin::Process) {
            Stdin::Given(text) => Some(text),
            Stdin::Process => read_process_stdin().await,
        };
        if let Some(raw) = &raw {
            self.trace(&Trace::StdinRead {
                bytes: utf16_len(raw),
            });
        }
        let Some(config) = config else {
            self.exit(Exit::reason("unpaired"));
            return Ok(Step::Done);
        };
        let Some(raw) = raw else {
            // D13: an event past the stdin cap is ignored, like an unreadable one.
            self.exit(Exit {
                error: Some("RangeError"),
                ..Exit::reason("bad-stdin")
            });
            return Ok(Step::Done);
        };
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            // `JSON.parse` accepts what serde refuses (a lone surrogate escape, `1e400`).
            Err(e) => {
                if let Some(obj) = parse_object(&raw) {
                    Value::Object(obj)
                } else {
                    self.exit(Exit {
                        error: Some("SyntaxError"),
                        pos: Some(syntax_error_position(&raw, &e)),
                        ..Exit::reason("bad-stdin")
                    });
                    return Ok(Step::Done);
                }
            }
        };
        let Value::Object(_) = &parsed else {
            if parsed.is_null() {
                return Err(HoldError::AnswerNull); // `null.session_id`: TypeError, an exception exit
            }
            self.exit(Exit::reason("no-session-id"));
            return Ok(Step::Done);
        };
        let mut scratch = None;
        let input: HookInput<'_> = HookInput::parse(&raw, &mut scratch).unwrap_or_default();
        let mut scratch2 = None;
        let fields: PermissionFields<'_> =
            from_object_text(&raw, &mut scratch2).unwrap_or_default();
        if agent == Agent::Claude && fields.cursor_version.0 {
            return Ok(Step::Done); // a Cursor payload: Cursor's own prompt
        }
        if agent == Agent::Claude
            && (env.env)("DEVIN_PROJECT_DIR").is_some()
            && !fields.transcript_path.0
        {
            return Ok(Step::Done); // a Devin payload: Devin's own prompt
        }
        if agent == Agent::Claude
            && crate::agents::claude::grok_invocation(fields.camel_session_id.0, &env.env)
        {
            return Ok(Step::Done); // a Grok payload: Grok's own prompt
        }
        // D14: a session id that is not a safe file name is no session id.
        let Some(session) = input.session_id.non_empty().and_then(SessionId::parse) else {
            self.exit(Exit::reason("no-session-id"));
            return Ok(Step::Done);
        };
        let tool_name = input.tool_name.get().unwrap_or("");
        let agent_id = input.agent_id.get().unwrap_or("");
        let transcript_path = input.transcript_path.get().unwrap_or("");
        let permission_mode = fields.permission_mode.get();
        self.trace(&Trace::Start {
            session_id: session.as_str(),
            tool_name,
            permission_mode,
            has_agent_id: !agent_id.is_empty(),
        });

        // PASS-THROUGH GATES: the hold must never block a non-interactive or automatic flow.
        // 1. A Task subagent's ask (`agent_id` is present only inside a sidechain).
        if !agent_id.is_empty() {
            self.exit(Exit {
                agent_type: input.agent_type.get(),
                ..Exit::reason("subagent")
            });
            return Ok(Step::Done);
        }
        // 2. Hold only for the interactive dialog modes; any other (auto, bypassPermissions, dontAsk, a
        //    future one) falls open. Codex never reports Claude's dialog modes: if it ever does, the exit
        //    names it. A genuine QUESTION holds in every mode (no mode can answer a question).
        let interactive = match permission_mode {
            None | Some("default") => true,
            Some("acceptEdits" | "plan") => agent == Agent::Claude,
            Some(_) => false,
        };
        let codex_dialog_mode =
            agent == Agent::Codex && matches!(permission_mode, Some("acceptEdits" | "plan"));
        let question_exempt = !interactive
            && !codex_dialog_mode
            && matches!(
                tool_name,
                "AskUserQuestion" | "request_user_input" | "question"
            );
        if !interactive && !question_exempt {
            self.exit(Exit {
                mode: permission_mode,
                codex_dialog_mode: codex_dialog_mode.then_some(true),
                ..Exit::reason("mode")
            });
            return Ok(Step::Done);
        }
        if question_exempt {
            self.trace(&Trace::ModeGateBypass {
                reason: "question",
                mode: permission_mode,
                tool_name,
            });
        }
        // 3. Codex's own reviewer, from this turn's rollout; MCP tools may override it per connector, which
        //    hooks cannot see, so they hold without reading the rollout.
        if agent == Agent::Codex {
            if tool_name.starts_with("mcp__") {
                self.trace(&Trace::CodexReviewer {
                    disposition: "hold",
                    reason: "mcp-reviewer-unknown",
                });
            } else {
                let policy = load_turn_policy(
                    transcript_path,
                    input.turn_id.get().unwrap_or(""),
                    session.as_str(),
                    &codex_home(&env.env),
                );
                if let Some(reason) = pass_through(policy.as_ref()) {
                    self.exit(Exit::reason(reason.reason()));
                    return Ok(Step::Done);
                }
                self.trace(&Trace::CodexReviewer {
                    disposition: "hold",
                    reason: "manual",
                });
            }
        }
        let empty = JsonObject::new();
        let tool_input_obj = input.tool_input.and_then(|raw| parse_object(raw.get()));
        let tool_input = tool_input_obj.as_ref().unwrap_or(&empty);
        // 4. NOM-165: a managed prompt-user rule makes Codex ignore our Allow; hand the prompt straight back.
        if agent == Agent::Codex
            && let Some(command) = tool_input.get("command").and_then(Value::as_str)
            && prompt_user_rule_matches(command, &env.seams.codex_requirements_path)
        {
            self.exit(Exit::reason("codex-prompt-user"));
            return Ok(Step::Done);
        }

        // ---- the card ------------------------------------------------------------------------------
        // Echoed in `updatedPermissions`: read the way `JSON.parse` reads it (JS property order).
        let suggestions: Option<Value> = fields
            .permission_suggestions
            .and_then(|raw| serde_json::from_str(raw.get()).ok())
            .map(|mut v| {
                crate::base::json::js_property_order(&mut v);
                v
            });
        let grant: Option<Cow<'_, str>> = if is_answer_tool(tool_name, agent) {
            None
        } else if let Some(g) = &self.call.grant {
            Some(Cow::Borrowed(g.as_str()))
        } else if agent == Agent::Claude {
            Some(Cow::Owned(claude_grant_text(
                tool_name,
                suggestions.as_ref(),
                &(env.env)("HOME").unwrap_or_default(),
            )))
        } else {
            None
        };
        let request_id = match self.call.request_id.take() {
            Some(id) => id,
            None => random_uuid().ok_or(HoldError::Seal)?,
        };
        let now = self.now();
        let record = Record::read(&env.paths.sessions_dir(), &session);
        let machine = crate::hook::machine(&env.seams, config.machine_name.as_deref());
        // Codex's questions and MCP tools reach the phone in a turn it reviews by itself too.
        let turn_id = input.turn_id.non_empty();
        let extra = turn_keys(
            None,
            record
                .as_ref()
                .filter(|r| agent == Agent::Codex && turn_id.is_some() && r.turn_id() == turn_id)
                .and_then(Record::approvals),
        );
        let frame = compose_frame(&HookEvent {
            input: &input,
            agent,
            machine: &machine,
            title: record.as_ref().and_then(Record::title),
            now: UnixMillis(now),
            sent_done: false,
            started_at: None,
            turn_started_at: record.as_ref().and_then(Record::turn_started_at),
            pin: record.as_ref().map(Record::folder_pin),
            model: record.as_ref().and_then(Record::model),
            plan_override: Some(OpPlan {
                op: Op::Update,
                prio: Prio::High,
                status: Status::NeedsAttention,
            }),
            attention_override: None,
            proposed_plan: None,
            dbg_override: None,
            detail_override: None,
            extra: Some(&extra),
        })?
        .ok_or(HoldError::Json)?;
        let base = parse_object(&frame.blob.text).ok_or(HoldError::Json)?;
        let card_extra = self.call.card_extra.as_ref().filter(|e| !e.is_empty());
        let pid = std::process::id();
        // ONE card frame, built once: the worker's copy and the `.hold` marker's are the same text, the
        // marker's only adding the `dbg` breadcrumb (nomo #67).
        let assembled = assemble(&CardInput {
            base: &base,
            tool_name,
            tool_input,
            request_id: &request_id,
            grant: grant.as_deref(),
            card_extra,
            exact: self.call.exact.as_ref(),
            detail: self.call.detail.as_deref(),
            marker_dbg: &format_decision_hold_debug(&request_id, pid, None),
        })?;
        let detail_full = assembled.detail_full.as_deref();
        let questions_full_text = assembled.questions_full_text.as_deref();
        let full = PermissionFull::new(detail_full, questions_full_text, Some(&request_id));
        if record
            .as_ref()
            .is_some_and(|r| r.permission_full_changed(&full))
        {
            // Best-effort: a failed tee costs the phone the cut copy it would have had anyway.
            let _ = stamp_permission_full_at(&env.paths.sessions_dir(), &session, &full);
        }
        let client = RelayClient::new().map_err(|_| HoldError::Json)?;
        let version = PluginVersion::current();
        // The same cut texts, sealed and parked on the blind worker for a phone off this network: STARTED
        // before the card POST, awaited after it (no latency for the card). `requestId` is sealed in, so a
        // pull can never be answered with a previous hold's text.
        let uploads: Vec<_> = [
            ("permission-detail", detail_full),
            ("permission-questions", questions_full_text),
        ]
        .into_iter()
        .filter_map(|(what, content)| {
            self.start_full_text(
                &config,
                &session,
                &request_id,
                &client,
                &version,
                what,
                content?,
            )
        })
        .collect();
        let blob = seal(&config.e2e_key, &assembled.card)?;
        // OpenCode 2.x's session-level `controls` rides the plain frames too.
        let plain: Cow<'_, JsonObject> = match card_extra.and_then(|e| e.get("controls")) {
            Some(controls @ Value::Array(_)) => {
                let mut with = base.clone();
                crate::base::json::set_key(&mut with, "controls", controls.clone());
                Cow::Owned(with)
            }
            _ => Cow::Borrowed(&base),
        };
        let fallback_blob = seal(&config.e2e_key, &to_js_json(plain.as_ref())?)?;
        let mut g = Granted {
            config: &config,
            session: &session,
            request_id: &request_id,
            client,
            version,
            blob,
            fallback_blob,
            plain: plain.as_ref(),
            base: &base,
            last_post_ts: 0,
            budget: PollBudget::default(),
        };
        let waits = HoldWaits::from_scale(env.seams.hold_scale);

        // ---- first contact ---------------------------------------------------------------------------
        // Armed BEFORE the card goes up: a quick Yes in the terminal can run the tool before round 1.
        let mut tool_result = ToolResultProbe::new(agent, tool_name, tool_input, transcript_path);
        tool_result.arm();
        if tool_result.armed() {
            self.trace(&Trace::LocalAnswerWatch { seq: 0 });
        }
        if let Some(gate) = &env.seams.hold_gate {
            wait_at_hold_gate(gate);
        }
        let first = self
            .post_decision(&mut g, 1, POST_MAX_ATTEMPTS, waits)
            .await;
        self.finish_full_text(uploads).await;
        if first.signalled {
            self.exit_on_signal(&g).await;
            return Ok(Step::Done);
        }
        let mut hold = first.hold;
        let mut reason = first.reason;
        if !first.posted {
            // A client-side timeout says nothing about whether the POST LANDED: a GET asks. A live record
            // means the phone shows the card, so the hold is honoured. After a POST TIMEOUT a probe that got
            // no response at all is asked once more (NOM-287: a slow VPN/TUN link times out the first GET
            // too); any HTTP answer is final. Worst case before the terminal dialog: 6 s POST + 2 × 4 s
            // probes = 14 s (10 s before). The POST itself is never re-sent after a timeout (no duplicates).
            let mut probe = self.poll_decision(&mut g, 0).await;
            let attempts = if first.timeouts > 0 {
                super::poll::LAND_CHECK_ATTEMPTS
            } else {
                1
            };
            for _ in 1..attempts {
                if probe.status != 0 {
                    break;
                }
                probe = self.poll_decision(&mut g, 0).await;
            }
            let live = matches!(
                probe.data.as_ref().and_then(PollReply::status),
                Some("pending" | "answered")
            );
            if !live {
                // Only "no response at all" is a stall: a real HTTP answer means the row is not lying.
                if probe.status == 0 {
                    self.mark_attention_stalled(&g);
                }
                self.exit(Exit {
                    stalled: (probe.status == 0).then_some(true),
                    ..Exit::reason("post-error")
                });
                return Ok(Step::Done);
            }
            self.trace(&Trace::PostTimeoutLanded {
                status: probe
                    .data
                    .as_ref()
                    .and_then(PollReply::status)
                    .unwrap_or(""),
            });
            hold = true;
            reason = None;
        }
        self.trace(&Trace::Hold {
            hold,
            reason: reason.as_deref(),
        });
        if !hold {
            // Re-ask only while the phone's island auto-add race is possible: no record, or a young one.
            let fresh = match &record {
                None => true,
                Some(r) => r.ts().is_some_and(|ts| now - ts.0 < FRESH_SESSION_MS),
            };
            if !fresh {
                self.exit(Exit::reason("hold-false"));
                return Ok(Step::Done);
            }
            self.trace(&Trace::HoldRetryWait {
                delay_ms: u64::try_from(waits.hold_retry_delay.as_millis()).unwrap_or(u64::MAX),
            });
            self.signals.sleep(waits.hold_retry_delay).await;
            let retry = self.post_decision(&mut g, 2, 1, waits).await;
            if retry.signalled {
                self.exit_on_signal(&g).await;
                return Ok(Step::Done);
            }
            if !retry.posted {
                self.mark_attention_stalled(&g);
                self.exit(Exit {
                    stalled: Some(true),
                    ..Exit::reason("hold-false")
                });
                return Ok(Step::Done);
            }
            self.trace(&Trace::Hold {
                hold: retry.hold,
                reason: retry.reason.as_deref(),
            });
            if !retry.hold {
                self.exit(Exit::reason("hold-false"));
                return Ok(Step::Done);
            }
        }

        // ---- THE HOLD IS REAL --------------------------------------------------------------------------
        // Stamp the same card beside the record (plus a `dbg` breadcrumb), so the LAN feed can serve it and
        // outrank the plain attention frame; awaited before the poll loop.
        let hold_at = UnixMillis(self.now());
        // A seal failure must not cost the user their approval: the plain card is the marker's fallback.
        let marker_blob = blob::seal(&config.e2e_key, assembled.marker.as_bytes()).ok();
        if let Some(granted) = self.call.on_granted.as_mut() {
            granted();
        }
        // Only Claude Code can be answered in the terminal while its hook holds the card.
        let call = (self.call.agent == Agent::Claude)
            .then(|| held_call(tool_name, tool_input))
            .flatten();
        // Best-effort: a failed stamp costs the phone the LAN card; the worker poll still carries it.
        let _ = write_decision_hold(
            &env.paths.sessions_dir(),
            &session,
            &DecisionHold {
                blob: marker_blob.as_deref().unwrap_or(&g.blob),
                at: hold_at.0,
                pid,
                hold_id: self.call.hold_id.as_deref(),
                request_id: Some(&request_id),
                call: call.as_deref(),
            },
        );
        // The process that owns the hold owns the record's exit from it (field reports R2/R3).
        let mut fin = Finally {
            hold_at,
            settle: Settle::Attention,
        };
        let result = self
            .poll_loop(
                &mut g,
                &mut fin,
                tool_name,
                tool_input,
                suggestions.as_ref(),
                transcript_path,
                &mut tool_result,
                waits,
            )
            .await;
        if let Err(e) = result {
            self.exception(e);
        }
        // `finally`: retire the marker this process stamped (compare-and-clear), settling the record first.
        self.retire(&fin, &g);
        Ok(Step::Done)
    }

    /// The hold's `finally`: retire the marker (compare-and-clear) and settle the record inside it.
    fn retire(&self, fin: &Finally, g: &Granted<'_>) {
        let settle = fin.settle;
        let session = g.session;
        let sessions = self.env.paths.sessions_dir();
        let agent = self.call.agent;
        clear_decision_hold(
            &sessions,
            session,
            crate::base::procs::Pid::current(),
            self.call.hold_id.as_deref(),
            || {
                let settled_at = self.now();
                // A WORKING settle also claims a record (prio 0 or start-only) no hook touched since the hold
                // began, for the agents with no hook that flips it to needsAttention (Antigravity, Devin,
                // Codex, Cursor, Muse; NOM-96, NOM-246 H8, NOM-289). Claude's `Notification` hook flips it;
                // OpenCode repaints its own.
                let held_since = (settle == Settle::Working
                    && matches!(
                        agent,
                        Agent::Antigravity
                            | Agent::Devin
                            | Agent::Codex
                            | Agent::Cursor
                            | Agent::Muse
                    ))
                .then_some(fin.hold_at);
                match settle {
                    Settle::Working => {
                        let at = UnixMillis(settled_at).to_seconds().0;
                        let Ok(json) = (Spread {
                            base: g.base,
                            parts: vec![("status", Part::Str("working")), ("at", Part::Int(at))],
                        })
                        .to_json() else {
                            return;
                        };
                        let Ok(sealed) = blob::seal(&g.config.e2e_key, json.as_bytes()) else {
                            return;
                        };
                        let _ = settle_decision_hold_record_at(
                            &sessions,
                            session,
                            &[
                                ("ts", FieldValue::Int(settled_at)),
                                ("lastEvent", FieldValue::Text("working")),
                                ("op", FieldValue::Text("update")),
                                ("prio", FieldValue::Int(0)),
                                ("sentDone", FieldValue::Bool(false)),
                                ("attentionKind", FieldValue::Absent),
                                ("attentionStalledAt", FieldValue::Absent),
                                ("blob", FieldValue::Text(&sealed)),
                                // Owed to the relay (NOM-246 H8): the card left the phone on needsAttention
                                // and an exit no hook follows sends nothing else; the update-debt net does.
                                ("updatePending", FieldValue::Bool(true)),
                            ],
                            held_since,
                        );
                    }
                    Settle::Stalled => {
                        let sealed = g.stalled_blob(settled_at);
                        let _ = settle_decision_hold_record_at(
                            &sessions,
                            session,
                            &[
                                ("ts", FieldValue::Int(settled_at)),
                                ("blob", FieldValue::Text(&sealed)),
                                ("attentionStalledAt", FieldValue::Int(settled_at)),
                            ],
                            None,
                        );
                    }
                    Settle::Attention => {
                        let _ = settle_decision_hold_record_at(
                            &sessions,
                            session,
                            &[
                                ("ts", FieldValue::Int(settled_at)),
                                ("blob", FieldValue::Text(&g.fallback_blob)),
                                ("attentionStalledAt", FieldValue::Absent),
                            ],
                            None,
                        );
                    }
                }
            },
        );
    }

    /// Stamp the stall on a session this hook never got to hold (the POST itself never landed).
    fn mark_attention_stalled(&self, g: &Granted<'_>) {
        let at = self.now();
        let sealed = g.stalled_blob(at);
        let _ = settle_decision_hold_record_at(
            &self.env.paths.sessions_dir(),
            g.session,
            &[
                ("ts", FieldValue::Int(at)),
                ("blob", FieldValue::Text(&sealed)),
                ("attentionStalledAt", FieldValue::Int(at)),
            ],
            None,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the upload's whole identity; one call site"
    )]
    fn start_full_text(
        &self,
        config: &Config,
        session: &SessionId,
        request_id: &str,
        client: &RelayClient,
        version: &PluginVersion,
        what: &'static str,
        content: &str,
    ) -> Option<Upload> {
        // A free pairing uploads no plan or permission text.
        if is_free_mode(&self.env.paths, self.env.seams.clock.now()) {
            return None;
        }
        let chars = utf16_len(content);
        let sealed = to_js_json(&FullTextSealed {
            session_id: session.as_str(),
            what,
            request_id,
            content,
            complete: record_full_text_is_complete(content),
        })
        .ok()
        .and_then(|json| blob::seal(&config.e2e_key, json.as_bytes()).ok());
        let Some(sealed) = sealed else {
            self.trace(&Trace::FullText {
                what,
                chars,
                status: 0,
                error: Some("CryptoError"),
            });
            return None;
        };
        let body = to_js_json(&FullTextBody {
            v: 2,
            session_id: session.as_str(),
            what,
            blob: &sealed,
        })
        .ok()?;
        let request = full_text_request(&config.url, auth(config), version, body);
        // The upload runs as its own task (it rides beside the card POST), so it owns a handle to the
        // client: a reference-count bump, the connection pool stays shared.
        let client = client.clone();
        Some((
            what,
            chars,
            tokio::spawn(async move { client.send(&request).await }),
        ))
    }

    async fn finish_full_text(&self, uploads: Vec<Upload>) {
        for (what, chars, handle) in uploads {
            match handle.await {
                Ok(Ok(res)) => {
                    self.trace(&Trace::FullText {
                        what,
                        chars,
                        status: res.status,
                        error: None,
                    });
                    self.apply_tier(&res);
                }
                Ok(Err(e)) => self.trace(&Trace::FullText {
                    what,
                    chars,
                    status: 0,
                    error: Some(fetch_error_name(&e)),
                }),
                Err(_) => {}
            }
        }
    }

    fn apply_tier(&self, res: &Response) {
        let signal = tier_signal(res.status, || Some(res.body_text().into_owned()));
        apply_tier(&self.env.paths, signal, self.env.seams.clock.now());
    }

    /// `postDecision`: up to `max_attempts` POSTs of the card, a fresh strictly-newer `ts` on each (the
    /// worker drops `ts <= lastTs` as stale). Any HTTP response ends the round; a TIMEOUT ends it too where
    /// a dialog is frozen behind us; a FAST failure gets one retry after a pause. No card is posted once a
    /// signal has arrived.
    async fn post_decision(
        &self,
        g: &mut Granted<'_>,
        round: u8,
        max_attempts: u8,
        waits: HoldWaits,
    ) -> PostResult {
        let mut out = PostResult::default();
        for attempt in 1..=max_attempts {
            // `signalledNow()` before EVERY attempt: a signal before the card POST means no card at all.
            if self.signals.caught().await {
                out.signalled = true;
                return out;
            }
            let ts = self.now().max(g.last_post_ts + 1);
            g.last_post_ts = ts;
            let Ok(body) = to_js_json(&DecisionBody {
                v: 2,
                session_id: g.session.as_str(),
                request_id: g.request_id,
                op: "update",
                prio: 1,
                ts,
                blob: &g.blob,
                fallback_blob: &g.fallback_blob,
            }) else {
                return out;
            };
            let request = decision_request(
                &g.config.url,
                auth(g.config),
                &g.version,
                body,
                POST_FIRST_CONTACT_TIMEOUT,
            );
            // The POST races the signal: one landing while it connects aborts it (D18), and the abandoned
            // exit withdraws whatever the attempt may already have put up (`lastPostTs` is set).
            let mut sending = std::pin::pin!(g.client.send(&request));
            let mut arrived = std::pin::pin!(self.signals.arrived());
            let sent = match race(&mut sending, &mut arrived).await {
                Either::Left(sent) => sent,
                Either::Right(()) => {
                    self.trace(&Trace::Posted {
                        request_id: g.request_id,
                        round,
                        attempt,
                        status: 0,
                        ts,
                        hold: None,
                        reason: None,
                        error: Some("AbortError"),
                    });
                    out.signalled = true;
                    return out;
                }
            };
            match sent {
                Ok(res) => {
                    let ok = (200..300).contains(&res.status);
                    if ok {
                        let reply = parse_post_reply(&res.body_text());
                        out.hold = reply.hold;
                        if reply.reason.is_some() {
                            out.reason = reply.reason;
                        }
                    }
                    self.apply_tier(&res);
                    self.trace(&Trace::Posted {
                        request_id: g.request_id,
                        round,
                        attempt,
                        status: res.status,
                        ts,
                        hold: ok.then_some(out.hold),
                        reason: out.reason.as_deref(),
                        error: None,
                    });
                    out.posted = true;
                    break;
                }
                Err(e) => {
                    let name = fetch_error_name(&e);
                    self.trace(&Trace::Posted {
                        request_id: g.request_id,
                        round,
                        attempt,
                        status: 0,
                        ts,
                        hold: None,
                        reason: None,
                        error: Some(name),
                    });
                    let timed_out = matches!(e, RelayError::Timeout);
                    out.timeouts += u8::from(timed_out);
                    if timed_out && self.call.agent.hold_blocks_dialog() {
                        break;
                    }
                    if attempt < max_attempts {
                        self.signals.sleep(waits.post_retry_pause).await;
                    }
                }
            }
        }
        out
    }

    /// `withdrawCard`: retire THIS hold's worker record. The caller has already written its `exit` line
    /// (so a SIGKILL inside the 3 s window still leaves it); this writes the `withdraw` outcome line. The
    /// `.hold` marker stays until after this returns, so a hook killed mid-withdraw (Claude Code on Windows
    /// ends it on a terminal No, no signal first) still hands the card to the helper's hold prune
    /// (`helper/nets/hold_prune.rs`), which resolves it.
    async fn withdraw_card(&self, g: &Granted<'_>, tag: Withdraw<'_>) {
        let Ok(body) = to_js_json(&ResolveBody {
            request_id: g.request_id,
        }) else {
            return;
        };
        let request = decision_resolve_request(
            &g.config.url,
            auth(g.config),
            &g.version,
            body,
            RESOLVE_TIMEOUT,
        );
        let outcome = match g.client.send(&request).await {
            Ok(res) => Withdraw {
                resolve_sent: (200..300).contains(&res.status),
                status: Some(res.status),
                ..tag
            },
            Err(e) => Withdraw {
                resolve_sent: false,
                error: Some(if matches!(e, RelayError::Timeout) {
                    "timeout"
                } else {
                    "network"
                }),
                ..tag
            },
        };
        self.trace(&Trace::Withdraw(outcome));
    }

    /// The resolve frame of a terminal answer (`outbox/resolve.rs`): one atomic write, nothing before it.
    fn queue_resolve(&self, g: &Granted<'_>) -> Result<QueuedResolve, Refused> {
        let seams = &self.env.seams;
        queue_resolve(
            &self.env.paths,
            seams.outbox_mode,
            Some(seams.state_uid()),
            &NewResolveFrame::new(
                g.request_id,
                g.config.pairing_id.as_str(),
                g.version.as_str(),
                seams.clock.now(),
            ),
        )
    }

    /// The withdraw after a terminal answer: a live courier gets its grace to claim the resolve frame
    /// (looked at every [`RESOLVE_CLAIM_POLL`], so a claim in milliseconds ends the wait in milliseconds);
    /// one it claimed is its to send (`skipped: "courier"`), else the hook takes the frame back and resolves
    /// directly, as before. A signal ends the wait at once.
    async fn withdraw_local_answer(&self, g: &Granted<'_>, queued: Result<QueuedResolve, Refused>) {
        let tag = Withdraw {
            reason: "local-answer",
            ..Withdraw::default()
        };
        match queued {
            Err(refused) => self.trace(&Trace::ResolveFrame {
                refused: refused.as_str(),
            }),
            Ok(frame) => {
                if frame.courier_may_claim(&self.env.paths, self.env.seams.outbox_mode) {
                    let until = tokio::time::Instant::now() + self.env.seams.resolve_claim_grace;
                    while !frame.claimed()
                        && !self.signals.signalled()
                        && tokio::time::Instant::now() < until
                    {
                        self.signals.sleep(RESOLVE_CLAIM_POLL).await;
                    }
                }
                if frame.take_back() == Claim::Courier {
                    self.trace(&Trace::Withdraw(Withdraw {
                        skipped: Some("courier"),
                        ..tag
                    }));
                    return;
                }
            }
        }
        self.withdraw_card(g, tag).await;
    }

    /// A signal stopped the hook before its hold began: nothing printed, and a card an earlier POST may have
    /// put up (a timed-out POST can still have landed) is withdrawn.
    async fn exit_on_signal(&self, g: &Granted<'_>) {
        let _ = self.signals.caught().await; // the `signal` line first
        self.exit(Exit {
            seq: Some(0),
            ..Exit::reason("abandoned")
        });
        let tag = Withdraw {
            reason: "abandoned",
            seq: Some(0),
            ..Withdraw::default()
        };
        if g.last_post_ts > 0 {
            self.withdraw_card(g, tag).await;
        } else {
            self.trace(&Trace::Withdraw(Withdraw {
                skipped: Some("no-card"),
                ..tag
            }));
        }
    }

    /// One GET of this request's decision record, shared by the did-it-land probe and the loop. Its budget
    /// is measured from this process's own completed round trips.
    async fn poll_decision(&self, g: &mut Granted<'_>, seq: u32) -> PollResult {
        let budget = g.budget.next(seq);
        self.trace(&Trace::PollBegin {
            seq,
            budget_ms: u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
        });
        let started = self.now();
        let request = decision_poll_request(
            &g.config.url,
            auth(g.config),
            &g.version,
            g.request_id,
            budget,
        );
        match g.client.send(&request).await {
            Ok(res) => {
                let ms = self.now() - started;
                if !(200..300).contains(&res.status) {
                    g.budget.observe(ms);
                    self.trace(&Trace::PollEnd {
                        seq,
                        outcome: "status",
                        status: Some(res.status),
                        ms: Some(ms),
                        error: None,
                    });
                    return PollResult {
                        data: None,
                        status: res.status,
                    };
                }
                // A 2xx body that is not JSON: `res.json()` throws, a miss with no measurement.
                let Some(reply) = parse_poll_reply(&res.body_text()) else {
                    self.trace(&Trace::PollEnd {
                        seq,
                        outcome: "error",
                        status: None,
                        ms: None,
                        error: Some("SyntaxError"),
                    });
                    return PollResult {
                        data: None,
                        status: 0,
                    };
                };
                g.budget.observe(ms);
                self.trace(&Trace::PollEnd {
                    seq,
                    outcome: "ok",
                    status: None,
                    ms: Some(ms),
                    error: None,
                });
                PollResult {
                    data: Some(reply),
                    status: res.status,
                }
            }
            Err(e) => {
                self.trace(&Trace::PollEnd {
                    seq,
                    outcome: "error",
                    status: None,
                    ms: None,
                    error: Some(fetch_error_name(&e)),
                });
                PollResult {
                    data: None,
                    status: 0,
                }
            }
        }
    }

    /// Apply ONE sealed answer from either channel (the worker poll or the LAN loopback): decrypt, check
    /// the request id, decide. A decrypt failure is an exception (fail open).
    async fn apply_answer(
        &mut self,
        g: &Granted<'_>,
        fin: &mut Finally,
        answer_blob: &str,
        src: &'static str,
        req: &AnswerRequest<'_>,
    ) -> Result<Applied, HoldError> {
        let plain = blob::open(&g.config.e2e_key, answer_blob).map_err(|_| HoldError::Decrypt)?;
        let text = String::from_utf8_lossy(&plain);
        let mut scratch = None;
        let answer = match parse_phone_answer(&text, &mut scratch) {
            Ok(answer) => answer,
            // Not a phone answer at all (plan D84): never decided; released like a mismatch, so the agent
            // asks on this computer instead.
            Err(AnswerError::Foreign) => {
                self.trace(&Trace::AnswerForeign { src });
                None
            }
            Err(AnswerError::NotJson) => return Err(HoldError::AnswerSyntax),
            Err(AnswerError::Null) => return Err(HoldError::AnswerNull),
        };
        // A signal that arrived while this answer was on its way wins: the abandoned exit, never a line.
        if self.signals.caught().await {
            fin.settle = Settle::Working;
            self.exit(Exit {
                src: Some(src),
                ..Exit::reason("abandoned")
            });
            self.withdraw_card(
                g,
                Withdraw {
                    reason: "abandoned",
                    src: Some(src),
                    ..Withdraw::default()
                },
            )
            .await;
            return Ok(Applied::Done);
        }
        let matched = answer
            .as_ref()
            .is_some_and(|a| a.request_id.get() == Some(g.request_id));
        let outcome = match (&answer, matched) {
            (Some(a), true) => decide(req, a, self.tracer),
            _ => Outcome::Released,
        };
        let label = match &outcome {
            Outcome::Emitted(_) => "emitted",
            Outcome::Released => "released",
            Outcome::KeepPolling => return Ok(Applied::KeepPolling),
        };
        if let Outcome::Emitted(line) = outcome {
            fin.settle = Settle::Working;
            self.emit(line);
        }
        self.trace(&Trace::Answered {
            matched,
            outcome: label,
            src,
        });
        self.exit(Exit::reason("answered"));
        Ok(Applied::Done)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the request's identity, threaded once from body()"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "the poll loop's exits are one ordered sequence (HD-37..62)"
    )]
    async fn poll_loop(
        &mut self,
        g: &mut Granted<'_>,
        fin: &mut Finally,
        tool_name: &str,
        tool_input: &JsonObject,
        suggestions: Option<&Value>,
        transcript_path: &str,
        tool_result: &mut ToolResultProbe<'_>,
        waits: HoldWaits,
    ) -> Result<(), HoldError> {
        let agent = self.call.agent;
        let req = AnswerRequest {
            agent,
            tool_name,
            tool_input,
            suggestions,
        };
        let mut local = LocalAnswerProbe::new(agent, tool_name, transcript_path);
        let mut loopback = LoopbackPoller::new(
            g.config,
            g.request_id,
            g.client.clone(),
            self.env.seams.clock,
            self.env.paths.lan_json(),
            waits.interval,
            self.env.paths.permission_trace(),
        )
        .map_err(|_| HoldError::Seal)?
        .tagged(super::trace_agent_tag(agent));
        let mut misses = 0_u32;
        let mut definitive = 0_u32;
        let mut unknown_blob: Option<String> = None;
        let mut unknown_reads = 0_u32;
        let mut seq = 0_u32;
        loop {
            seq += 1;
            if self.call.deadline_at.is_some_and(|d| self.now() >= d.0) {
                self.exit(Exit::reason("deadline"));
                return Ok(());
            }
            // ANSWERED AT THE MAC: before the poll, so the latch primes on round 1 and a worker outage can
            // never keep a settled card on the phone. Nothing is printed; the card is withdrawn. Any other
            // tool: its own result in the transcript (Claude Code on Windows sends no signal on a terminal
            // answer: a Yes leaves this hook running, a No ends it, often mid-withdraw; see `withdraw_card`).
            let armed = tool_result.armed();
            let ran = tool_result.answered_at_the_terminal();
            if !armed && tool_result.armed() {
                self.trace(&Trace::LocalAnswerWatch { seq });
            }
            if ran || local.answered_at_the_mac() {
                // FIRST, before any line: the card's resolve, left for the helper's courier. Claude Code on
                // Windows kills this hook right after a terminal No, before its own resolve lands.
                let queued = self.queue_resolve(g);
                fin.settle = Settle::Working;
                self.trace(&Trace::LocalAnswer {
                    seq,
                    via: ran.then_some("tool-result"),
                });
                self.exit(Exit::reason("local-answer"));
                self.withdraw_local_answer(g, queued).await;
                return Ok(());
            }
            // ABANDONED: a signal arrived, or the agent gave up on this hook.
            let abandoned =
                self.signals.caught().await || self.call.abandoned.as_mut().is_some_and(|f| f());
            if abandoned {
                fin.settle = Settle::Working;
                self.exit(Exit {
                    seq: Some(seq),
                    ..Exit::reason("abandoned")
                });
                self.withdraw_card(
                    g,
                    Withdraw {
                        reason: "abandoned",
                        seq: Some(seq),
                        ..Withdraw::default()
                    },
                )
                .await;
                return Ok(());
            }
            // STOPPED FROM THE PHONE: the tool must not run; deny, never the fallback.
            if let Some(stop) = self.call.stop.as_mut()
                && (stop.requested)()
            {
                let reason = stop.reason;
                if let Some(line) = stop_deny_line(agent, Some(reason)) {
                    self.emit(line);
                }
                fin.settle = Settle::Working;
                self.exit(Exit {
                    seq: Some(seq),
                    ..Exit::reason("stopped")
                });
                self.withdraw_card(
                    g,
                    Withdraw {
                        reason: "stopped",
                        seq: Some(seq),
                        ..Withdraw::default()
                    },
                )
                .await;
                return Ok(());
            }
            let poll = self.poll_decision(g, seq).await;
            match &poll.data {
                Some(PollReply::Data {
                    status,
                    answer_blob,
                }) => {
                    misses = 0;
                    definitive = 0;
                    match (status.as_deref(), answer_blob) {
                        (Some("answered"), Some(answer)) => {
                            if self.apply_answer(g, fin, answer, "worker", &req).await?
                                == Applied::Done
                            {
                                return Ok(());
                            }
                            // An UNKNOWN verb on a record that is TERMINAL server-side: bounded.
                            unknown_reads = if unknown_blob.as_deref() == Some(answer.as_str()) {
                                unknown_reads + 1
                            } else {
                                1
                            };
                            unknown_blob = Some(answer.clone());
                            if unknown_reads >= MAX_UNKNOWN_ANSWER_READS {
                                self.trace(&Trace::Release {
                                    reason: "unknown-decision-terminal",
                                    tool_name: None,
                                    reads: Some(unknown_reads),
                                });
                                self.exit(Exit::reason("unknown-decision"));
                                return Ok(());
                            }
                        }
                        (Some(terminal), _) if terminal != "pending" => {
                            // A terminal status is not evidence the user did not answer: the LAN answer's own
                            // resolve echo produces `superseded`. Ask the local store once first.
                            if let Some(lan) = loopback.settle().await
                                && self.apply_answer(g, fin, &lan, "lan", &req).await?
                                    == Applied::Done
                            {
                                return Ok(());
                            }
                            if terminal == "expired" {
                                self.trace(&Trace::Expired { status: terminal });
                            } else {
                                self.trace(&Trace::Superseded { status: terminal });
                            }
                            self.exit(Exit::reason(terminal));
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Some(PollReply::Falsy) | None => {
                    // DEFINITIVE vs transient: two consecutive 401/403/404/410 let go at once; 429, 5xx and
                    // transport failures ride the miss cap.
                    if is_definitive(poll.status) {
                        definitive += 1;
                        if definitive >= MAX_DEFINITIVE_POLL_FAILURES {
                            self.trace(&Trace::Giveup {
                                reason: Some("definitive"),
                                status: Some(poll.status),
                                strikes: Some(definitive),
                                misses: None,
                                stalled: None,
                            });
                            self.exit(Exit::reason("definitive"));
                            return Ok(());
                        }
                    } else {
                        definitive = 0;
                    }
                    misses += 1;
                    if misses >= MAX_CONSECUTIVE_MISSES {
                        fin.settle = Settle::Stalled;
                        self.trace(&Trace::Giveup {
                            reason: None,
                            status: None,
                            strikes: None,
                            misses: Some(misses),
                            stalled: Some(true),
                        });
                        self.exit(Exit::reason("giveup"));
                        return Ok(());
                    }
                }
            }
            // THE WORKER CADENCE IS THIS LINE: the LAN race can only cut the wait short, and a signal wakes it.
            // A terminal answer's tool result cuts it short too (the next round's probe then exits on it).
            let pause = waits.interval + waits.jitter();
            let sleeping = async {
                let mut sleep = std::pin::pin!(self.signals.sleep(pause));
                let mut landed = std::pin::pin!(tool_result.result_landed());
                race(&mut sleep, &mut landed).await;
            };
            if let Some(lan) = loopback.wait(sleeping).await
                && self.apply_answer(g, fin, &lan, "lan", &req).await? == Applied::Done
            {
                return Ok(());
            }
        }
    }
}

fn auth(config: &Config) -> Auth<'_> {
    Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    }
}

fn seal(key: &SymmetricKey, json: &str) -> Result<String, HoldError> {
    blob::seal(key, json.as_bytes()).map_err(|_| HoldError::Seal)
}

#[cfg(test)]
// Unix only for now: the hold catches Unix signals; console signals on Windows are NOM-328.
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn uuids_are_v4() {
        let id = random_uuid().unwrap();
        assert_eq!(id.len(), 36);
        let bytes: Vec<char> = id.chars().collect();
        assert_eq!(
            (bytes[8], bytes[13], bytes[14], bytes[18], bytes[23]),
            ('-', '-', '4', '-', '-')
        );
        assert!(matches!(bytes[19], '8' | '9' | 'a' | 'b'));
    }

    #[test]
    fn a_finished_hold_gives_its_signal_registrations_back() {
        // Each registration keeps a clone of the hold's flag, so the flag's count says how many are left.
        let dir = crate::base::fsx::testdir::TestDir::new("hold-signals");
        let paths = StatePaths::at(dir.path());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let caught = runtime.block_on(async {
            let signals = Signals::install(&paths, Clock::real(), None);
            assert_eq!(signals.registered.len(), 3);
            Arc::clone(&signals.state.caught)
        });
        runtime.shutdown_background(); // the signal task (and its handle on the state) goes with it
        assert_eq!(Arc::strong_count(&caught), 1, "registrations left behind");
    }

    #[test]
    fn syntax_positions_are_byte_offsets() {
        let text = "{\"a\":\n 1,}";
        let e = serde_json::from_str::<Value>(text).unwrap_err();
        assert!(syntax_error_position(text, &e) <= text.len());
    }

    /// One recorded relay request: method and path.
    type Seen = (String, String);

    /// A tiny relay: every card POST is granted (`{"hold":true}`), each decision GET takes the next
    /// scripted reply (the last one repeats), everything else answers `{}`. Each request is reported.
    fn fake_relay(polls: Vec<&'static str>) -> (u16, std::sync::mpsc::Receiver<Seen>) {
        use std::io::{BufRead as _, BufReader, Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut polls = polls.into_iter().peekable();
            let mut last = "{}";
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = match (method.as_str(), path.as_str()) {
                    ("POST", "/v1/cc/decision") => r#"{"hold":true}"#,
                    ("GET", p) if p.starts_with("/v1/cc/decision/") => {
                        if let Some(next) = polls.next() {
                            last = next;
                        }
                        last
                    }
                    _ => "{}",
                };
                let _ = tx.send((method, path));
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (port, rx)
    }

    /// What one hold left behind: the emitted line, the relay requests, the trace's events.
    struct Held {
        line: Option<String>,
        seen: Vec<Seen>,
        trace: Vec<Value>,
        record: Value,
    }

    impl Held {
        fn exits(&self) -> Vec<&Value> {
            self.trace.iter().filter(|t| t["event"] == "exit").collect()
        }
        fn polls(&self) -> usize {
            self.seen
                .iter()
                .filter(|(m, p)| m == "GET" && p.starts_with("/v1/cc/decision/"))
                .count()
        }
        fn resolves(&self) -> usize {
            self.seen
                .iter()
                .filter(|(m, p)| m == "POST" && p == "/v1/cc/decision/resolve")
                .count()
        }
    }

    /// Run one REAL hold (gates, card POST, marker, poll loop, retire) against [`fake_relay`], on a
    /// needsAttention record, with the poll cadence scaled down to ~10 ms. `stop_reason`: a phone Stop
    /// is already requested.
    fn hold(
        agent: Agent,
        deadline_at: Option<UnixMillis>,
        stop_reason: Option<&str>,
        polls: Vec<&'static str>,
    ) -> Held {
        let dir = crate::base::fsx::testdir::TestDir::new("hold-run");
        let (port, seen) = fake_relay(polls);
        let paths = StatePaths::at(dir.path());
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        std::fs::write(
            paths.config(),
            format!(
                r#"{{"url":"http://127.0.0.1:{port}","pairingId":"00112233445566778899aabbccddeeff","pcSecret":"secret","e2eKeyB64":"JWpAzMPLtMczjV_iv7964vAh1GpxqZwNmpNfSOmm_iI","machineName":"Test Mac"}}"#
            ),
        )
        .unwrap();
        let record = paths.sessions_dir().join("s1.json");
        let ts = Clock::real().now().0 - 60_000;
        std::fs::write(
            &record,
            format!(r#"{{"op":"update","prio":1,"lastEvent":"needsAttention","ts":{ts}}}"#),
        )
        .unwrap();
        let home = dir.path().to_string_lossy().into_owned();
        let lookup = move |name: &str| match name {
            "HOME" => Some(home.clone()),
            "NOMO_HOLD_POLL_MS" => Some("10".to_owned()),
            _ => None,
        };
        let env = HoldEnv {
            paths: paths.clone(),
            seams: Seams::from_env(&lookup),
            env: &lookup,
        };
        let mut line = None;
        let mut emit = |l: String| line = Some(l);
        let mut delegate = || panic!("the hold must not step aside");
        // Codex holds an MCP tool without reading a rollout for its reviewer policy.
        let tool = if agent == Agent::Codex {
            "mcp__srv__run"
        } else {
            "Bash"
        };
        let mut requested = || true;
        let stop = stop_reason.map(|reason| Stop {
            requested: &mut requested,
            reason,
        });
        run_hold(
            &mut HoldCall {
                agent,
                stdin: Stdin::Given(format!(
                    r#"{{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"{tool}","tool_input":{{"command":"rm -rf build"}},"permission_mode":"default"}}"#
                )),
                delegate: &mut delegate,
                emit: &mut emit,
                deadline_at,
                abandoned: None,
                stop,
                grant: None,
                detail: None,
                card_extra: None,
                exact: None,
                hold_id: None,
                request_id: None,
                on_granted: None,
            },
            &env,
        );
        let trace = std::fs::read_to_string(paths.permission_trace())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        Held {
            line,
            seen: seen.try_iter().collect(),
            trace,
            record: serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap(),
        }
    }

    /// HD-45: past `deadlineAt` the granted hold exits `deadline` SILENTLY (no line, no poll, no
    /// withdraw: the caller's own fallback takes over). That deadline is only ever an Antigravity/Devin
    /// one; Claude/Codex pass none (structural half: `cli::tests::claude_codex_holds_are_uncapped`).
    #[test]
    fn a_past_deadline_exits_deadline_with_no_line() {
        let held = hold(
            Agent::Antigravity,
            Some(UnixMillis(1)),
            None,
            vec![r#"{"status":"pending"}"#],
        );
        assert_eq!(held.line, None);
        let exits = held.exits();
        assert_eq!(exits.len(), 1, "{:?}", held.trace);
        assert_eq!(exits[0]["reason"], "deadline");
        assert_eq!(held.polls(), 0, "the deadline is checked before the poll");
        assert_eq!(held.resolves(), 0, "silent: no withdraw");
    }

    /// HD-59: a phone Stop (`stopRequested`) denies with the stop reason, settles the record WORKING,
    /// exits `stopped` and withdraws the card (one `/resolve`), before any poll.
    #[test]
    fn a_phone_stop_denies_settles_working_and_withdraws() {
        let held = hold(
            Agent::Antigravity,
            None,
            Some("Stopped from phone"),
            vec![r#"{"status":"pending"}"#],
        );
        let line = held.line.as_deref().unwrap();
        assert_eq!(
            Some(line),
            stop_deny_line(Agent::Antigravity, Some("Stopped from phone")).as_deref()
        );
        assert!(
            line.contains("deny") && line.contains("Stopped from phone"),
            "{line}"
        );
        let exits = held.exits();
        assert_eq!(exits.len(), 1, "{:?}", held.trace);
        assert_eq!(
            (&exits[0]["reason"], &exits[0]["seq"]),
            (&"stopped".into(), &1.into())
        );
        let withdraw: Vec<_> = held
            .trace
            .iter()
            .filter(|t| t["event"] == "withdraw")
            .collect();
        assert_eq!(withdraw.len(), 1);
        assert_eq!(withdraw[0]["reason"], "stopped");
        assert_eq!(held.resolves(), 1);
        assert_eq!(held.polls(), 0);
        assert_eq!(
            (&held.record["lastEvent"], &held.record["prio"]),
            (&"working".into(), &0.into()),
            "settled WORKING: {}",
            held.record
        );
    }

    /// HD-62: a Claude/Codex hold has NO parent-death exit: with no `abandoned` probe and no deadline it
    /// keeps polling a pending record round after round, ending only on the worker's terminal status.
    #[test]
    fn a_claude_or_codex_hold_polls_until_terminal() {
        for agent in [Agent::Claude, Agent::Codex] {
            let held = hold(
                agent,
                None,
                None,
                vec![
                    r#"{"status":"pending"}"#,
                    r#"{"status":"pending"}"#,
                    r#"{"status":"pending"}"#,
                    r#"{"status":"pending"}"#,
                    r#"{"status":"expired"}"#,
                ],
            );
            assert_eq!(held.line, None, "{agent:?}");
            let exits = held.exits();
            assert_eq!(exits.len(), 1, "{agent:?}: {:?}", held.trace);
            assert_eq!(exits[0]["reason"], "expired", "{agent:?}");
            assert_eq!(held.polls(), 5, "{agent:?}: kept polling while pending");
        }
    }
}
