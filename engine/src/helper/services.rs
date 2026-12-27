//! The helper's plug-in points for the services other milestones own: the LAN listener and its host
//! hint, the Codex app-server bridge supervisor, presence and terminal focus (M7), and the activity loop
//! (M8). `cc-watchdog.ts:4651-4840` creates each of them in `run()`; here [`super::run`] creates a
//! [`Services`] in the same start-up order and calls the methods below at the same points of the loop.
//!
//! OWNERSHIP: the method SIGNATURES are the contract M6 calls and must stay stable (change them only with
//! a `helper: run API change` commit). The BODIES are M7's and M8's: each one below is the documented
//! no-op that stands for "this service is switched off" (`NOMO_NO_SERVICES`), which is exactly the
//! behaviour TypeScript has with the service disabled. M7/M8 replace a body with a call into their own
//! module (`lan/`, `codex_bridge/`, `presence.rs`, `focus.rs`, `activity/`); they never need to touch
//! `run.rs` or `sweep.rs` to do it.
//!
//! Threading: the helper is ONE current-thread Tokio runtime (plan 3.3). A service may `tokio::spawn`
//! its own task (the LAN accept loop, presence's 60 s loop, the activity scan via `spawn_blocking`); it
//! talks back to the loop only through the channels in [`ServiceSinks`] and through these methods, never
//! through a shared lock.

use tokio::sync::{mpsc, oneshot};

use crate::base::config::{Config, PairingId};
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::base::seams::{Seams, Service};
use crate::lan::answers::AnswerStore;
use crate::session::SessionId;
use crate::session::record::Record;
use crate::wire::relay::RelayClient;

use super::cmd_socket::{CmdSocket, SocketTrace};
use super::commands::SealedCommand;

/// The most phone commands a LAN burst can queue before the loop drains them (`COMMAND_BUFFER_MAX`,
/// the worker leg's bound too: `acceptLanCommand` drops a command that would exceed it).
pub const LAN_COMMAND_QUEUE_MAX: usize = 32;

/// One authenticated LAN `op:"command"` (`LanCommand`): the outer nonce and the still-sealed inner blob.
/// The loop stamps the id `lan:<nonce>` and drains it through the same eight gates as a worker command
/// (`acceptLanCommand`). The inner blob is opened by the drain, never by the listener. The listener's own
/// type, so the channel needs no conversion.
pub use crate::lan::ops::LanCommand;

/// What a service may hand back to the loop. Created by [`Services::start`]; the receiving halves live
/// in the run loop.
#[derive(Debug)]
pub struct ServiceSinks {
    /// The LAN listener's command sink (`onCommand: acceptLanCommand`). `try_send` and move on: the HTTP
    /// response must never wait for the drain; a full queue drops the command like TypeScript's buffer.
    pub lan_commands: mpsc::Sender<LanCommand>,
    /// The command socket's sink (NOM-294): a pushed command, still sealed, for the same drain. `try_send`
    /// and ack only what fit; the relay keeps the rest for the piggyback.
    pub socket_commands: mpsc::Sender<SealedCommand>,
}

/// `CodexThreadWaitState`: whether the Codex app-server reports a thread blocked on user input. The
/// Plan-picker nets ask this every sweep; `Unavailable` means "no bridge, do not decide from it".
pub use crate::codex_bridge::bridge::ThreadWaitState;

/// `CodexTurnInterruptResult`: what `turn/interrupt` came back with (`Sent` / `Unavailable` / `Failed`).
pub use crate::codex_bridge::client::TurnInterruptResult as InterruptResult;

/// The context terminal focus correlates a TUI with (`FocusContext`).
#[derive(Debug)]
pub struct FocusRequest<'a> {
    /// The record's `agent` literal, as written (a newer install may stamp one this build does not know).
    pub agent: &'a str,
    pub session_id: &'a SessionId,
    pub record: &'a Record,
}

/// How a successful focus got there (`FocusVia`), for the trace's `via`.
pub type FocusVia = &'static str;

/// `FocusResult`. `reason` strings are the trace vocabulary (`terminal-focus.ts` `FocusFailure`,
/// `HerdrFocusReason`), passed through to the `focus-terminal` trace line verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusResult {
    Focused {
        via: FocusVia,
        reason: Option<&'static str>,
    },
    Failed {
        reason: &'static str,
    },
}

/// The services of one helper process. Fields are private so a caller goes through the contract.
#[derive(Debug)]
pub struct Services {
    lan: LanService,
    bridge: BridgeService,
    presence: PresenceService,
    activity: ActivityService,
    usage: UsageService,
    focus: FocusService,
    /// The command socket (NOM-294). `None` = off (`NOMO_NO_SERVICES=cmdsocket`, or no HTTP client).
    cmd_socket: Option<CmdSocket>,
    /// The services' shared HTTP client (`None` only if TLS set-up failed).
    relay: Option<RelayClient>,
}

