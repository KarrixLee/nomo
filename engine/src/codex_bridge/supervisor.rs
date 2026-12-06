//! The Codex bridge supervisor: attach the remote-input bridge while a Codex app-server daemon is up,
//! notice when it is not, and try to bring it back (`cc-watchdog.ts` `createBridgeSupervisor`,
//! `withDeadline`, `codexBridgeDown`; `shared.ts` `codexAppServerSocketAvailable`/`State`,
//! `startCodexAppServerDaemon`; WDB-72..81).
//!
//! RECOVERY + HONESTY (2026-08-04): the daemon gate used to fail SILENTLY, and what it silently disables
//! is the ONLY path by which a phone can answer a Codex TUI `request_user_input`. So absence does two
//! things: it TRIES ONCE PER COOLDOWN to bring the daemon back (`codex app-server daemon start`, detached,
//! bounded, non-interactive, every failure traced), and it RAISES A BREADCRUMB ([`BridgeSupervisor::
//! daemon_down`], the `cxbridge:down` dbg tail) for as long as the socket is gone. Starting the daemon does
//! NOT rescue an already-running TUI (one started with no daemon hosts its conversation in-process and
//! never retro-attaches): the attempt buys the NEXT session, and no wording promises more.
//!
//! TWO WAYS TO LEARN THE DAEMON IS GONE (2026-08-09): a dead daemon can leave its socket FILE behind, so
//! the probe is a connect, never a stat; and the bridge's own [`CODEX_PROXY_STDOUT_ENDED`] means proxy
//! lost the control socket it exists to relay. Both raise the breadcrumb and arm the SAME cooldown-gated
//! restart, so the two signals together never attempt more starts than one alone.
//!
//! How the run loop drives it (M6's `helper/services.rs` contract):
//! - [`BridgeSupervisor::start`] once, after the pidfile claim (no await; spawns the supervisor task);
//! - `sync(config).await` every cycle (bounded by the 200 ms probe; all bridge IO is detached);
//! - [`BridgeSupervisor::daemon_down`] right after, to publish `cxbridge:down` for this cycle's blobs;
//! - `thread_wait_state` / `interrupt_turn` from the sweep and the command drain;
//! - [`BridgeSupervisor::shutdown`] at every teardown seam (idempotent), or
//!   [`BridgeSupervisor::shutdown_and_wait`] where the caller can give the retirement POSTs time.
//!
//! Bridge errors are traced from here (`{event:"bridge", error, msg}`), as `run()`'s sink did.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::base::clock::Clock;
use crate::base::config::{Config, PairingId, PcSecret};
use crate::base::json::js_number_text;
use crate::base::jsstr::utf16_prefix;
use crate::base::paths::{StatePaths, codex_home};
use crate::base::seams::{Seams, scaled};
use crate::base::trace::TraceFile;
use crate::crypto::SymmetricKey;
use crate::lan::answers::AnswerStore;
use crate::session::SessionId;
use crate::wire::relay::RelayClient;

use super::bridge::{BridgeHandle, ThreadWaitState, spawn_bridge};
use super::client::TurnInterruptResult;
use super::remote_input::RelayDeps;
use super::transport::CODEX_PROXY_STDOUT_ENDED;

/// How long a detached bridge operation may run before the supervisor stops waiting on it. Not a cancel:
/// the bridge and client keep their own retry; it bounds the supervisor's own bookkeeping.
pub const BRIDGE_OP_DEADLINE: Duration = Duration::from_secs(15);
/// Picker status is advisory; a slow daemon must not stretch the five-second sweep cadence.
pub const PLAN_PICKER_STATUS_QUERY_DEADLINE: Duration = Duration::from_secs(2);
/// How often a live bridge is RE-ARMED with `start()` again: the backstop for every parked state the
/// supervisor cannot observe (the give-up report is the prompt path). Nearly free on a ready client, and
/// it only runs while a daemon socket genuinely exists. Never scaled.
pub const BRIDGE_REARM_MS: f64 = 600_000.0;
/// At most ONE `codex app-server daemon start` per this window, counted from the LAUNCH (not the outcome),
/// so a slow or wedged start cannot let a second one in. Not a retry budget: the honest recovery for a
/// daemon that died hours ago is exactly "try again periodically". `NOMO_TIME_SCALE` shortens it.
pub const BRIDGE_DAEMON_START_COOLDOWN_MS: f64 = 300_000.0;
/// Ceiling on the presence probe's connect: a unix connect to a listening peer takes microseconds;
/// anything slower is a wedged daemon, which for "can the bridge attach now" reads as absent.
pub const CODEX_SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(200);
/// `codex app-server daemon start` (codex-cli 0.146.0, idempotent by contract). NOT `proxy`, which only
/// ATTACHES to an existing socket and fails when none is there.
pub const CODEX_DAEMON_START_ARGS: [&str; 3] = ["app-server", "daemon", "start"];
const CODEX_DAEMON_START_TIMEOUT: Duration = Duration::from_secs(8);
const CODEX_DAEMON_SOCKET_WAIT_MS: u64 = 4_000;
const CODEX_DAEMON_SOCKET_POLL_MS: u64 = 250;
/// The trace's `msg` cap (UTF-16 units, `message.slice(0, 200)`).
const BRIDGE_TRACE_MSG_MAX: usize = 200;