/// What every service may read at start-up.
#[derive(Debug, Clone, Copy)]
pub struct ServiceEnv<'a> {
    pub paths: &'a StatePaths,
    pub seams: &'a Seams,
}

impl Services {
    /// Start everything, in `run()`'s order: bridge supervisor → LAN listener (the courier starts
    /// between these and the timers, in `run.rs`) → activity loop → presence loop. Called only AFTER the
    /// pidfile claim: exactly one helper per machine may own the LAN socket and the Codex proxy child.
    /// `NOMO_NO_SERVICES` names services to leave off (test seam); a disabled service keeps its no-op.
    ///
    /// The second half of the start order (activity, presence) is [`Services::start_timers`], called after
    /// the courier, so the order matches `cc-watchdog.ts:4648-4710` exactly.
    pub fn start(env: ServiceEnv<'_>, sinks: ServiceSinks) -> Self {
        let off = |s: Service| env.seams.disabled.contains(&s);
        // One HTTP client for every service (reqwest's pool inside; `Clone` shares it). If it cannot be
        // built, the services that post stay off, as TypeScript's would with no `fetch`.
        let relay = RelayClient::new().ok();
        // The ONE answer store of this helper (`lanAnswerStore`): the listener writes it, the loopback
        // `answer-poll` serves it, and the in-process Codex relay reads it.
        // Its 120 s TTL is scaled by NOMO_TIME_SCALE, as `LAN_ANSWER_TTL_MS` is (test seam).
        let answers = AnswerStore::new(
            crate::lan::answers::scaled_ttl_ms(env.seams.time_scale),
            crate::lan::answers::LAN_ANSWER_STORE_MAX,
        );
        let cmd_socket = relay
            .as_ref()
            .filter(|_| !off(Service::CmdSocket))
            .map(|relay| {
                CmdSocket::new(
                    relay.clone(),
                    sinks.socket_commands,
                    answers.share(),
                    SocketTrace::new(
                        crate::base::trace::TraceFile::new(env.paths.session_trace()),
                        env.seams.clock,
                    ),
                )
            });
        Services {
            bridge: BridgeService::start(env, off(Service::Bridge), relay.as_ref(), &answers),
            lan: LanService::start(
                env,
                off(Service::Lan),
                sinks.lan_commands,
                relay.as_ref(),
                &answers,
            ),
            cmd_socket,
            presence: PresenceService::default(),
            activity: ActivityService::default(),
            usage: UsageService::default(),
            focus: FocusService::start(env),
            relay,
        }
    }

    /// The services started after the courier and the Antigravity settle tick: the activity loop (scan
    /// now, then hourly), the usage collector (NOM-307) and the presence loop (at once on a change, else
    /// every 60 s).
    pub fn start_timers(&mut self, env: ServiceEnv<'_>) {
        let off = |s: Service| env.seams.disabled.contains(&s);
        self.activity = ActivityService::start(env, off(Service::Activity));
        self.usage = UsageService::start(env, off(Service::Usage), self.relay.as_ref());
        self.presence = PresenceService::start(env, off(Service::Presence), self.relay.as_ref());
    }

    // ---- per-cycle calls, in loop order -------------------------------------------------------------

    /// Loop step 4 (`await bridges.sync(config)`): attach/detach the Codex bridge for this cycle. Must
    /// return promptly: bridge work runs detached behind its own deadline, never on the sweep's path.
    pub async fn bridge_sync(&mut self, config: Option<&Config>) {
        self.bridge.sync(config).await;
    }

    /// Loop step 5 (`setCodexBridgeDown(bridges.daemonDown)`): is the Codex daemon known to be down?
    /// While true, every Codex blob the sweep seals carries `cxbridge:down` in its `dbg` tail.
    pub fn bridge_daemon_down(&self) -> bool {
        self.bridge.daemon_down()
    }

    /// Loop step 6 (`lan.sync(lanConfigFor(config))`): re-key the LAN listener. `None` keys it off
    /// (unpaired, or any free-mode marker). Must not await I/O.
    pub fn lan_sync(&mut self, config: Option<&Config>) {
        self.lan.sync(config);
    }

    /// Open, keep or close the command socket (NOM-294) for this cycle's config. `None` closes it
    /// (unpaired, or any free-mode marker: a free pairing gets no commands). Must not await I/O.
    pub fn cmd_socket_sync(&mut self, config: Option<&Config>) {
        if let Some(socket) = self.cmd_socket.as_mut() {
            socket.sync(config);
        }
    }

    /// Write the connection-test pong on the open command socket (NOM-294); `false` → the caller POSTs it.
    pub fn cmd_socket_pong(&self, blob: &str) -> bool {
        self.cmd_socket
            .as_ref()
            .is_some_and(|socket| socket.send_pong(blob))
    }

    /// The presence ping's gone answer since the last cycle (`presenceGoneFor`), taken: the pairing the
    /// 404/410 was for. Presence itself resets the gone streak on any tier answer.
    pub fn take_presence_gone(&mut self) -> Option<PairingId> {
        self.presence.take_gone()
    }

    /// Under `--sweep-once` only, before the gone-strike gate: wait until presence's check at start has
    /// answered (or failed), so its gone answer is counted this one cycle. Returns at once afterwards.
    pub async fn settle_presence(&mut self) {
        self.presence.settle_first_check().await;
    }

    // ---- calls from inside the sweep and the command drain ------------------------------------------

    /// `bridges.threadWaitState(threadId)`, for the Plan-picker nets.
    pub async fn thread_wait_state(&mut self, thread_id: &SessionId) -> ThreadWaitState {
        self.bridge.thread_wait_state(thread_id).await
    }

    /// `bridges.interruptTurn(threadId, turnId)`, for the `interrupt-session` command.
    pub async fn interrupt_turn(
        &mut self,
        thread_id: &SessionId,
        turn_id: &str,
    ) -> InterruptResult {
        self.bridge.interrupt_turn(thread_id, turn_id).await
    }

    /// `lanHintPublisher.take(lanConfigFor(config))`: the sealed host hint to append to THIS watchdog
    /// POST as its last key `lanHint`, or `None` (unchanged and not due). Every `Some` must be followed by
    /// exactly one [`Services::settle_lan_hint`].
    pub fn take_lan_hint(&mut self, lan_config: Option<&Config>) -> Option<String> {
        self.lan.take_hint(lan_config)
    }

    /// `lanHintPublisher.settle(delivered)`: what became of the hint the last POST carried.
    pub fn settle_lan_hint(&mut self, delivered: bool) {
        self.lan.settle_hint(delivered);
    }

    /// `lanHintPublisher.due(lanConfig)`: has the worker never seen this listener's hint (the sweep then
    /// sends the one-shot greet beat that carries it)?
    ///
    /// `&mut self` (changed in M7): asking may refresh the 5 s interface cache, as in TypeScript.
    pub fn lan_hint_due(&mut self, lan_config: Option<&Config>) -> bool {
        self.lan.hint_due(lan_config)
    }

    /// `lanAnswerStore.put(requestId, answerBlob, now)` from Open on Mac's TUI-picker release: `true`
    /// only when this answer was newly stored (first writer wins).
    pub fn store_lan_answer(&mut self, request_id: &str, answer_blob: &str, now_ms: i64) -> bool {
        self.lan.store_answer(request_id, answer_blob, now_ms)
    }

    /// The phone's `usage-refresh` (NOM-309): ask the usage collector for a fresh read and upload now.
    /// `false` when the collector is off (`NOMO_NO_SERVICES=usage`, or no HTTP client). A refresh already
    /// waiting absorbs this one.
    pub fn usage_refresh(&self) -> bool {
        self.usage.refresh()
    }

    /// The phone's `activity-refresh`: a scan and an upload now, changed or not. `false` when the activity loop
    /// is off (`NOMO_NO_SERVICES=activity`). A refresh already waiting absorbs this one.
    pub fn activity_refresh(&self) -> bool {
        self.activity.refresh()
    }

    /// The idle grace is up: is the activity loop still busy with the last scan and upload before the helper
    /// stops? The first call starts it; the loop then goes on, sweeping, and asks again until this says no
    /// (at most [`ACTIVITY_LAST_WAIT`]). Without it the work since the last upload waits for the next session
    /// to start a helper. Waits at most [`ACTIVITY_LAST_POLL`] itself, so a quick one ends the helper at once.
    pub async fn last_activity_upload_runs(&mut self) -> bool {
        self.activity.last_cycle_runs().await
    }

    /// The helper is in use again: its next idle stop gets a last upload of its own.
    pub fn not_stopping(&mut self) {
        self.activity.last = None;
    }

    /// The pairing appeared or changed: the usage collector works out its wait again at once. An unpaired
    /// collector sleeps its whole 15-minute wake, so without this the first reading after pairing waited
    /// up to that long. Forces nothing: the read gap and cadences hold, and a new pairing's upload is due
    /// on its own (`usage::upload_due`).
    pub fn usage_recheck(&self) {
        self.usage.recheck();
    }

    /// `focusTerminalForPid(pid, { context })`: raise the window of a located TUI.
    pub async fn focus_terminal(&mut self, pid: Pid, request: &FocusRequest<'_>) -> FocusResult {
        self.focus.focus(pid, request).await
    }

    // ---- teardown ----------------------------------------------------------------------------------

    /// `shutdown()`'s service half: stop the bridge's proxy child and close the LAN socket. Idempotent:
    /// reached from an ownership loss, the `finally`, and the signal handler.
    pub fn shutdown(&mut self) {
        self.bridge.shutdown();
        self.lan.stop();
        if let Some(socket) = self.cmd_socket.as_mut() {
            socket.stop();
        }
    }