/// What the control socket IS right now. `Stale` is the case that cost a day: the file exists, nobody
/// listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SocketState {
    Live,
    Stale,
    Absent,
}

/// How the supervisor learned the daemon is gone; both drive the identical response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DownCause {
    #[serde(rename = "socket-unavailable")]
    SocketUnavailable,
    #[serde(rename = "proxy-stdout-ended")]
    ProxyStdoutEnded,
}

/// Everything the supervisor does to the outside world, so tests can stand in for it. Two
/// implementations: the real machine and the tests' fake.
pub trait Backend: Send + Sync + 'static {
    /// Is a daemon listening right now? Never fails: any error is "no".
    fn probe(&self) -> impl Future<Output = bool> + Send;
    /// Why the socket is unusable (once per outage, for its trace line).
    fn diagnose(&self) -> impl Future<Output = SocketState> + Send;
    /// Best-effort `codex app-server daemon start`; `true` only when the socket accepts afterwards.
    fn start_daemon(&self) -> impl Future<Output = bool> + Send;
    /// A bridge for this pairing, reporting into `deps.errors`.
    fn create(&self, deps: Arc<RelayDeps>) -> BridgeHandle;
    /// One `session-trace.log` line (local only).
    fn trace<E: Serialize>(&self, event: &E);
}

/// The real machine: the control socket under `$CODEX_HOME`, the `codex` binary on `PATH`, the helper's
/// session trace. `disabled` (`NOMO_NO_SERVICES=bridge`) behaves as a machine with no Codex daemon minus
/// the attempt to start one and minus the traces, exactly as TypeScript's disabled supervisor did.
#[derive(Debug)]
pub struct RealBackend {
    socket: PathBuf,
    trace_path: PathBuf,
    clock: Clock,
    disabled: bool,
}

#[derive(Serialize)]
struct DaemonStart {
    event: &'static str,
    outcome: &'static str,
    #[serde(rename = "waitedMs", skip_serializing_if = "Option::is_none")]
    waited_ms: Option<u64>,
}

/// `{event, outcome:"nonzero-exit", code, signal}`: both keys always present, `null` when unknown.
#[derive(Serialize)]
struct DaemonExit {
    event: &'static str,
    outcome: &'static str,
    code: Option<i32>,
    signal: Option<String>,
}

impl DaemonStart {
    fn outcome(outcome: &'static str) -> Self {
        Self {
            event: "codex-daemon-start",
            outcome,
            waited_ms: None,
        }
    }
}

/// `codexAppServerSocketAvailable`: a bounded CONNECT, closed at once (nothing sent or read). A stale
/// socket file refuses the connect, which is the whole point (a `stat` read that corpse as alive).
#[cfg(unix)]
pub async fn socket_accepts(path: &std::path::Path) -> bool {
    matches!(
        tokio::time::timeout(
            CODEX_SOCKET_PROBE_TIMEOUT,
            tokio::net::UnixStream::connect(path)
        )
        .await,
        Ok(Ok(_))
    )
}

/// [`socket_accepts`] on Windows: the Codex app-server control socket is a Unix socket, and the Codex bridge
/// is not built for Windows (Codex on Windows comes after 2.5.7), so it never accepts.
#[cfg(windows)]
#[expect(
    clippy::unused_async,
    reason = "the same signature as the Unix probe, which awaits a bounded connect"
)]
pub async fn socket_accepts(_path: &std::path::Path) -> bool {
    false
}

impl RealBackend {
    pub fn new(paths: &StatePaths, seams: &Seams, disabled: bool) -> Self {
        let home = codex_home(&|k: &str| std::env::var(k).ok());
        Self {
            socket: PathBuf::from(format!("{home}/app-server-control/app-server-control.sock")),
            trace_path: paths.session_trace(),
            clock: seams.clock,
            disabled,
        }
    }

    /// `startCodexAppServerDaemon`: non-interactive (stdio all null), never failing, traced. Exit 0 is not
    /// proof: only a socket that accepts within the bounded wait is.
    async fn run_daemon_start(&self) -> bool {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt as _;
        // Resolved on an absolute PATH entry (plan D86); a missing binary is the same spawn failure.
        let spawned = crate::base::program::find_program("codex", &crate::base::paths::process_env)
            .and_then(|codex| {
                tokio::process::Command::new(codex)
                    .args(CODEX_DAEMON_START_ARGS)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            });
        let Ok(mut child) = spawned else {
            self.trace(&DaemonStart::outcome("spawn-failed"));
            return false;
        };
        let status = match tokio::time::timeout(CODEX_DAEMON_START_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => status,
            Ok(Err(_)) => {
                self.trace(&DaemonStart::outcome("spawn-failed"));
                return false;
            }
            Err(_) => {
                if let Some(pid) = child.id() {
                    crate::base::procs::terminate(crate::base::procs::Pid(pid));
                }
                self.trace(&DaemonStart::outcome("timeout"));
                return false;
            }
        };
        if status.code() != Some(0) {
            #[cfg(unix)]
            let signal = status.signal().map(signal_text);
            #[cfg(windows)]
            let signal = None;
            self.trace(&DaemonExit {
                event: "codex-daemon-start",
                outcome: "nonzero-exit",
                code: status.code(),
                signal,
            });
            return false;
        }
        let mut waited = 0;
        loop {
            if self.probe().await {
                self.trace(&DaemonStart {
                    waited_ms: Some(waited),
                    ..DaemonStart::outcome("started")
                });
                return true;
            }
            if waited >= CODEX_DAEMON_SOCKET_WAIT_MS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(CODEX_DAEMON_SOCKET_POLL_MS)).await;
            waited += CODEX_DAEMON_SOCKET_POLL_MS;
        }
        self.trace(&DaemonStart {
            waited_ms: Some(CODEX_DAEMON_SOCKET_WAIT_MS),
            ..DaemonStart::outcome("no-socket")
        });
        false
    }
}