    /// The `finally`'s timers: stop the activity loop, then stop presence. `clear_presence` is asked
    /// right before presence's last POST (`idleExit && !successorHoldsPidfile()`): only an idle exit with
    /// no successor clears the server's "coding" copy. Bounded by presence's own 5 s timeout.
    pub async fn stop_timers(&mut self, clear_presence: &dyn Fn() -> bool) {
        self.stop_state_writers().await;
        self.presence.stop(clear_presence).await;
    }

    /// Stop the services whose state files only the pidfile guards: the activity loop, waiting for the
    /// cycle in flight (bounded by [`ACTIVITY_STOP_WAIT`]), and the usage collector, whose read in flight is
    /// killed with its process group. Every exit calls this BEFORE it hands the pidfile back (NOM-261): the
    /// pidfile is what keeps one writer on `activity-days.json` and `usage-state.json` (and one usage child
    /// per computer), and a cycle still running after the release wrote alongside the successor's own.
    /// Idempotent.
    pub async fn stop_state_writers(&mut self) {
        self.activity.stop().await;
        self.usage.stop().await;
    }
}

// ================================================================================================
// The service bodies. Each struct and impl below is OWNED BY M7 (LAN, bridge, presence, focus) or M8
// (activity). Today each is the no-op TypeScript runs when the service is disabled.
// ================================================================================================

/// OWNED BY M7: the LAN listener (`createLanListener`, `lan/listener.rs`) and the sealed host-hint publisher
/// (`createLanHintPublisher`, `lan/hint.rs`). `None` = off (`NOMO_NO_SERVICES=lan`, or no HTTP client): no
/// socket, no hint, no answer store.
#[derive(Debug, Default)]
struct LanService(Option<LanParts>);

#[derive(Debug)]
struct LanParts {
    listener: crate::lan::listener::LanListener,
    hint: crate::lan::hint::LanHint,
    clock: crate::base::clock::Clock,
}

impl LanService {
    fn start(
        env: ServiceEnv<'_>,
        disabled: bool,
        lan_commands: mpsc::Sender<LanCommand>,
        relay: Option<&RelayClient>,
        answers: &AnswerStore,
    ) -> Self {
        use crate::lan::listener::{
            LanListener, LanTrace, ListenerDeps, ListenerOptions, cc_sessions_dir,
        };
        let Some(relay) = relay.filter(|_| !disabled) else {
            return LanService(None);
        };
        let home = crate::base::paths::process_env("HOME");
        let listener = LanListener::start(
            ListenerOptions::production(env.paths, env.seams, cc_sessions_dir(home.as_deref())),
            ListenerDeps {
                answers: answers.share(),
                commands: lan_commands,
                relay: relay.clone(),
            },
        );
        let hint = crate::lan::hint::LanHint::new(
            listener.address_watch(),
            env.seams.time_scale,
            LanTrace::new(env.paths.session_trace(), env.seams.clock),
        );
        LanService(Some(LanParts {
            listener,
            hint,
            clock: env.seams.clock,
        }))
    }
    fn sync(&mut self, config: Option<&Config>) {
        if let Some(lan) = self.0.as_mut() {
            lan.listener.sync(config);
        }
    }
    fn take_hint(&mut self, lan_config: Option<&Config>) -> Option<String> {
        let lan = self.0.as_mut()?;
        lan.hint.take(lan_config, lan.clock.now())
    }
    fn settle_hint(&mut self, delivered: bool) {
        if let Some(lan) = self.0.as_mut() {
            lan.hint.settle(delivered);
        }
    }
    fn hint_due(&mut self, lan_config: Option<&Config>) -> bool {
        self.0
            .as_mut()
            .is_some_and(|lan| lan.hint.due(lan_config, lan.clock.now()))
    }
    fn store_answer(&mut self, request_id: &str, answer_blob: &str, now_ms: i64) -> bool {
        self.0
            .as_ref()
            .is_some_and(|lan| lan.listener.store_answer(request_id, answer_blob, now_ms))
    }
    fn stop(&mut self) {
        if let Some(lan) = self.0.as_mut() {
            lan.listener.stop();
        }
    }
}

/// OWNED BY M7: the Codex remote-input bridge supervisor (`createBridgeSupervisor`,
/// `codex_bridge/supervisor.rs`). With `NOMO_NO_SERVICES=bridge` the supervisor still runs, with a probe
/// that always says "no daemon" and no daemon start, exactly as TypeScript passes it (so `daemon_down`
/// reads true while paired, there too). `None` when no HTTP client could be built, and always on Windows.
#[derive(Debug, Default)]
struct BridgeService(Option<crate::codex_bridge::supervisor::BridgeSupervisor>);

/// The Codex bridge runs only where Codex's app-server control socket can exist: a Unix socket. On Windows
/// (Codex comes after 2.5.8) a supervisor would find no socket every cycle and run `codex app-server daemon
/// start` every cooldown: a daemon nothing can use that outlives the helper, a pattern antivirus scores as
/// hostile, and a `cxbridge:down` breadcrumb for an outage that is not one. No supervisor at all: never down,
/// never started, every Codex wait and interrupt reads "unavailable".
const BRIDGE_ON_THIS_SYSTEM: bool = cfg!(unix);

impl BridgeService {
    fn start(
        env: ServiceEnv<'_>,
        disabled: bool,
        relay: Option<&RelayClient>,
        answers: &AnswerStore,
    ) -> Self {
        BridgeService(relay.filter(|_| BRIDGE_ON_THIS_SYSTEM).map(|relay| {
            crate::codex_bridge::supervisor::BridgeSupervisor::start(
                env.paths,
                env.seams,
                disabled,
                relay.clone(),
                answers.share(),
            )
        }))
    }
    async fn sync(&mut self, config: Option<&Config>) {
        if let Some(bridge) = self.0.as_mut() {
            bridge.sync(config).await;
        }
    }
    fn daemon_down(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(crate::codex_bridge::supervisor::BridgeSupervisor::daemon_down)
    }
    async fn thread_wait_state(&mut self, thread_id: &SessionId) -> ThreadWaitState {
        match self.0.as_mut() {
            Some(bridge) => bridge.thread_wait_state(thread_id).await,
            None => ThreadWaitState::Unavailable,
        }
    }
    async fn interrupt_turn(&mut self, thread_id: &SessionId, turn_id: &str) -> InterruptResult {
        match self.0.as_mut() {
            Some(bridge) => bridge.interrupt_turn(thread_id, turn_id).await,
            None => InterruptResult::Unavailable,
        }
    }
    fn shutdown(&mut self) {
        if let Some(bridge) = self.0.as_mut() {
            bridge.shutdown();
        }
    }
}

/// OWNED BY M7: the presence loop (`startPresenceLoop`, `presence.rs`). `None` = off (disabled, or no
/// HTTP client): no ping, never gone.
#[derive(Debug, Default)]
struct PresenceService(Option<crate::presence::Presence>);

impl PresenceService {
    fn start(env: ServiceEnv<'_>, disabled: bool, relay: Option<&RelayClient>) -> Self {
        match relay {
            Some(relay) if !disabled => PresenceService(Some(crate::presence::Presence::start(
                env.paths,
                env.seams,
                relay.clone(),
                std::path::PathBuf::from(crate::base::paths::codex_home(
                    &crate::base::paths::process_env,
                )),
            ))),
            _ => PresenceService(None),
        }
    }
    fn take_gone(&mut self) -> Option<PairingId> {
        self.0
            .as_mut()
            .and_then(crate::presence::Presence::take_gone)
    }
    async fn settle_first_check(&mut self) {
        if let Some(presence) = self.0.as_mut() {
            presence.first_check_done().await;
        }
    }
    async fn stop(&mut self, clear_presence: &dyn Fn() -> bool) {
        if let Some(presence) = self.0.as_mut() {
            presence.stop(clear_presence).await;
        }
    }
}

/// OWNED BY M8: the activity loop (`startActivityLoop`): a full cycle at once and every hour, and every
/// minute a look at `config.json` for a re-pair under this helper (`pair` does not restart a same-build
/// helper), which re-sends the rows on disk without a scan. Overlapping runs are skipped. A cycle is
/// blocking work (files, SQLite) and runs on `spawn_blocking`, off the sweep's path.
///
/// Its one upload runs on a runtime of its own ([`crate::wire::relay::send_blocking`], as `reset`'s), never
/// on this helper's (NOM-261). A stopping helper does not wait for a cycle, but dropping its runtime does:
/// the blocking pool is joined after the runtime's I/O and timers are shut down. An upload made through the
/// helper's runtime was cut off there (its answer lost, so the summary went up again at the next start),
/// and one begun after it (a scan that outlived the stop) polled a timer of a shut-down runtime, a panic.
/// On its own runtime the upload in flight finishes (bounded by its 15 s timeout) and its stamp is saved.
#[derive(Debug, Default)]
struct ActivityService {
    task: Option<tokio::task::JoinHandle<()>>,
    /// Shared with the blocking thread a cycle runs on (the only cross-thread state): set on stop, so an
    /// exiting helper never waits for a whole scan.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Wakes the loop out of its wait between cycles on stop (a stored permit if it is mid-cycle).
    wake: std::rc::Rc<tokio::sync::Notify>,
    /// The phone's refresh, one waiting at most.
    refresh: Option<mpsc::Sender<()>>,
    /// Asks for the last cycle before an idle stop; the loop answers when it is over.
    ask_last: Option<mpsc::Sender<oneshot::Sender<()>>>,
    /// That last cycle, once asked for; `None` while the helper is in use.
    last: Option<LastCycle>,
}

/// The last cycle before an idle stop.
#[derive(Debug)]
enum LastCycle {
    Running {
        /// Answered (or dropped) by the loop when the cycle is over.
        over: oneshot::Receiver<()>,
        /// Not waited for past this.
        until: tokio::time::Instant,
    },
    Over,
}

/// What the activity loop is asked for from outside its own timers.
#[derive(Debug)]
struct ActivityAsks {
    refresh: mpsc::Receiver<()>,
    last: mpsc::Receiver<oneshot::Sender<()>>,
}