#[cfg(unix)]
fn signal_text(signal: i32) -> String {
    match signal {
        libc::SIGTERM => "SIGTERM".to_owned(),
        libc::SIGKILL => "SIGKILL".to_owned(),
        libc::SIGINT => "SIGINT".to_owned(),
        libc::SIGHUP => "SIGHUP".to_owned(),
        libc::SIGABRT => "SIGABRT".to_owned(),
        libc::SIGSEGV => "SIGSEGV".to_owned(),
        other => other.to_string(),
    }
}

impl Backend for RealBackend {
    async fn probe(&self) -> bool {
        !self.disabled && socket_accepts(&self.socket).await
    }

    async fn diagnose(&self) -> SocketState {
        if self.probe().await {
            return SocketState::Live;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt as _;
            match std::fs::metadata(&self.socket) {
                Ok(meta) if meta.file_type().is_socket() => SocketState::Stale,
                _ => SocketState::Absent,
            }
        }
        #[cfg(windows)]
        SocketState::Absent
    }

    async fn start_daemon(&self) -> bool {
        if self.disabled {
            return false;
        }
        self.run_daemon_start().await
    }

    fn create(&self, deps: Arc<RelayDeps>) -> BridgeHandle {
        spawn_bridge(deps)
    }

    fn trace<E: Serialize>(&self, event: &E) {
        if !self.disabled {
            TraceFile::new(self.trace_path.clone()).write(self.clock.now(), event);
        }
    }
}

/// The supervisor's timings (production values from [`Timings::from_seams`]; tests shorten them).
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    pub rearm: Duration,
    pub daemon_start_cooldown: Duration,
    /// For the trace's `recovery` text: the cooldown in ms exactly as TypeScript computed it.
    pub cooldown_ms: f64,
}

impl Timings {
    pub fn from_seams(seams: &Seams) -> Self {
        let cooldown_ms = scaled(BRIDGE_DAEMON_START_COOLDOWN_MS, seams.time_scale);
        Self {
            rearm: Duration::from_secs_f64(BRIDGE_REARM_MS / 1000.0),
            daemon_start_cooldown: Duration::from_secs_f64(cooldown_ms / 1000.0),
            cooldown_ms,
        }
    }
}

/// What a bridge needs that the run loop does not hand over each cycle.
#[derive(Debug)]
pub struct BridgeInputs {
    pub paths: StatePaths,
    pub seams: Seams,
    pub relay: RelayClient,
    pub answers: AnswerStore,
}

enum Msg {
    Unpaired(oneshot::Sender<()>),
    Paired {
        config: Arc<Config>,
        available: bool,
        ack: oneshot::Sender<()>,
    },
    Current(oneshot::Sender<Option<BridgeHandle>>),
    Shutdown(Option<oneshot::Sender<()>>),
}

/// The run loop's handle on the supervisor (the type M6's `BridgeService` holds).
pub type BridgeSupervisor = Supervisor<RealBackend>;

/// The run loop's handle: everything here returns promptly; bridge IO is detached in the task.
#[derive(Debug)]
pub struct Supervisor<B: Backend> {
    backend: Arc<B>,
    messages: mpsc::UnboundedSender<Msg>,
    daemon_down: watch::Receiver<bool>,
}

impl BridgeSupervisor {
    /// Start the supervisor task (no await). `disabled` = `NOMO_NO_SERVICES=bridge`.
    pub fn start(
        paths: &StatePaths,
        seams: &Seams,
        disabled: bool,
        relay: RelayClient,
        answers: AnswerStore,
    ) -> Self {
        let backend = RealBackend::new(paths, seams, disabled);
        Supervisor::with_backend(
            backend,
            Timings::from_seams(seams),
            BridgeInputs {
                paths: paths.clone(),
                seams: seams.clone(),
                relay,
                answers,
            },
        )
    }
}

impl<B: Backend> Supervisor<B> {
    pub fn with_backend(backend: B, timings: Timings, inputs: BridgeInputs) -> Self {
        let backend = Arc::new(backend);
        let (messages, rx) = mpsc::unbounded_channel();
        let (errors_tx, errors) = mpsc::unbounded_channel();
        let (down_tx, daemon_down) = watch::channel(false);
        let core = Core {
            backend: Arc::clone(&backend),
            timings,
            inputs,
            errors_tx,
            down_tx,
            bridge: None,
            pairing: None,
            last_start: None,
            parked: false,
            last_daemon_start: None,
            reported: None,
        };
        tokio::spawn(core.run(rx, errors));
        Self {
            backend,
            messages,
            daemon_down,
        }
    }