/// How long an idle helper stays for its last cycle. It holds nothing up meanwhile: a signal or a new session
/// is served as ever. Past it the stop's own wait ([`ACTIVITY_STOP_WAIT`]) ends the cycle.
const ACTIVITY_LAST_WAIT: std::time::Duration = std::time::Duration::from_secs(120);
/// How long one look at it waits.
const ACTIVITY_LAST_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a stopping helper waits for the activity cycle in flight: its scan ends at the next file (the
/// stop flag) and saves; an upload already sent gets its whole timeout. Past it the loop is aborted and the
/// blocking thread left to finish on its own.
// ponytail: a cycle stuck past this (a 15 s upload plus a slow save) can still write after the release;
// a lock on the state files would close that, should it ever be seen.
const ACTIVITY_STOP_WAIT: std::time::Duration =
    crate::activity::upload::UPLOAD_TIMEOUT.saturating_add(std::time::Duration::from_secs(5));

impl ActivityService {
    fn start(env: ServiceEnv<'_>, disabled: bool) -> Self {
        let mut service = ActivityService::default();
        if !disabled {
            // The loop task owns its own copies: it outlives this call (paths and seams are small).
            let (paths, seams) = (env.paths.clone(), env.seams.clone());
            let stop = std::sync::Arc::clone(&service.stop);
            let wake = std::rc::Rc::clone(&service.wake);
            let (refresh_tx, refresh) = mpsc::channel(1);
            let (last_tx, last) = mpsc::channel(1);
            service.refresh = Some(refresh_tx);
            service.ask_last = Some(last_tx);
            let asks = ActivityAsks { refresh, last };
            service.task = Some(tokio::task::spawn_local(activity_loop(
                paths, seams, stop, wake, asks,
            )));
        }
        service
    }

    fn refresh(&self) -> bool {
        nudge(self.refresh.as_ref())
    }

    /// [`Services::last_activity_upload_runs`].
    async fn last_cycle_runs(&mut self) -> bool {
        use tokio::time::{Instant, timeout_at};
        if self.last.is_none() {
            let (answer, over) = oneshot::channel();
            let asked = self
                .ask_last
                .as_ref()
                .is_some_and(|tx| tx.try_send(answer).is_ok());
            self.last = Some(if asked {
                LastCycle::Running {
                    over,
                    until: Instant::now() + ACTIVITY_LAST_WAIT,
                }
            } else {
                LastCycle::Over
            });
        }
        let Some(LastCycle::Running { over, until }) = self.last.as_mut() else {
            return false;
        };
        let look = (Instant::now() + ACTIVITY_LAST_POLL).min(*until);
        if timeout_at(look, over).await.is_err() && Instant::now() < *until {
            return true;
        }
        self.last = Some(LastCycle::Over);
        false
    }

    async fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.wake.notify_one();
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(ACTIVITY_STOP_WAIT, &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
    }
}

/// What a cycle of the activity loop does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivityRun {
    /// Scan, upload when due.
    Full,
    /// A re-pair: send the rows on disk, no scan.
    Resend,
    /// The phone asked: scan, upload whatever changed or not.
    Refresh,
    /// The helper is about to stop: scan, upload what changed.
    Last,
}

/// The loop of [`ActivityService`]: the timers, the [`crate::activity::upload::LoopState`] decisions,
/// one cycle at a time.
async fn activity_loop(
    paths: StatePaths,
    seams: Seams,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wake: std::rc::Rc<tokio::sync::Notify>,
    mut asks: ActivityAsks,
) {
    use crate::activity::upload::{KICK_EVERY_MS, LoopState, TICK_EVERY_MS};
    use crate::base::seams::scaled;
    let every = |ms: f64| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a scaled interval is a positive whole number of ms, at most an hour"
        )]
        let ms = scaled(ms, seams.time_scale) as u64;
        std::time::Duration::from_millis(ms)
    };
    let (kick_every, repair_every) = (every(KICK_EVERY_MS), every(TICK_EVERY_MS));
    let mut decide = LoopState::default();
    let start = tokio::time::Instant::now();
    let (mut kick_at, mut repair_at) = (start, start + repair_every);
    let stopping = || stop.load(std::sync::atomic::Ordering::Relaxed);
    while !stopping() {
        let mut asked = None;
        // Dropped when this turn is over, whatever came of it: that is the answer.
        let mut last_answer = None;
        tokio::select! {
            () = tokio::time::sleep_until(kick_at.min(repair_at)) => {}
            () = wake.notified() => continue,
            Some(()) = asks.refresh.recv() => asked = Some(ActivityRun::Refresh),
            Some(answer) = asks.last.recv() => {
                asked = Some(ActivityRun::Last);
                last_answer = Some(answer);
            }
        }
        let now = tokio::time::Instant::now();
        let run = if let Some(run) = asked {
            decide
                .kick()
                .then(|| (crate::base::config::load_config(&paths), run))
        } else if now >= kick_at {
            kick_at += kick_every;
            decide.kick().then(|| {
                let config = crate::base::config::load_config(&paths);
                (config, ActivityRun::Full)
            })
        } else {
            repair_at += repair_every;
            let config = crate::base::config::load_config(&paths);
            decide
                .tick(config.as_ref().map(|c| c.pairing_id.as_str()))
                .map(|scan| {
                    let run = if scan {
                        ActivityRun::Full
                    } else {
                        ActivityRun::Resend
                    };
                    (config, run)
                })
        };
        let Some((config, run)) = run else { continue };
        let pairing = spawn_cycle(&paths, &seams, config, run, &stop)
            .await
            .ok()
            .flatten();
        decide.done(pairing.as_deref());
        // A timer that fired while the cycle ran found the loop busy and was skipped, as TypeScript's
        // interval callbacks were: the next one is at its own next period.
        let now = tokio::time::Instant::now();
        if asked.is_some() {
            kick_at = now + kick_every; // it was a full scan: the next is an hour on
        }
        while kick_at <= now {
            kick_at += kick_every;
        }
        while repair_at <= now {
            repair_at += repair_every;
        }
        drop(last_answer);
    }
}