    /// One cycle: unpaired → tear down; paired with no daemon → tear down (never construct one, so a
    /// Claude-only machine never spawns `codex` at all), name the outage once, try a cooldown-gated
    /// start; paired with a daemon → (re)create on a pairing change, re-arm a parked/stale connection,
    /// else refresh subscriptions. Returns after the probe and the bookkeeping, never after bridge IO.
    pub async fn sync(&mut self, config: Option<&Config>) {
        let (ack, done) = oneshot::channel();
        let msg = match config {
            None => Msg::Unpaired(ack),
            Some(config) => Msg::Paired {
                config: Arc::new(duplicate_config(config)),
                available: self.backend.probe().await,
                ack,
            },
        };
        if self.messages.send(msg).is_ok() {
            let _ = done.await;
        }
    }

    /// Was the control socket missing on the last PAIRED sync (or did the bridge report the daemon's
    /// death since)? The `cxbridge:down` breadcrumb, published once per cycle by the run loop.
    pub fn daemon_down(&self) -> bool {
        *self.daemon_down.borrow()
    }

    async fn current(&self) -> Option<BridgeHandle> {
        let (reply, rx) = oneshot::channel();
        self.messages.send(Msg::Current(reply)).ok()?;
        rx.await.ok().flatten()
    }

    /// For an already-pending Plan picker only. Socket absence, bridge startup, protocol drift and the
    /// 2 s deadline all fail open to `Unavailable`; the hard marker TTL stays authoritative.
    pub async fn thread_wait_state(&mut self, thread_id: &SessionId) -> ThreadWaitState {
        let Some(bridge) = self.current().await else {
            return ThreadWaitState::Unavailable;
        };
        if !self.backend.probe().await {
            return ThreadWaitState::Unavailable;
        }
        tokio::time::timeout(
            PLAN_PICKER_STATUS_QUERY_DEADLINE,
            bridge.read_thread_wait_state(thread_id.as_str()),
        )
        .await
        .unwrap_or(ThreadWaitState::Unavailable)
    }

    /// The phone's "Interrupt" for a Codex turn. No probe: a bridge that is not ready answers
    /// `Unavailable` itself, and the deadline keeps a wedged proxy from pinning the command drain.
    pub async fn interrupt_turn(
        &mut self,
        thread_id: &SessionId,
        turn_id: &str,
    ) -> TurnInterruptResult {
        let Some(bridge) = self.current().await else {
            return TurnInterruptResult::Unavailable;
        };
        tokio::time::timeout(
            BRIDGE_OP_DEADLINE,
            bridge.interrupt_turn(thread_id.as_str(), turn_id),
        )
        .await
        .unwrap_or(TurnInterruptResult::Failed)
    }

    /// Final teardown (idempotent): stop the bridge, detached. The proxy child and the bridge's
    /// retirement POSTs finish in the background.
    pub fn shutdown(&mut self) {
        let _ = self.messages.send(Msg::Shutdown(None));
    }

    /// [`Self::shutdown`], resolving once the bridge's stop (its retirement POSTs) is done or its 15 s
    /// deadline passed: for a caller that can give live phone cards their retirement before exiting.
    pub fn shutdown_and_wait(&mut self) -> impl Future<Output = ()> + Send + 'static {
        let (tx, rx) = oneshot::channel();
        let sent = self.messages.send(Msg::Shutdown(Some(tx))).is_ok();
        async move {
            if sent {
                let _ = rx.await;
            }
        }
    }
}

/// An owned copy of the cycle's config for the bridge's tasks. `Config` deliberately has no `Clone`
/// (it carries secrets); this copies on purpose, into the same zeroize-on-drop types.
fn duplicate_config(config: &Config) -> Config {
    Config {
        url: config.url.clone(),
        pairing_id: config.pairing_id.clone(),
        pc_secret: PcSecret::new(config.pc_secret.expose()),
        e2e_key: SymmetricKey::from_array(*config.e2e_key.expose()),
        machine_name: config.machine_name.clone(),
    }
}

#[derive(Serialize)]
struct BridgeDown<'a> {
    event: &'static str,
    cause: DownCause,
    socket: SocketState,
    impact: &'static str,
    recovery: &'a str,
}

#[derive(Serialize)]
struct BridgeErrorLine<'a> {
    event: &'static str,
    error: &'static str,
    msg: &'a str,
}

/// The supervisor's state, owned by one task (TypeScript's closure variables).
struct Core<B: Backend> {
    backend: Arc<B>,
    timings: Timings,
    inputs: BridgeInputs,
    errors_tx: mpsc::UnboundedSender<String>,
    down_tx: watch::Sender<bool>,
    bridge: Option<BridgeHandle>,
    pairing: Option<PairingId>,
    last_start: Option<Instant>,
    /// The client told us it gave up reconnecting: re-arm on the very next sync.
    parked: bool,
    /// When the last daemon start was LAUNCHED (stamped before detaching, so the cooldown holds while
    /// an attempt is still in flight).
    last_daemon_start: Option<Instant>,
    /// Which signal already named the current outage: one trace line per outage, not one per error
    /// (the 2026-08-09 outage produced 240 identical error lines and no conclusion).
    reported: Option<DownCause>,
}