/// One `runActivityCycle` on the blocking pool.
fn spawn_cycle(
    paths: &StatePaths,
    seams: &Seams,
    config: Option<Config>,
    run: ActivityRun,
    stop: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<Option<String>> {
    use crate::activity::upload::{Cycle, Gate, run_cycle};
    // Moved to the blocking thread: its own handles on the paths, the clock, the flag and the test gate.
    let (paths, clock) = (paths.clone(), seams.clock);
    let gates = seams.activity_gates.clone();
    let stop = std::sync::Arc::clone(stop);
    tokio::task::spawn_blocking(move || {
        let _paused = cycle_gate(gates.as_deref());
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far inside f64's exact range"
        )]
        let now = || clock.now().0 as f64;
        let roots = || crate::activity::Roots::from_env(&crate::base::paths::process_env);
        let cycle = Cycle {
            config: config.as_ref(),
            paths: &paths,
            roots: &roots,
            zone: &crate::activity::state::Zone::system,
            now: &now,
            scan: run != ActivityRun::Resend,
            gate: match run {
                ActivityRun::Full | ActivityRun::Resend => Gate::Due,
                ActivityRun::Refresh => Gate::Force,
                ActivityRun::Last => Gate::Changed,
            },
            stop: &stop,
        };
        run_cycle(&cycle, &mut crate::wire::relay::send_blocking);
        config.map(|c| c.pairing_id.as_str().to_owned())
    })
}

/// `NOMO_TEST_ACTIVITY_GATES` `cycle` (test seam), blocking (a cycle runs on the blocking pool): while
/// `<dir>/cycle` exists, wait (at most 10 s) with `<dir>/cycle.waiting` on disk; the marker goes when the
/// returned guard drops, at the end of the cycle.
fn cycle_gate(dir: Option<&std::path::Path>) -> Option<GateMarker> {
    let dir = dir?;
    let gate = dir.join("cycle");
    if !gate.exists() {
        return None;
    }
    let marker = dir.join("cycle.waiting");
    std::fs::write(&marker, "").ok()?;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while gate.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Some(GateMarker(marker))
}

/// The cycle gate's `.waiting` marker, removed when the cycle is over (test seam).
#[derive(Debug)]
struct GateMarker(std::path::PathBuf);

impl Drop for GateMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The usage collector (NOM-307, `usage/`): its own local task, sleeping between reads; a read runs one
/// locked-down child at a time on this runtime (`tokio::process`), never on the sweep's path. `refresh` is
/// the phone's fresh-read request; dropping it ends the loop. Stopping aborts the task, which drops a read
/// in flight and so kills its process group (`usage::sandbox`): no read is waited for.
#[derive(Debug, Default)]
struct UsageService {
    task: Option<tokio::task::JoinHandle<()>>,
    refresh: Option<mpsc::Sender<()>>,
    /// The pairing appeared or changed: wake the collector to work out its wait again (never a forced read).
    recheck: Option<mpsc::Sender<()>>,
}

impl UsageService {
    fn start(env: ServiceEnv<'_>, disabled: bool, relay: Option<&RelayClient>) -> Self {
        let Some(relay) = relay.filter(|_| !disabled) else {
            return UsageService::default();
        };
        // One slot each: a refresh (or recheck) while another waits is the same request.
        let (refresh, requests) = mpsc::channel(1);
        let (recheck, rechecks) = mpsc::channel(1);
        // The task owns its copies: it outlives this call (paths and seams are small, the client a handle).
        let collector =
            crate::usage::Collector::new(env.paths.clone(), env.seams.clone(), relay.clone());
        UsageService {
            task: Some(tokio::task::spawn_local(collector.run(requests, rechecks))),
            refresh: Some(refresh),
            recheck: Some(recheck),
        }
    }