/// `detach`: bridge work off the caller's path, behind the 15 s deadline. Dropping the waiter at the
/// deadline does not cancel the work (it lives in the bridge's task), exactly like `withDeadline`.
fn detach<F: Future<Output = ()> + Send + 'static>(work: F) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = tokio::time::timeout(BRIDGE_OP_DEADLINE, work).await;
    })
}

impl<B: Backend> Core<B> {
    async fn run(
        mut self,
        mut messages: mpsc::UnboundedReceiver<Msg>,
        mut errors: mpsc::UnboundedReceiver<String>,
    ) {
        loop {
            tokio::select! {
                biased;
                Some(message) = errors.recv() => self.on_error(&message),
                msg = messages.recv() => {
                    let Some(msg) = msg else {
                        self.teardown();
                        return;
                    };
                    self.on_message(msg);
                }
            }
        }
    }

    fn set_down(&mut self, down: bool) {
        self.down_tx.send_replace(down);
    }

    fn on_message(&mut self, msg: Msg) {
        match msg {
            Msg::Unpaired(ack) => {
                self.teardown();
                self.set_down(false); // unpaired: there is no Codex row to be honest to
                self.reported = None;
                let _ = ack.send(());
            }
            Msg::Paired {
                config,
                available,
                ack,
            } => {
                self.on_paired(config, available);
                let _ = ack.send(());
            }
            Msg::Current(reply) => {
                let _ = reply.send(self.bridge.clone());
            }
            Msg::Shutdown(done) => {
                let stopping = self.teardown();
                if let Some(done) = done {
                    tokio::spawn(async move {
                        if let Some(stop) = stopping {
                            let _ = stop.await;
                        }
                        let _ = done.send(());
                    });
                }
            }
        }
    }

    fn on_paired(&mut self, config: Arc<Config>, available: bool) {
        if !available {
            // The daemon went away (or never existed): stop the bridge, keep the sweep running, and do NOT
            // stop there: name the outage once, try a bounded start, and raise the breadcrumb meanwhile.
            self.teardown();
            self.set_down(true);
            self.report_down(DownCause::SocketUnavailable);
            self.try_start_daemon();
            return;
        }
        self.set_down(false);
        self.reported = None; // the outage is over; a future one gets its own line
        if self.bridge.is_none() || self.pairing.as_ref() != Some(&config.pairing_id) {
            self.teardown();
            let pairing = config.pairing_id.clone();
            let deps = Arc::new(RelayDeps {
                config,
                relay: self.inputs.relay.clone(),
                answers: self.inputs.answers.share(),
                paths: self.inputs.paths.clone(),
                seams: self.inputs.seams.clone(),
                hold_pid: std::process::id(),
                errors: self.errors_tx.clone(),
            });
            let bridge = self.backend.create(deps);
            self.arm(&bridge);
            self.bridge = Some(bridge);
            self.pairing = Some(pairing);
            return;
        }
        let Some(bridge) = self.bridge.clone() else {
            return;
        };
        // A client that gave up stays OFF until start() again: re-arm it (the probe just proved a daemon
        // is there), and periodically anyway for the parked states we cannot observe.
        let stale = self
            .last_start
            .is_none_or(|at| at.elapsed() >= self.timings.rearm);
        if self.parked || stale {
            self.arm(&bridge);
            return;
        }
        detach(async move { bridge.refresh_subscriptions().await });
    }

    /// (Re-)arm the connection. `start()` on a ready client resolves at once and refreshes subscriptions.
    fn arm(&mut self, bridge: &BridgeHandle) {
        self.last_start = Some(Instant::now());
        self.parked = false;
        let bridge = bridge.clone();
        detach(async move {
            bridge.start().await;
        });
    }

    /// Drop the current bridge, stopping it detached (a wedged child must not stall the caller).
    fn teardown(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        self.pairing = None;
        self.parked = false;
        let dying = self.bridge.take()?;
        Some(detach(async move { dying.stop().await }))
    }

    /// One `codex-bridge-down` per outage, naming the signal, the socket's real state (`stale` = a dead
    /// daemon left its file behind) and what recovery can and cannot do. The diagnosis costs a second
    /// probe pass, so it runs off this task.
    fn report_down(&mut self, cause: DownCause) {
        if self.reported == Some(cause) {
            return;
        }
        self.reported = Some(cause);
        let backend = Arc::clone(&self.backend);
        let minutes = js_number_text(self.timings.cooldown_ms / 60_000.0);
        detach(async move {
            let socket = backend.diagnose().await;
            let recovery = format!(
                "codex app-server daemon start, at most once per {minutes}min; helps the NEXT codex session, never a running TUI"
            );
            backend.trace(&BridgeDown {
                event: "codex-bridge-down",
                cause,
                socket,
                impact: "codex request_user_input cannot be answered from the phone",
                recovery: &recovery,
            });
        });
    }