    fn refresh(&self) -> bool {
        nudge(self.refresh.as_ref())
    }

    fn recheck(&self) {
        nudge(self.recheck.as_ref());
    }

    async fn stop(&mut self) {
        self.refresh = None;
        self.recheck = None;
        if let Some(task) = self.task.take() {
            task.abort();
            // Returns once the task (and the read it held) has been dropped.
            let _ = task.await;
        }
    }
}

/// Wake a service's loop through `tx`'s one slot: `false` only when it is off (no sender, or the task ended).
/// A full slot is a wake already waiting, which this one joins.
fn nudge(tx: Option<&mpsc::Sender<()>>) -> bool {
    tx.is_some_and(|tx| !matches!(tx.try_send(()), Err(mpsc::error::TrySendError::Closed(()))))
}

/// OWNED BY M7: "Open on Mac" (`focusTerminalForPid`, `focus.rs`). Blocking work (`osascript`, `herdr`,
/// up to 4 s each) runs on the blocking pool, never on the loop's thread. Writes no trace line of its own
/// (ledger row 917: production never wired `FocusDeps.trace`); the drain's `focus-terminal` line is the
/// only output.
#[derive(Debug)]
struct FocusService {
    host: crate::focus::SystemHost,
}

impl FocusService {
    fn start(env: ServiceEnv<'_>) -> Self {
        FocusService {
            host: crate::focus::SystemHost::new(env.seams),
        }
    }

    async fn focus(&mut self, pid: Pid, request: &FocusRequest<'_>) -> FocusResult {
        use crate::focus::{FocusContext, FocusOutcome, focus_terminal};
        let context = FocusContext::from_record(request.agent, request.session_id, request.record);
        // The blocking task owns its copies (it may outlive this future only if the runtime shuts down).
        let host = self.host.clone();
        let outcome =
            tokio::task::spawn_blocking(move || focus_terminal(pid, Some(&context), &host))
                .await
                // A focus task cannot panic (`panic = "abort"`); a cancelled one is TypeScript's outer catch.
                .unwrap_or(FocusOutcome::Failed(
                    crate::focus::FocusFailure::OsascriptFailed,
                ));
        match outcome {
            FocusOutcome::Focused { via, reason } => FocusResult::Focused {
                via: via.as_str(),
                reason: reason.map(crate::focus::HerdrReason::as_str),
            },
            FocusOutcome::Failed(failure) => FocusResult::Failed {
                reason: failure.as_str(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// The Codex bridge supervisor exists only where Codex's control socket (a Unix socket) can: on Windows the
    /// helper never starts one, so no `codex app-server daemon start` every cooldown and no `cxbridge:down`
    /// breadcrumb; elsewhere it runs as before.
    #[tokio::test(flavor = "current_thread")]
    async fn the_codex_bridge_runs_only_where_its_unix_socket_can() {
        let dir = TestDir::new("bridge-service");
        let paths = StatePaths::at(dir.path());
        let seams = Seams::from_env(&|_: &str| None);
        let relay = RelayClient::new().ok();
        assert!(relay.is_some(), "no HTTP client: the test proves nothing");
        let answers = AnswerStore::new(120_000, 8);
        let env = ServiceEnv {
            paths: &paths,
            seams: &seams,
        };
        let mut bridge = BridgeService::start(env, false, relay.as_ref(), &answers);
        assert_eq!(bridge.0.is_some(), cfg!(unix));
        assert!(!bridge.daemon_down());
        if cfg!(windows) {
            let thread = SessionId::parse("t").unwrap();
            assert_eq!(
                bridge.thread_wait_state(&thread).await,
                ThreadWaitState::Unavailable
            );
        }
        bridge.shutdown();
    }

    /// The last cycle before an idle stop is asked for once and waited for; a refresh reaches the loop. The
    /// test folder is unpaired, so no cycle scans or sends anything.
    #[tokio::test(flavor = "current_thread")]
    async fn the_activity_loop_answers_the_last_cycle_and_takes_refreshes() {
        let dir = TestDir::new("activity-last");
        let paths = StatePaths::at(dir.path());
        let seams = Seams::from_env(&|_: &str| None);
        let env = ServiceEnv {
            paths: &paths,
            seams: &seams,
        };
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let mut off = ActivityService::start(env, true);
                assert!(!off.last_cycle_runs().await, "nothing to wait for");
                assert!(!off.refresh());

                let mut on = ActivityService::start(env, false);
                assert!(on.refresh());
                assert!(on.refresh(), "one waiting absorbs the next");
                // Two short looks at most: an unpaired cycle ends at once.
                if on.last_cycle_runs().await {
                    assert!(!on.last_cycle_runs().await);
                }
                assert!(matches!(on.last, Some(LastCycle::Over)));
                assert!(!on.last_cycle_runs().await, "asked for once");
                on.stop().await;
                assert!(!on.refresh(), "the loop is gone");
            })
            .await;
    }
}