    /// Absent daemon → try to bring it back, at most once per cooldown, detached. The result is not acted
    /// on: the next sync's probe is the single source of truth.
    fn try_start_daemon(&mut self) {
        if self
            .last_daemon_start
            .is_some_and(|at| at.elapsed() < self.timings.daemon_start_cooldown)
        {
            return;
        }
        self.last_daemon_start = Some(Instant::now());
        self.backend.trace(&DaemonStart::outcome("attempt"));
        let backend = Arc::clone(&self.backend);
        tokio::spawn(async move {
            backend.start_daemon().await;
        });
    }

    /// The bridge's error sink: a give-up re-arms on the next sync, a proxy that lost the control socket
    /// is the daemon's death certificate (same cooldown as the probe path, so no combination of signals
    /// can produce a restart storm), then the trace line `run()`'s sink wrote.
    fn on_error(&mut self, message: &str) {
        if message.to_lowercase().contains("gave up") {
            self.parked = true;
        }
        if message.contains(CODEX_PROXY_STDOUT_ENDED) {
            self.set_down(true);
            self.report_down(DownCause::ProxyStdoutEnded);
            self.try_start_daemon();
        }
        self.backend.trace(&BridgeErrorLine {
            event: "bridge",
            error: "Error",
            msg: &utf16_prefix(message, BRIDGE_TRACE_MSG_MAX),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use crate::codex_bridge::bridge::Command;
    use serde_json::Value;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Fake {
        up: AtomicBool,
        starts: AtomicUsize,
        traces: Mutex<Vec<Value>>,
        bridges: Mutex<Vec<mpsc::UnboundedReceiver<Command>>>,
        /// The error sink every created bridge reports into.
        errors: Mutex<Option<mpsc::UnboundedSender<String>>>,
    }

    #[derive(Clone, Default)]
    struct FakeBackend(Arc<Fake>);

    impl Backend for FakeBackend {
        fn probe(&self) -> impl Future<Output = bool> + Send {
            std::future::ready(self.0.up.load(Ordering::SeqCst))
        }
        fn diagnose(&self) -> impl Future<Output = SocketState> + Send {
            std::future::ready(SocketState::Absent)
        }
        fn start_daemon(&self) -> impl Future<Output = bool> + Send {
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            std::future::ready(false)
        }
        fn create(&self, deps: Arc<RelayDeps>) -> BridgeHandle {
            *self.0.errors.lock().unwrap() = Some(deps.errors.clone());
            let (handle, rx) = BridgeHandle::test_pair();
            self.0.bridges.lock().unwrap().push(rx);
            handle
        }
        fn trace<E: Serialize>(&self, event: &E) {
            self.0
                .traces
                .lock()
                .unwrap()
                .push(serde_json::to_value(event).unwrap());
        }
    }

    impl Fake {
        fn traces(&self, event: &str) -> Vec<Value> {
            self.traces
                .lock()
                .unwrap()
                .iter()
                .filter(|t| t["event"] == event)
                .cloned()
                .collect()
        }
        /// The commands bridge `i` received so far, by name (replies are dropped: a bridge that never answers).
        fn commands(&self, i: usize) -> Vec<&'static str> {
            let mut bridges = self.bridges.lock().unwrap();
            let mut out = Vec::new();
            while let Ok(c) = bridges[i].try_recv() {
                out.push(match c {
                    Command::Start(_) => "start",
                    Command::Stop(_) => "stop",
                    Command::Refresh(_) => "refresh",
                    Command::WaitState(..) => "wait",
                    Command::InterruptTurn(..) => "interrupt",
                });
            }
            out
        }
    }

    fn config(pairing: &str) -> Config {
        Config {
            url: "http://127.0.0.1:9".to_owned(),
            pairing_id: PairingId::parse(pairing).unwrap(),
            pc_secret: PcSecret::new("s"),
            e2e_key: SymmetricKey::from_array([1; 32]),
            machine_name: None,
        }
    }

    const A: &str = "0123abcd0123abcd0123abcd0123abcd";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn supervisor(timings: Timings) -> (Supervisor<FakeBackend>, Arc<Fake>, TestDir) {
        let dir = TestDir::new("cx-sup");
        let root = dir.path().to_string_lossy().into_owned();
        let paths = StatePaths::from_env(&|k: &str| (k == "NOMO_CC_DIR").then(|| root.clone()));
        let backend = FakeBackend::default();
        let fake = Arc::clone(&backend.0);
        let inputs = BridgeInputs {
            paths,
            seams: Seams::from_env(&|_: &str| None),
            relay: RelayClient::new().unwrap(),
            answers: AnswerStore::default(),
        };
        (
            Supervisor::with_backend(backend, timings, inputs),
            fake,
            dir,
        )
    }

    fn timings(cooldown_ms: u64, rearm_ms: u64) -> Timings {
        Timings {
            rearm: Duration::from_millis(rearm_ms),
            daemon_start_cooldown: Duration::from_millis(cooldown_ms),
            cooldown_ms: 300_000.0,
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn cooldown_scales_and_the_recovery_text_uses_js_numbers() {
        let s = Seams::from_env(&|k: &str| (k == "NOMO_TIME_SCALE").then(|| "0.01".to_owned()));
        let t = Timings::from_seams(&s);
        assert_eq!(t.daemon_start_cooldown, Duration::from_secs(3));
        assert_eq!(js_number_text(t.cooldown_ms / 60_000.0), "0.05");
        assert_eq!(
            js_number_text(
                Timings::from_seams(&Seams::from_env(&|_: &str| None)).cooldown_ms / 60_000.0
            ),
            "5"
        );
        assert_eq!(t.rearm, Duration::from_secs(600));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unpaired_tears_down_and_never_touches_codex() {
        let (mut sup, fake, _dir) = supervisor(timings(60_000, 600_000));
        for _ in 0..3 {
            sup.sync(None).await;
        }
        settle().await;
        assert!(!sup.daemon_down());
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert!(fake.bridges.lock().unwrap().is_empty());
        assert!(fake.traces.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_absent_daemon_is_one_line_per_outage_and_one_start_per_cooldown() {
        let (mut sup, fake, _dir) = supervisor(timings(40, 600_000));
        let cfg = config(A);
        for _ in 0..5 {
            sup.sync(Some(&cfg)).await;
        }
        settle().await;
        assert!(sup.daemon_down());
        assert!(
            fake.bridges.lock().unwrap().is_empty(),
            "never constructed without a daemon"
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fake.traces("codex-daemon-start").len(), 1);
        let down = fake.traces("codex-bridge-down");
        assert_eq!(down.len(), 1);
        assert_eq!(down[0]["cause"], "socket-unavailable");
        assert_eq!(down[0]["socket"], "absent");
        assert_eq!(
            down[0]["recovery"],
            "codex app-server daemon start, at most once per 5min; helps the NEXT codex session, never a running TUI"
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
        sup.sync(Some(&cfg)).await;
        settle().await;
        assert_eq!(
            fake.starts.load(Ordering::SeqCst),
            2,
            "the next window allows one more"
        );
        // The daemon comes back: the outage ends, a bridge is built and armed.
        fake.up.store(true, Ordering::SeqCst);
        sup.sync(Some(&cfg)).await;
        settle().await;
        assert!(!sup.daemon_down());
        assert_eq!(fake.commands(0), ["start"]);
        // It goes away again: its own line, and the bridge is stopped.
        fake.up.store(false, Ordering::SeqCst);
        sup.sync(Some(&cfg)).await;
        settle().await;
        assert_eq!(fake.traces("codex-bridge-down").len(), 2);
        assert_eq!(fake.commands(0), ["stop"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn steady_state_refreshes_rearms_and_rebuilds_on_a_re_pair() {
        let (mut sup, fake, _dir) = supervisor(timings(40, 50));
        fake.up.store(true, Ordering::SeqCst);
        let a = config(A);
        sup.sync(Some(&a)).await;
        sup.sync(Some(&a)).await;
        sup.sync(Some(&a)).await;
        settle().await;
        assert_eq!(fake.commands(0), ["start", "refresh", "refresh"]);
        // Periodic re-arm.
        tokio::time::sleep(Duration::from_millis(60)).await;
        sup.sync(Some(&a)).await;
        settle().await;
        assert_eq!(fake.commands(0), ["start"]);
        // A parked client re-arms on the very next sync.
        let errors = fake.errors.lock().unwrap().clone().unwrap();
        errors
            .send("Codex app-server reconnect gave up after 10 consecutive failures".to_owned())
            .unwrap();
        settle().await;
        sup.sync(Some(&a)).await;
        settle().await;
        assert_eq!(fake.commands(0), ["start"]);
        // A re-pair stops the old bridge and builds a new one.
        sup.sync(Some(&config(B))).await;
        settle().await;
        assert_eq!(fake.commands(0), ["stop"]);
        assert_eq!(fake.commands(1), ["start"]);
        assert_eq!(
            fake.starts.load(Ordering::SeqCst),
            0,
            "no daemon start while the socket is up"
        );
        // Unpaired: torn down.
        sup.sync(None).await;
        settle().await;
        assert_eq!(fake.commands(1), ["stop"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_proxy_stdout_end_is_the_daemon_down_and_shares_the_cooldown() {
        let (mut sup, fake, _dir) = supervisor(timings(60_000, 600_000));
        fake.up.store(true, Ordering::SeqCst);
        let a = config(A);
        sup.sync(Some(&a)).await;
        settle().await;
        let errors = fake.errors.lock().unwrap().clone().unwrap();
        // An ordinary error is traced (cut at 200 units) and says nothing about the daemon.
        errors
            .send(format!(
                "Codex app-server sent invalid JSON {}",
                "x".repeat(300)
            ))
            .unwrap();
        settle().await;
        assert!(!sup.daemon_down());
        let line = &fake.traces("bridge")[0];
        assert_eq!(
            (line["error"].as_str(), line["msg"].as_str().map(str::len)),
            (Some("Error"), Some(200))
        );
        // stdout ended: breadcrumb now, one outage line, one start; the socket path inside the same
        // cooldown adds no start.
        errors.send(CODEX_PROXY_STDOUT_ENDED.to_owned()).unwrap();
        errors.send(CODEX_PROXY_STDOUT_ENDED.to_owned()).unwrap();
        settle().await;
        assert!(sup.daemon_down());
        fake.up.store(false, Ordering::SeqCst);
        sup.sync(Some(&a)).await;
        settle().await;
        let causes: Vec<Value> = fake
            .traces("codex-bridge-down")
            .iter()
            .map(|t| t["cause"].clone())
            .collect();
        assert_eq!(causes, ["proxy-stdout-ended", "socket-unavailable"]);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fake.traces("bridge").len(), 3);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn picker_queries_use_the_bridge_only_while_the_socket_is_up() {
        let (mut sup, fake, _dir) = supervisor(timings(60_000, 600_000));
        let thread = SessionId::parse("thread-1").unwrap();
        assert_eq!(
            sup.thread_wait_state(&thread).await,
            ThreadWaitState::Unavailable
        );
        assert_eq!(
            sup.interrupt_turn(&thread, "turn").await,
            TurnInterruptResult::Unavailable
        );
        fake.up.store(true, Ordering::SeqCst);
        sup.sync(Some(&config(A))).await;
        settle().await;
        let _ = fake.commands(0);
        // A bridge that never answers: the 2 s deadline (and the dropped reply) fail open.
        let (state, ()) = tokio::join!(sup.thread_wait_state(&thread), async {
            settle().await;
            let mut bridges = fake.bridges.lock().unwrap();
            if let Ok(Command::WaitState(t, reply)) = bridges[0].try_recv() {
                assert_eq!(t, "thread-1");
                let _ = reply.send(ThreadWaitState::WaitingOnUserInput);
            }
        });
        assert_eq!(state, ThreadWaitState::WaitingOnUserInput);
        fake.up.store(false, Ordering::SeqCst);
        assert_eq!(
            sup.thread_wait_state(&thread).await,
            ThreadWaitState::Unavailable
        );
        // Shutdown stops the bridge and is idempotent.
        sup.shutdown();
        sup.shutdown();
        settle().await;
        assert_eq!(fake.commands(0), ["stop"]);
        sup.shutdown_and_wait().await;
    }

    #[cfg(unix)] // Windows: a Unix socket, not built yet
    #[tokio::test(flavor = "current_thread")]
    async fn the_real_probe_is_a_connect_not_a_stat() {
        let dir = TestDir::new("cx-sock");
        let path = dir.path().join("s.sock");
        assert!(!socket_accepts(&path).await);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        assert!(socket_accepts(&path).await);
        drop(listener); // the file stays: a stale socket
        assert!(path.exists());
        assert!(!socket_accepts(&path).await);
    }

    /// WDB-72: `detach` (TypeScript's `withDeadline`) bounds bridge work at 15 s: work that never ends
    /// settles exactly at the deadline, work that finishes sooner settles the moment it does.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn detached_bridge_work_settles_at_the_fifteen_second_deadline() {
        let start = Instant::now();
        detach(std::future::pending()).await.unwrap();
        assert_eq!(
            start.elapsed(),
            Duration::from_secs(15),
            "never-ending work"
        );
        let start = Instant::now();
        detach(async {}).await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO, "fast work: at once");
        let start = Instant::now();
        detach(tokio::time::sleep(Duration::from_secs(3)))
            .await
            .unwrap();
        assert_eq!(
            start.elapsed(),
            Duration::from_secs(3),
            "slow work: when it ends"
        );
    }

    /// A supervisor over a bridge that is up and armed (its start command already taken).
    async fn armed() -> (Supervisor<FakeBackend>, Arc<Fake>, TestDir) {
        let (mut sup, fake, dir) = supervisor(timings(60_000, 600_000));
        fake.up.store(true, Ordering::SeqCst);
        sup.sync(Some(&config(A))).await;
        settle().await;
        assert_eq!(fake.commands(0), ["start"]);
        (sup, fake, dir)
    }

    /// Take the command bridge 0 received, KEEPING its reply sender alive: a bridge that never answers
    /// (dropping the sender would answer at once with the bridge's own fallback).
    async fn take_unanswered(fake: &Fake) -> Option<Command> {
        settle().await;
        fake.bridges.lock().unwrap()[0].try_recv().ok()
    }

    /// WDB-79: a pending-picker status query the bridge never answers fails open to `Unavailable` at the
    /// 2 s `PLAN_PICKER_STATUS_QUERY_DEADLINE`, never later.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_status_query_the_bridge_never_answers_is_unavailable_at_two_seconds() {
        let (mut sup, fake, _dir) = armed().await;
        let thread = SessionId::parse("thread-1").unwrap();
        let start = Instant::now();
        let (state, held) = tokio::join!(sup.thread_wait_state(&thread), take_unanswered(&fake));
        assert!(
            matches!(held, Some(Command::WaitState(..))),
            "the query reached the bridge"
        );
        assert_eq!(state, ThreadWaitState::Unavailable);
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    /// WDB-80: the phone's interrupt over a bridge that never answers is `Failed` at the 15 s
    /// `BRIDGE_OP_DEADLINE`, so a wedged proxy cannot pin the command drain.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_interrupt_the_bridge_never_answers_fails_at_fifteen_seconds() {
        let (mut sup, fake, _dir) = armed().await;
        let thread = SessionId::parse("thread-1").unwrap();
        let start = Instant::now();
        let (result, held) = tokio::join!(
            sup.interrupt_turn(&thread, "turn-1"),
            take_unanswered(&fake)
        );
        assert!(
            matches!(held, Some(Command::InterruptTurn(..))),
            "the interrupt reached the bridge"
        );
        assert_eq!(result, TurnInterruptResult::Failed);
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }
}
