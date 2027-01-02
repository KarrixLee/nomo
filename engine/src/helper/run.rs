//! The helper's lifecycle: start-up order, the 5 s loop, idle exit, signals (`cc-watchdog.ts` `run()`,
//! `:4651-4906`, and the entry's signal handlers). The order of every step below is the contract (plan
//! 3.7, facts "Sweep order"); `helper/sweep.rs` holds the per-record net order, and nothing else does.
//!
//! START (once):
//!   1. claim the pidfile (lose → exit 0, pidfile untouched)
//!   2. redact raw argv a pre-2.5.4 plugin left in the trace (NOM-242)
//!   3. Codex bridge supervisor → LAN listener            ([`Services::start`], M7)
//!   4. the courier: read the outbox once, watch it        (`outbox/courier.rs`)
//!   5. the Antigravity settle tick (10 s, scaled)          (`nets/antigravity_settle.rs`)
//!   6. activity loop → presence loop                       ([`Services::start_timers`], M8 / M7)
//!
//! ONE ITERATION (every `NOMO_POLL_MS`, default 5 s):
//!   1. ownership check (lost → retire: services and courier stopped, exit)
//!   2. load config (a mid-pairing config may complete under us)
//!   3. courier: re-create a dead watcher, then its safety-net scan
//!   4. bridge sync → 5. bridge down flag → 6. LAN re-key   (M7 hook points)
//!   7. paired: provisional reconcile, then discovery
//!   8. THE SWEEP (`sweep.rs`)
//!   9. paired: drain phone commands buffered on this cycle's responses
//!  10. gone-strike gate (sweep revoke or presence gone) → teardown at the limit
//!  11. unpaired: pending-pairing self-heal, else exit
//!  12. idle exit after `NOMO_IDLE_GRACE_MS` (30 min) with no session, an empty outbox and no Nomo Desktop,
//!      once a last activity scan has sent what changed
//!  13. wait for the next iteration, serving the settle tick and LAN commands meanwhile
//!
//! `--sweep-once` (plan 6.3) runs ONE iteration, drains the courier, and exits through the same teardown.
//!
//! SIGTERM/SIGINT: work in flight (a sweep, a net, a settle tick) runs on to the pause, at most 250 ms after
//! the signal, then the services stop and the pidfile is released (D92); a loop idle in its pause is
//! dropped at once.
//!
//! Every exit is code 0 with no output. State that is module-global in TypeScript lives in
//! [`HelperState`], owned by this loop; there are no statics.
//!
//! Threading: one current-thread runtime and one [`tokio::task::LocalSet`] (plan 3.3). The courier is its
//! own `spawn_local` actor, reached through channels and a `watch` snapshot; the only state shared across
//! tasks is the resend back-off, a `Copy` value in an `Rc<Cell<_>>` (no lock, cannot panic). Everything
//! else is owned here and passed down as `&mut`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::rc::Rc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::agents::antigravity::settle::RunStateCache;
use crate::base::clock::UnixMillis;
use crate::base::config::{self, Config, PairingId};
use crate::base::fsx;
use crate::base::paths::{StatePaths, process_env};
use crate::base::seams::{Seams, scaled};
use crate::base::tier;
use crate::base::trace::TraceFile;
use crate::outbox::courier::{Courier, CourierEnv};
use crate::session::SessionId;
use crate::session::record::Record;
use crate::wire::relay::RelayClient;

use super::cmd_socket::SOCKET_COMMAND_QUEUE_MAX;
use super::commands::{self, CommandState, SealedCommand};
use super::nets::pending_update::ResendBackoff;
use super::nets::snapshot::persisted_done_attempts;
use super::record_cache::RecordCache;
use super::services::{LAN_COMMAND_QUEUE_MAX, LanCommand, ServiceEnv, ServiceSinks, Services};
use super::{discover, nets, ownership, pairing_heal, sweep};

/// The QR's pending-pairing lifetime (`PAIRING_TTL_MS`), the worker's 10-minute pending KV TTL. Past it a
/// still-pending config can never complete, so the self-heal stops.
pub const PAIRING_TTL_MS: i64 = 600_000;

/// The Antigravity settle tick (`ANTIGRAVITY_SETTLE_TICK_MS`, scaled by `NOMO_TIME_SCALE`).
const ANTIGRAVITY_SETTLE_TICK_MS: f64 = 10_000.0;

/// How long the signal path waits before exiting, at least (`setTimeout(…, 250)` in the handler). It also
/// bounds how long work in flight at the signal may run on (D92).
const SIGNAL_EXIT_DELAY: Duration = Duration::from_millis(250);

/// Where the loop is, for the signal path (D92). `Waiting` = inside the pause's wait, nothing in flight:
/// the signal may drop the loop at once. `Working` = anything else (a sweep, a net, a settle tick). The
/// signal path sets `Stopping`, and the loop returns at its next pause instead of waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Working,
    Waiting,
    Stopping,
}

/// What is fixed for the life of the process.
#[derive(Debug)]
pub struct HelperEnv {
    pub paths: StatePaths,
    pub seams: Seams,
    /// The one HTTP client (warm connection for the nets' POSTs).
    pub relay: RelayClient,
    /// `session-trace.log`.
    pub trace: TraceFile,
    /// `--sweep-once`.
    pub sweep_once: bool,
    /// `--from-desktop`: Nomo Desktop started this helper (NOM-338), so its pidfile says so and the first hook
    /// replaces it once with a helper in the hook's environment (`ownership::ensure_decision`).
    pub from_desktop: bool,
    /// The state folder this helper started in ([`fsx::dir_id`]): see [`HelperEnv::state_folder_kept`].
    pub state_folder: Option<(u64, u64)>,
}

impl HelperEnv {
    /// The state folder is still the one this helper started in, and still passes the guard every entry
    /// passes at start (plan D93). The helper lives for days: a folder swapped under its name afterwards
    /// (another folder renamed into place, which takes write access to `~/.config`, as a group-writable
    /// `~/.config` gives the `staff` group) must not hand it a stranger's `config.json` or take its writes.
    /// Checked at the top of every iteration, with the pidfile, so such a swap ends the helper within one
    /// sweep. The guard also re-tightens a folder loosened meanwhile (D94).
    pub fn state_folder_kept(&self) -> bool {
        if self.state_folder.is_none() || fsx::dir_id(self.paths.root()) != self.state_folder {
            return false;
        }
        let Ok(opened) = self.paths.guard(self.seams.state_uid()) else {
            return false;
        };
        // Loosened and re-tightened while this helper ran (D98): said once, as a hook would.
        if !opened.is_empty() {
            self.paths.record_opened(self.now(), &opened);
            crate::hook::shim_upkeep::keep_shim_current(&process_env, true);
        }
        true
    }

    /// "Now", through the `NOMO_TEST_NOW_MS` seam.
    pub fn now(&self) -> UnixMillis {
        self.seams.clock.now()
    }

    /// One `session-trace.log` line (`traceSession`). Best-effort, local only.
    pub fn trace<E: serde::Serialize + ?Sized>(&self, event: &E) {
        self.trace.write(self.now(), event);
    }

    /// `POLL_MS`.
    pub fn poll_interval(&self) -> Duration {
        ms_duration(self.seams.poll_ms)
    }
}

/// Every piece of in-memory state the TypeScript helper keeps in module globals (facts part 7, "Module-
/// level mutable state"), owned by the loop. Each map states its bound.
#[derive(Debug)]
pub struct HelperState {
    /// `heartbeatAt`: last delivered heartbeat per session. BOUND: entries exist only for session files
    /// seen by the latest sweep ([`HelperState::prune_to`]); a removed session drops its entry.
    pub heartbeat_at: HashMap<SessionId, UnixMillis>,
    /// `doneAttemptsMem`: the corrective-done retry count's in-memory mirror (bound = max(disk, memory)),
    /// each count tied to the record episode it was made on ([`DoneAttempts`]). BOUND: as `heartbeat_at`.
    pub done_attempts: HashMap<SessionId, DoneAttempts>,
    /// `idleReapInFlight`: sessions the idle reap is sending a done for (the settle tick must not double it).
    /// BOUND: an entry lives only for the duration of one reap.
    pub idle_reap_in_flight: HashSet<SessionId>,
    /// `resendBackoff`: shared with the courier's held-`end` retries (same back-off clock), so it is a
    /// `Copy` value in an `Rc<Cell>`: one thread, no lock, no borrow that can fail.
    pub resend: Rc<Cell<ResendBackoff>>,
    /// `greetedPairingId`: the one-shot greet beat, claimed per pairing, owed per held-off session
    /// ([`sweep::GreetLedger`]). BOUND: its owed set is a subset of the latest sweep's listing.
    pub greet: sweep::GreetLedger,
    /// Whether approvals were paused here when a beat last told the relay (every POST's header says it).
    pub paused_told: Option<bool>,
    /// `waitingBeatAt`: the last delivered waiting-session beat (one clock for all waiting sessions).
    pub waiting_beat_at: Option<UnixMillis>,
    /// `codexBridgeDown`, published each cycle from the bridge supervisor (step 5).
    pub codex_bridge_down: bool,
    /// `runStateCache`: Antigravity's run-state snapshot per summaries database (the idle reap and the
    /// settle tick read it). BOUND: one entry per database path, two at most.
    pub agy_runs: RunStateCache,
    /// The phone-command buffer and its dedupe sets (`commandBuffer`, `executedCommandIds`,
    /// `seenCommandNonces`), each bounded (see `commands.rs`).
    pub commands: CommandState,
    /// The LAN listener's command queue (bounded at [`LAN_COMMAND_QUEUE_MAX`]); `None` outside `run`.
    pub lan_commands: Option<mpsc::Receiver<LanCommand>>,
    /// The command socket's queue (bounded at [`SOCKET_COMMAND_QUEUE_MAX`]); `None` outside `run`.
    pub socket_commands: Option<mpsc::Receiver<SealedCommand>>,
    /// The parsed session records, each reused only while its file is the same version (reconcile, the
    /// sweep and the settle tick). BOUND: pruned to the latest sweep's listing (`record_cache.rs`).
    pub records: RecordCache,
    /// The rows of an agent the app cannot draw yet. BOUND: as `records`, for their own folder.
    pub waiting: super::waiting::WaitingRows,
    /// The Cursor question tick (NOM-292). BOUND: one entry per live Cursor session
    /// (`agents/cursor_question.rs`).
    pub cursor_questions: nets::cursor_question::CursorQuestions,
    /// The dead holders' card resolves still owed a retry (`nets/hold_prune.rs`). BOUND: rebuilt by every
    /// sweep from the `.hold` markers it listed, each entry at most three sweeps.
    pub hold_resolves: nets::hold_prune::ResolveRetries,
    /// Phone messages and Interrupts on their way to Muse Code (`muse_work.rs`, which bounds them).
    pub muse: super::muse_work::MuseWork,
}

impl HelperState {
    pub fn new() -> Self {
        Self {
            heartbeat_at: HashMap::new(),
            done_attempts: HashMap::new(),
            idle_reap_in_flight: HashSet::new(),
            resend: Rc::new(Cell::new(ResendBackoff::default())),
            greet: sweep::GreetLedger::default(),
            paused_told: None,
            waiting_beat_at: None,
            codex_bridge_down: false,
            agy_runs: RunStateCache::default(),
            commands: CommandState::new(),
            lan_commands: None,
            socket_commands: None,
            records: RecordCache::default(),
            waiting: super::waiting::WaitingRows::default(),
            cursor_questions: nets::cursor_question::CursorQuestions::new(),
            hold_resolves: nets::hold_prune::ResolveRetries::default(),
            muse: super::muse_work::MuseWork::new(),
        }
    }

    /// The bound of the per-session maps: keep only sessions whose file the latest sweep listed. (A file
    /// deleted by a hook, `reset` or the sweep itself never comes back under the same throttle.)
    pub fn prune_to(&mut self, listed: &HashSet<SessionId>) {
        self.heartbeat_at.retain(|id, _| listed.contains(id));
        self.done_attempts.retain(|id, _| listed.contains(id));
    }

    /// `effectiveDoneAttempts`: the higher of the record's persisted counter and this process's mirror,
    /// the mirror counting only while the record is still the episode it was noted on (NOM-255).
    pub fn effective_done_attempts(&self, session_id: &SessionId, record: &Record) -> u32 {
        let episode = DoneAttempts::episode_of(record);
        let memory = self
            .done_attempts
            .get(session_id)
            .filter(|m| m.episode == episode)
            .map_or(0, |m| m.count);
        persisted_done_attempts(record).max(memory)
    }

    /// `noteDoneAttempt`: `attempts` failed tries on `record`'s episode.
    pub fn note_done_attempt(&mut self, session_id: &SessionId, record: &Record, attempts: u32) {
        let noted = DoneAttempts {
            count: attempts,
            episode: DoneAttempts::episode_of(record),
            retry_at: None,
        };
        self.done_attempts.insert(session_id.clone(), noted);
    }

    /// The done-debt net's slow back-off (NOM-264): the attempt just noted for this session is not
    /// retried before `at`.
    pub fn delay_done_retry(&mut self, session_id: &SessionId, at: UnixMillis) {
        if let Some(noted) = self.done_attempts.get_mut(session_id) {
            noted.retry_at = Some(at);
        }
    }

    /// May `record`'s done debt try again at `now`? Only a back-off noted on this same episode holds it
    /// off; a new episode (or a restarted helper) tries at once.
    pub fn done_retry_due(&self, session_id: &SessionId, record: &Record, now: UnixMillis) -> bool {
        let episode = DoneAttempts::episode_of(record);
        self.done_attempts
            .get(session_id)
            .filter(|m| m.episode == episode)
            .and_then(|m| m.retry_at)
            .is_none_or(|at| now >= at)
    }

    /// `clearDoneAttempts`.
    pub fn clear_done_attempts(&mut self, session_id: &SessionId) {
        self.done_attempts.remove(session_id);
    }
}

/// One session's in-memory count of failed corrective-done tries and the record episode it counts.
///
/// THE EPISODE IS THE RECORD'S `ts` (NOM-255). Three nets share this count (the done-debt net, the interrupt
/// net and the idle reap) and each bumps it on a failed try without touching `ts`. A hook rewrites the
/// record whole for every real event, with a new `ts` and no `doneAttempts`, so a count noted on an older
/// `ts` belongs to a finished episode and must not bound the new one. It used to: the done-debt net no
/// longer caps (D79), so a relay outage after a Stop left 5+ tries here, and the same session's next Esc
/// went straight to the interrupt net's cap (pinned done on the Mac, never sent, the phone on "working").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoneAttempts {
    count: u32,
    /// The bits of the record's numeric `ts` (`None`: no numeric `ts`), compared exactly.
    episode: Option<u64>,
    /// The done-debt net's own back-off for its slow tries (NOM-264): not before this instant.
    retry_at: Option<UnixMillis>,
}

impl DoneAttempts {
    fn episode_of(record: &Record) -> Option<u64> {
        record.number_field("ts").map(f64::to_bits)
    }
}

impl Default for HelperState {
    fn default() -> Self {
        Self::new()
    }
}

/// What a sweep-time net needs: the process facts, this cycle's (completed) config, the loop's state, the
/// services and the courier. Created once per cycle and passed down by `&mut`.
#[derive(Debug)]
pub struct Cycle<'a> {
    pub env: &'a HelperEnv,
    pub config: &'a Config,
    pub state: &'a mut HelperState,
    pub services: &'a mut Services,
    pub courier: &'a Courier,
}

/// The `cc-watchdog` entry after `setsid()`: run the helper to completion. Always 0.
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    // FIRST, leave the folder the spawning hook ran in: the agent's project, possibly a repository a
    // stranger wrote. The helper lives for days and runs programs; nothing it does may resolve against
    // that folder (security review F3, plan D86). It moves into its own state folder (the user's, 0700),
    // or `/` when that is missing. A relative state root is anchored before the move, so it still names the
    // folder the hook meant. A failure to move changes nothing else.
    let paths = StatePaths::from_env(&process_env).anchored();
    // The pidfile claim would create it anyway; made first so the move below and the folder identity the
    // helper keeps (`state_folder`, D93) name the folder it will really use.
    let _ = fsx::create_private_dir_all(paths.root());
    if std::env::set_current_dir(paths.root()).is_err() {
        // Windows: the profile folder (NOM-328), only an absolute one (an unset USERPROFILE reads as the text
        // `undefined`, a relative name); else `\`, the root of the drive it started on, never the folder
        // that started it.
        #[cfg(windows)]
        {
            let profile = std::path::PathBuf::from(crate::base::paths::home_text(&process_env));
            if !profile.is_absolute() || std::env::set_current_dir(&profile).is_err() {
                let _ = std::env::set_current_dir("\\");
            }
        }
        #[cfg(unix)]
        let _ = std::env::set_current_dir("/");
    }
    let args: Vec<OsString> = args.into_iter().collect();
    let sweep_once = args.iter().any(|a| a == "--sweep-once");
    let from_desktop = args.iter().any(|a| a == "--from-desktop");
    let seams = Seams::from_env(&process_env);
    let Ok(relay) = RelayClient::new() else {
        return 0;
    };
    let trace = TraceFile::new(paths.session_trace());
    let env = HelperEnv {
        state_folder: fsx::dir_id(paths.root()),
        paths,
        seams,
        relay,
        trace,
        sweep_once,
        from_desktop,
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 0;
    };
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, run(&env));
    0
}

/// `{event:"instance-lock",result:"none",why}`: this helper runs without `watchdog.lock` (NOM-338). One helper
/// still runs (the pidfile); Nomo Desktop only learns of its end later, from the state folder's doorbell.
#[derive(serde::Serialize)]
struct InstanceLockTrace<'a> {
    event: &'static str,
    result: &'static str,
    why: &'a str,
}

/// `{event:"helper-start",age_ms?,claim_ms,took_over,replaced?,from}`, once the claim is won: where a slow start
/// went. `age_ms` (process age by the kernel's start time, up to 1 s high) minus `claim_ms` is the time before
/// `run` (process creation, an antivirus scan of the exe, runtime set-up); `claim_ms` is the wait for an older
/// helper (`replaced`, its pid) to let go. `from`: `desktop` (`--from-desktop`) or `other` (a hook, a plugin
/// command, an update).
#[derive(serde::Serialize)]
struct StartTrace {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_ms: Option<u64>,
    claim_ms: u64,
    took_over: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    replaced: Option<u32>,
    from: &'static str,
}

/// `{event:"command-nonces",result:"empty",why}`: the replay set started empty (D85).
#[derive(serde::Serialize)]
struct NonceLoadTrace {
    event: &'static str,
    result: &'static str,
    why: &'static str,
}

/// How the loop ended, for the teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exit {
    /// Any exit but the idle one (presence is not cleared).
    Plain,
    /// The idle grace elapsed: the pidfile was handed back first, and presence is cleared on the way out
    /// unless a successor already holds the pidfile.
    Idle,
}

/// `run()` plus the entry's SIGTERM/SIGINT handler.
async fn run(env: &HelperEnv) {
    // Installed before anything else, like the entry's `process.on("SIGTERM")`.
    let mut signals = Signals::install(&env.paths);
    // Held to the end of `run`: on Windows the claim IS the single-instance lock.
    let claim_began = std::time::Instant::now();
    let Some(claim) =
        ownership::claim_single_instance(&env.paths.watchdog_pid(), env.from_desktop).await
    else {
        return; // another live helper owns the beat
    };
    env.trace(&StartTrace {
        event: "helper-start",
        age_ms: crate::base::procs::this_process_age_ms(),
        claim_ms: u64::try_from(claim_began.elapsed().as_millis()).unwrap_or(u64::MAX),
        took_over: claim.replaced.is_some(),
        replaced: claim.replaced.map(|pid| pid.0),
        from: if env.from_desktop { "desktop" } else { "other" },
    });
    if let Some(why) = &claim.lock_problem {
        env.trace.write(
            env.now(),
            &InstanceLockTrace {
                event: "instance-lock",
                result: "none",
                why,
            },
        );
    }
    // NOM-242: redact raw argv a pre-2.5.4 plugin left in the trace (once per start; no-op when clean).
    crate::base::trace::scrub_command_lines(&env.paths.session_trace());

    let (lan_tx, lan_rx) = mpsc::channel(LAN_COMMAND_QUEUE_MAX);
    let (socket_tx, socket_rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
    let service_env = ServiceEnv {
        paths: &env.paths,
        seams: &env.seams,
    };
    let mut services = Services::start(
        service_env,
        ServiceSinks {
            lan_commands: lan_tx,
            socket_commands: socket_tx,
        },
    );
    let mut state = HelperState::new();
    // The phone-command replay set survives a restart (plan D85). A missing or unreadable file starts
    // empty with one trace line; it never stops the helper.
    let (nonces, note) =
        super::command_nonces::CommandNonces::load(env.paths.command_nonces(), env.now());
    if let Some(note) = note {
        env.trace(&NonceLoadTrace {
            event: "command-nonces",
            result: "empty",
            why: note.as_str(),
        });
    }
    state.commands.seen_nonces = nonces;
    state.lan_commands = Some(lan_rx);
    state.socket_commands = Some(socket_rx);
    let mut courier = Courier::start(CourierEnv::new(env), Rc::clone(&state.resend)).await;
    services.start_timers(service_env);

    // Shared with the loop: a `Copy` value in an `Rc<Cell<_>>` on one thread (no lock, cannot panic).
    let phase = Rc::new(Cell::new(Phase::Working));
    let mut lane = Lane::new(env, Rc::clone(&phase));
    let outcome = {
        let mut run_loop =
            std::pin::pin!(lane.run_loop(env, &mut state, &mut services, &mut courier));
        match race(run_loop.as_mut(), signals.next()).await {
            Raced::First(exit) => Ended::Loop(exit),
            Raced::Second(()) => {
                let exit_at = tokio::time::Instant::now() + SIGNAL_EXIT_DELAY;
                // D92: TypeScript's handler leaves the iteration in flight running until its 250 ms exit
                // timer, so a POST the relay already answered still gets its record written. Dropping the
                // loop here lost that write (BS-WDB-02: the done delivered, the record still `start`).
                // Let the work in flight reach the pause (or the bound), then release and stop as below.
                if phase.get() == Phase::Working {
                    phase.set(Phase::Stopping);
                    let _ = tokio::time::timeout_at(exit_at, run_loop).await;
                }
                Ended::Signal(exit_at)
            }
        }
    };
    match outcome {
        Ended::Loop(exit) => {
            // finally (:4824-4840).
            let clear = || {
                exit == Exit::Idle && !ownership::successor_holds_pidfile(&env.paths.watchdog_pid())
            };
            services.shutdown();
            services.stop_state_writers().await; // before the release (NOM-261)
            ownership::release_single_instance(&env.paths.watchdog_pid());
            // Windows: a stop request naming this helper goes with it, however the loop ended.
            #[cfg(windows)]
            signals.clear_own_request();
            let ((), ()) = futures_join(services.stop_timers(&clear), courier.stop()).await;
        }
        Ended::Signal(exit_at) => {
            // The signal handler (:4853-4861): stop the children, release, then exit 250 ms after the signal
            // at the earliest, with the courier's last stats line (capped inside `stop`). Both come after the
            // work in flight (D92), and the LAN listener stops before the release: a successor waits for the
            // release (D91) and then rebinds the persisted LAN port, which must be free by then. The activity
            // cycle in flight is stopped and waited for before the release too: the pidfile is what keeps
            // one writer on `activity-days.json` (NOM-261).
            services.shutdown();
            services.stop_state_writers().await;
            ownership::release_single_instance(&env.paths.watchdog_pid());
            // Windows: the stop request this helper obeyed goes with it (never another process's).
            #[cfg(windows)]
            signals.clear_own_request();
            let ((), ()) = futures_join(courier.stop(), tokio::time::sleep_until(exit_at)).await;
        }
    }
}

/// Did the usage switch change since the cycle before? The first look only records it.
fn usage_switch_flipped(seen: &mut Option<bool>, off: bool) -> bool {
    seen.replace(off).is_some_and(|was| was != off)
}

/// Is `now` a pairing the cycle before did not have (unpaired → paired, or a new pairing id)? Remembers
/// `now`, copying the id only when it changed. A helper that starts paired answers yes once: harmless, the
/// collector only works out its wait again.
fn pairing_appeared(seen: &mut Option<PairingId>, now: Option<&PairingId>) -> bool {
    if seen.as_ref() == now {
        return false;
    }
    *seen = now.cloned();
    now.is_some()
}

/// How [`run`]'s loop ended: on its own, or by a signal (the deadline its exit waits for).
#[derive(Debug, Clone, Copy)]
enum Ended {
    Loop(Exit),
    Signal(tokio::time::Instant),
}

/// The loop's own state that is not the sweep's: clocks, the settle tick, and the LAN command receiver.
struct Lane {
    /// `fallbackDeadline`: bounds the self-heal of a pending config with no stamped `createdAt`.
    fallback_deadline: UnixMillis,
    /// `lastActiveMs`: the last time a sweep saw a session or the courier had work.
    last_active: UnixMillis,
    /// The config the settle tick uses (`tickConfig`): the latest loaded.
    tick_config: Option<Config>,
    next_settle: tokio::time::Instant,
    settle_every: Duration,
    /// Where the loop is, shared with the signal path (D92).
    phase: Rc<Cell<Phase>>,
    /// The usage switch (`no-usage`) as the last cycle saw it (step 9b).
    usage_off: Option<bool>,
    /// The pairing as the last cycle saw it (step 9c).
    usage_pairing: Option<PairingId>,
}

impl std::fmt::Debug for Lane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lane")
            .field("fallback_deadline", &self.fallback_deadline)
            .field("last_active", &self.last_active)
            .finish_non_exhaustive()
    }
}

/// Whether the loop goes on after a pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Stop(Exit),
}

impl Lane {
    fn new(env: &HelperEnv, phase: Rc<Cell<Phase>>) -> Self {
        let now = env.now();
        let settle_every = ms_duration(scaled(ANTIGRAVITY_SETTLE_TICK_MS, env.seams.time_scale));
        Self {
            fallback_deadline: UnixMillis(now.0 + PAIRING_TTL_MS),
            last_active: now,
            tick_config: None,
            next_settle: tokio::time::Instant::now() + settle_every,
            settle_every,
            phase,
            usage_off: None,
            usage_pairing: None,
        }
    }

    async fn run_loop(
        &mut self,
        env: &HelperEnv,
        state: &mut HelperState,
        services: &mut Services,
        courier: &mut Courier,
    ) -> Exit {
        loop {
            match self.iteration(env, state, services, courier).await {
                Flow::Continue => {}
                Flow::Stop(exit) => return exit,
            }
        }
    }

    /// One loop iteration, steps 1-13 of the module comment.
    async fn iteration(
        &mut self,
        env: &HelperEnv,
        state: &mut HelperState,
        services: &mut Services,
        courier: &mut Courier,
    ) -> Flow {
        // 1. A claim can be stolen or removed after start-up (upgrade takeover, reset, racing spawn), and the
        // folder holding it swapped (D93). An ownerless helper must not touch sessions or keep its proxy
        // child, LAN socket or courier.
        if !ownership::is_rightful_owner(&env.paths.watchdog_pid()) || !env.state_folder_kept() {
            services.shutdown();
            courier.stop().await;
            return Flow::Stop(Exit::Plain);
        }
        // 2. Also what the settle tick uses between sweeps (`tickConfig = config`).
        self.tick_config = config::load_config(&env.paths);
        // 3. The courier's safety-net read BEFORE the sweep: repairs a watch miss, retries a held end when
        // the back-off allows, deletes everything when unpaired, refreshes what `owns` answers.
        courier.ensure_watching();
        courier.scan().await;
        let pairing = self.tick_config.as_ref().map(|c| c.pairing_id.clone());
        // 4-6. The M7 hook points. Bridge work never sits on the sweep's path (its own deadline inside).
        services.bridge_sync(self.tick_config.as_ref()).await;
        state.codex_bridge_down = services.bridge_daemon_down();
        let lan_open = !tier::lan_blocked_by_free_mode(&env.paths);
        services.lan_sync(self.tick_config.as_ref().filter(|_| lan_open));
        // The command socket follows the LAN's free-tier rule: a free pairing receives no commands, and a
        // marker clearing (Pro again) changes nothing else, so it reopens here at once.
        services.cmd_socket_sync(self.tick_config.as_ref().filter(|_| lan_open));

        let result = match &self.tick_config {
            Some(config) => {
                let mut cx = Cycle {
                    env,
                    config,
                    state: &mut *state,
                    services: &mut *services,
                    courier: &*courier,
                };
                // 7. Reconcile first (retire any provisional whose real session reported), then discover,
                // so a just-surfaced provisional counts in `remaining` this same cycle.
                discover::reconcile_provisionals(&mut cx).await;
                discover::discover_live_sessions(&mut cx).await;
                // 8. (NOMO_TEST_COURIER_GATES `sweep`, a test seam: wait here while `<dir>/sweep` exists.)
                let gate = crate::outbox::courier::gate_wait_async(
                    env.seams.courier_gates.as_deref(),
                    "sweep",
                )
                .await;
                let result = sweep::sweep_with_waiting(&mut cx).await;
                drop(gate);
                // Right behind the sweep that just listed the live Cursor sessions (also the one tick a
                // `--sweep-once` run gets); then every 300 ms in the pause.
                nets::cursor_question::tick(&mut cx).await;
                // 9. Commands piggybacked on THIS cycle's responses, off the POST path.
                commands::drain(&mut cx).await;
                result
            }
            None => sweep::sweep_unpaired(env, state).await,
        };
        // 9b. The usage switch (`nomo usage on|off`, the Nomo Desktop menu, NOM-337): a flip reaches the phone
        // now, not at the collector's next wake (up to 15 min). The collector reads the switch itself.
        if usage_switch_flipped(&mut self.usage_off, fsx::flag_exists(&env.paths.no_usage())) {
            services.usage_refresh();
        }
        // 9c. The pairing appeared or changed (Nomo Desktop starts the helper before pairing completes): the
        // collector, asleep for its whole unpaired wake, works out its wait now (PC test, 9 Dec).
        if pairing_appeared(&mut self.usage_pairing, pairing.as_ref()) {
            services.usage_recheck();
        }
        // 10. The presence answer is taken every cycle (`presenceGoneFor = null`), whatever the sweep did.
        // `--sweep-once` has no next cycle to carry presence's first answer to: wait for it here (bounded by
        // its 5 s timeout), so a one-shot run sees what TypeScript's slower iteration sees by the time it
        // reaches this gate. The long-running helper never waits (a no-op after the first check).
        if env.sweep_once {
            services.settle_presence().await;
        }
        let presence_gone = services.take_presence_gone();
        let gone_for = match (&result, pairing) {
            (sweep::SweepResult::Revoked, Some(pairing)) => Some(pairing),
            _ => presence_gone,
        };
        let delivered = matches!(
            result,
            sweep::SweepResult::Done {
                delivered: true,
                ..
            }
        );
        let strikes = settle_gone_strikes(env, gone_for.as_ref(), delivered);
        if strikes == Strikes::Teardown
            && let Some(gone) = &gone_for
            && tier::remove_revoked_config(&env.paths, gone)
        {
            // Frames sealed for the gone pairing can never be delivered: the outbox goes with it.
            courier.drop_all().await;
            return Flow::Stop(Exit::Plain);
        }
        let remaining = match result {
            sweep::SweepResult::Done { remaining, .. } if strikes == Strikes::Ok => remaining,
            _ => return self.pause_or_stop(env, state, services, courier).await,
        };
        // 11.
        if self.tick_config.is_none() {
            return self.unpaired(env, state, services, courier).await;
        }
        // 12. A live session or an undelivered frame resets the idle clock: never exit with outbox work.
        // Nor while Nomo Desktop runs (NOM-338): paired (step 11 is behind us) and a live companion holds its
        // lock, so the usage collector and the activity summary keep running. Asked only once the grace is
        // up, so an idle helper with a companion probes one lock every `idle_grace_ms`, not every cycle.
        let now = env.now();
        let outbox_pending = courier.pending();
        let grace_up = f64_of(now.0 - self.last_active.0) >= env.seams.idle_grace_ms;
        if remaining > 0
            || outbox_pending > 0
            || grace_up && crate::desktop::companion_alive(&env.paths)
        {
            self.last_active = now;
            services.not_stopping();
        } else if grace_up {
            // First the work since the last activity upload, which would otherwise wait for the next session. The
            // loop goes on while it runs, so a signal, a new session and a phone command are served as ever.
            // `--sweep-once` has no next cycle to wait in.
            if !env.sweep_once && services.last_activity_upload_runs().await {
                return self.pause_or_stop(env, state, services, courier).await;
            }
            // Hand the pidfile back FIRST, then read the outbox one last time: a hook that confirmed us
            // re-checks the pidfile after writing its frame, so every frame is either on disk before this
            // read or written by a hook that finds the pidfile gone and spawns a successor (which drains
            // at start-up; couriers take a per-session lock, so running alongside is safe). The activity
            // cycle in flight goes first: its state files have no lock, only this pidfile (NOM-261).
            services.stop_state_writers().await;
            ownership::release_single_instance(&env.paths.watchdog_pid());
            courier.drain_for_exit().await;
            return Flow::Stop(Exit::Idle);
        }
        // 13.
        self.pause_or_stop(env, state, services, courier).await
    }

    /// Step 11, unpaired OR mid-pairing: self-heal a pending pairing through its window, else exit.
    async fn unpaired(
        &mut self,
        env: &HelperEnv,
        state: &mut HelperState,
        services: &mut Services,
        courier: &mut Courier,
    ) -> Flow {
        let Some(pending) = config::load_pending_config(&env.paths) else {
            // Nothing pending: no key to send with and nothing to heal. Exit NOW: lingering is how a
            // pre-rotation helper kept beating after an unpair/re-pair race.
            return Flow::Stop(Exit::Plain);
        };
        if pairing_heal::pending_pairing_expired(&pending, env.now(), self.fallback_deadline) {
            pairing_heal::remove_pending_config(&env.paths, &pending.pairing_id);
            return Flow::Stop(Exit::Plain);
        }
        match pairing_heal::self_heal_pairing(env, &pending).await {
            pairing_heal::Heal::Stop => Flow::Stop(Exit::Plain),
            pairing_heal::Heal::Cleanup => {
                pairing_heal::remove_pending_config(&env.paths, &pending.pairing_id);
                Flow::Stop(Exit::Plain)
            }
            pairing_heal::Heal::Continue => self.pause_or_stop(env, state, services, courier).await,
        }
    }

    /// The pause between iterations (`pauseOrStop`). Under `--sweep-once` there is no next iteration:
    /// drain the outbox and stop. Otherwise wait `POLL_MS`, running the Antigravity settle tick when it
    /// comes due and draining a LAN command the moment one arrives (`acceptLanCommand`'s immediate drain).
    async fn pause_or_stop(
        &mut self,
        env: &HelperEnv,
        state: &mut HelperState,
        services: &mut Services,
        courier: &mut Courier,
    ) -> Flow {
        if env.sweep_once {
            courier.drain_for_exit().await;
            return Flow::Stop(Exit::Plain);
        }
        let until = tokio::time::Instant::now() + env.poll_interval();
        let mut next_question = tokio::time::Instant::now() + nets::cursor_question::TICK;
        loop {
            // D92: a signal arrived while work was in flight; that work is done now.
            if self.phase.get() == Phase::Stopping {
                return Flow::Stop(Exit::Plain);
            }
            let now = tokio::time::Instant::now();
            if now >= until {
                return Flow::Continue;
            }
            if now >= self.next_settle {
                self.next_settle = now + self.settle_every;
                if let Some(config) = &self.tick_config {
                    let mut cx = Cycle {
                        env,
                        config,
                        state: &mut *state,
                        services: &mut *services,
                        courier: &*courier,
                    };
                    nets::antigravity_settle::settle_tick(&mut cx).await;
                }
                continue;
            }
            // The Cursor question tick, only while the last sweep kept a Cursor session.
            let questions = state.cursor_questions.live && self.tick_config.is_some();
            if questions && now >= next_question {
                next_question = now + nets::cursor_question::TICK;
                if let Some(config) = &self.tick_config {
                    let mut cx = Cycle {
                        env,
                        config,
                        state: &mut *state,
                        services: &mut *services,
                        courier: &*courier,
                    };
                    nets::cursor_question::tick(&mut cx).await;
                }
                continue;
            }
            let mut wake = until.min(self.next_settle);
            if questions {
                wake = wake.min(next_question);
            }
            self.phase.set(Phase::Waiting);
            let pushed = next_pushed_command(
                &mut state.lan_commands,
                &mut state.socket_commands,
                &mut state.muse,
                wake,
            )
            .await;
            self.phase.set(Phase::Working);
            match pushed {
                Some(Pushed::Lan(command)) => state.commands.accept_lan(command),
                Some(Pushed::Socket(command)) => state.commands.buffer(vec![command]),
                // The drain tells the phone.
                Some(Pushed::MuseEnded) => {}
                None => continue,
            }
            take_pushed(state);
            if let Some(config) = &self.tick_config {
                let mut cx = Cycle {
                    env,
                    config,
                    state: &mut *state,
                    services: &mut *services,
                    courier: &*courier,
                };
                // It and anything queued behind it, on either channel, ride one drain.
                commands::drain(&mut cx).await;
            }
        }
    }
}

/// A command the LAN listener or the command socket handed the loop.
#[derive(Debug)]
enum Pushed {
    Lan(LanCommand),
    Socket(SealedCommand),
    /// Something for a Muse Code session has been done (or not).
    MuseEnded,
}

/// The pause: wait until `wake` or the first pushed command. A closed channel only means that service
/// holds no sender: `select!` switches its branch off instead of spinning on it.
async fn next_pushed_command(
    lan: &mut Option<mpsc::Receiver<LanCommand>>,
    socket: &mut Option<mpsc::Receiver<SealedCommand>>,
    muse: &mut super::muse_work::MuseWork,
    wake: tokio::time::Instant,
) -> Option<Pushed> {
    tokio::select! {
        Some(command) = recv_from(lan) => Some(Pushed::Lan(command)),
        Some(command) = recv_from(socket) => Some(Pushed::Socket(command)),
        () = muse.ended() => Some(Pushed::MuseEnded),
        () = tokio::time::sleep_until(wake) => None,
    }
}

async fn recv_from<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx {
        Some(rx) => rx.recv().await,
        None => None,
    }
}

/// Move every command queued on either channel into the buffer; `true` when there was one.
fn take_pushed(state: &mut HelperState) -> bool {
    let mut taken = false;
    while let Some(rx) = state.lan_commands.as_mut()
        && let Ok(command) = rx.try_recv()
    {
        state.commands.accept_lan(command);
        taken = true;
    }
    while let Some(rx) = state.socket_commands.as_mut()
        && let Ok(command) = rx.try_recv()
    {
        state.commands.buffer(vec![command]);
        taken = true;
    }
    taken
}

/// `acceptLanCommand`'s immediate drain, for the command socket too (NOM-294): take every command queued
/// so far on either channel into the buffer and drain it at once. The TypeScript sink drains concurrently
/// with the sweep; here the sweep calls this between records and the pause calls it the moment a command
/// arrives, so a pushed tap waits at most for the record in hand, never for a whole sweep.
pub async fn serve_pushed_commands(cx: &mut Cycle<'_>) {
    // Only a pushed arrival drains here (it takes the whole buffer, as TypeScript's splice does); commands
    // the worker piggybacked wait for the loop's own drain after the sweep.
    if take_pushed(cx.state) {
        commands::drain(cx).await;
    }
}

/// `settleGoneStrikes`'s verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strikes {
    Teardown,
    Retry,
    Ok,
}

/// `settleGoneStrikes(goneFor, delivered)`: a gone answer is one strike against the pairing it was sent
/// for (teardown only at the limit, NOM-241); otherwise a delivered sweep proves the pairing alive and
/// clears a stray strike, except for a FREE pairing, whose "delivered" is the local short-circuit, not a
/// 2xx (resetting on it would wipe every strike presence records).
pub fn settle_gone_strikes(
    env: &HelperEnv,
    gone_for: Option<&PairingId>,
    delivered: bool,
) -> Strikes {
    if let Some(pairing) = gone_for {
        // D31: the courier's uploads run beside the sweep and may tear this very pairing down (two gone
        // answers) while the sweep is still posting with the config it loaded. A gone answer for a pairing
        // config.json no longer holds counts for nothing: its strikes went with it.
        if config::load_config(&env.paths).is_none_or(|c| &c.pairing_id != pairing) {
            return Strikes::Retry;
        }
        return if tier::record_gone_strike(&env.paths, pairing) >= tier::GONE_STRIKE_LIMIT {
            Strikes::Teardown
        } else {
            Strikes::Retry
        };
    }
    if delivered && !tier::is_free_mode(&env.paths, env.now()) {
        tier::reset_gone_strikes(&env.paths);
    }
    Strikes::Ok
}

/// A millisecond seam value as a `Duration` (negative or NaN → 0).
pub fn ms_duration(ms: f64) -> Duration {
    Duration::from_secs_f64((ms / 1000.0).max(0.0))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a difference of two epoch-ms clocks is far inside f64's exact integer range"
)]
fn f64_of(ms: i64) -> f64 {
    ms as f64
}

// ---- small async plumbing (no macros crate: the runtime is built without `macros`) -----------------

/// Which of two futures finished first.
#[derive(Debug)]
enum Raced<A, B> {
    First(A),
    Second(B),
}

/// Poll both futures; return the first to finish and drop the other (cancelling it at its await point).
async fn race<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> Raced<A, B> {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(v) = a.as_mut().poll(cx) {
            return std::task::Poll::Ready(Raced::First(v));
        }
        if let std::task::Poll::Ready(v) = b.as_mut().poll(cx) {
            return std::task::Poll::Ready(Raced::Second(v));
        }
        std::task::Poll::Pending
    })
    .await
}

/// Run both futures to completion, concurrently.
async fn futures_join<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    let mut ra = None;
    let mut rb = None;
    std::future::poll_fn(|cx| {
        if ra.is_none()
            && let std::task::Poll::Ready(v) = a.as_mut().poll(cx)
        {
            ra = Some(v);
        }
        if rb.is_none()
            && let std::task::Poll::Ready(v) = b.as_mut().poll(cx)
        {
            rb = Some(v);
        }
        match (ra.take(), rb.take()) {
            (Some(x), Some(y)) => std::task::Poll::Ready((x, y)),
            (x, y) => {
                ra = x;
                rb = y;
                std::task::Poll::Pending
            }
        }
    })
    .await
}

/// SIGTERM / SIGINT (the entry's `process.on`). A hook that outranks us SIGTERMs us; default handling
/// would skip the teardown and leave the pidfile claimed by a dead pid.
///
/// Windows (NOM-328): a stop request, `watchdog.stop` naming this process (`ownership::StopRequest`), seen
/// through the state folder's doorbell (`base/watch.rs`). Sign-out and shutdown end the helper without a word
/// (it has no window to hear them); every state file is written atomically, so nothing is left half-written.
struct Signals {
    #[cfg(unix)]
    streams: Vec<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    stop_file: std::path::PathBuf,
    /// The request that names this process (`ownership::stop_request_text`): pid and start time.
    #[cfg(windows)]
    own: String,
    /// Rung by the watch thread. `Arc<Notify>`: the one value shared with that thread, holding at most one
    /// stored wake-up however many rings come.
    #[cfg(windows)]
    rung: Option<std::sync::Arc<tokio::sync::Notify>>,
    #[cfg(windows)]
    _watch: Option<crate::base::watch::FolderWatch>,
}

impl std::fmt::Debug for Signals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Signals");
        #[cfg(unix)]
        s.field("streams", &self.streams.len());
        #[cfg(windows)]
        s.field("stop_file", &self.stop_file)
            .field("watching", &self.rung.is_some());
        s.finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl Signals {
    fn install(paths: &StatePaths) -> Self {
        use crate::base::watch::{Files, FolderWatch};
        let rung = std::sync::Arc::new(tokio::sync::Notify::new());
        let bell = std::sync::Arc::clone(&rung);
        // The folder is made before the claim; one that cannot be watched leaves the takeover's pidfile check
        // and the hard stop after the grace.
        let _ = fsx::create_private_dir_all(paths.root());
        let watch = FolderWatch::new(paths.root(), Files::FolderOnly, move || bell.notify_one());
        Self {
            stop_file: ownership::stop_request_path(&paths.watchdog_pid()),
            own: ownership::stop_request_text(crate::base::procs::Pid::current()),
            rung: watch.is_some().then_some(rung),
            _watch: watch,
        }
    }

    /// Resolves once a stop request names this process. Never without a watch.
    async fn next(&mut self) {
        let Some(rung) = &self.rung else {
            return std::future::pending().await;
        };
        loop {
            if ownership::stop_requested(&self.stop_file, &self.own) {
                return;
            }
            rung.notified().await;
        }
    }

    fn clear_own_request(&self) {
        ownership::clear_stop_request(&self.stop_file, &self.own);
    }
}

#[cfg(unix)]
impl Signals {
    fn install(_paths: &StatePaths) -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self {
            streams: [SignalKind::terminate(), SignalKind::interrupt()]
                .into_iter()
                .filter_map(|kind| signal(kind).ok())
                .collect(),
        }
    }

    /// The next signal. Never resolves when no handler could be installed.
    async fn next(&mut self) {
        std::future::poll_fn(|cx| {
            for stream in &mut self.streams {
                if let std::task::Poll::Ready(Some(())) = stream.poll_recv(cx) {
                    return std::task::Poll::Ready(());
                }
            }
            std::task::Poll::Pending
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> SessionId {
        SessionId::parse(s).unwrap()
    }

    fn rec(json: &str) -> Record {
        Record::parse(json).unwrap()
    }

    /// Step 9b: only a CHANGE of the usage switch asks for an upload; the first cycle only looks.
    #[test]
    fn only_a_flip_of_the_usage_switch_asks_for_an_upload() {
        let mut seen = None;
        assert!(!usage_switch_flipped(&mut seen, false), "the first look");
        assert!(!usage_switch_flipped(&mut seen, false));
        assert!(usage_switch_flipped(&mut seen, true), "turned off");
        assert!(!usage_switch_flipped(&mut seen, true));
        assert!(usage_switch_flipped(&mut seen, false), "turned on");
    }

    /// Step 9c: the collector is woken when a pairing appears or changes, not every paired cycle.
    #[test]
    fn a_new_pairing_wakes_the_usage_collector_once() {
        let a = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let b = PairingId::parse("fedcba9876543210fedcba9876543210").unwrap();
        let mut seen = None;
        assert!(!pairing_appeared(&mut seen, None), "unpaired");
        assert!(pairing_appeared(&mut seen, Some(&a)), "paired");
        assert!(!pairing_appeared(&mut seen, Some(&a)));
        assert!(pairing_appeared(&mut seen, Some(&b)), "re-paired");
        assert!(!pairing_appeared(&mut seen, None), "unpaired again");
        assert!(pairing_appeared(&mut seen, Some(&b)), "paired again");
    }

    #[test]
    fn per_session_maps_are_bounded_by_the_listing() {
        let mut state = HelperState::new();
        for i in 0..1000 {
            state
                .heartbeat_at
                .insert(id(&format!("s{i}")), UnixMillis(i));
            state.note_done_attempt(&id(&format!("s{i}")), &rec(r#"{"ts":1}"#), 1);
        }
        let listed: HashSet<SessionId> = [id("s1"), id("s2"), id("gone")].into_iter().collect();
        state.prune_to(&listed);
        assert_eq!(state.heartbeat_at.len(), 2);
        assert_eq!(state.done_attempts.len(), 2);
        state.prune_to(&HashSet::new());
        assert!(state.heartbeat_at.is_empty() && state.done_attempts.is_empty());
    }

    #[test]
    fn retry_bound_is_the_max_of_disk_and_memory() {
        let mut state = HelperState::new();
        let s = id("s");
        let on_disk = |n: u32| rec(&format!(r#"{{"ts":7,"doneAttempts":{n}}}"#));
        assert_eq!(state.effective_done_attempts(&s, &on_disk(2)), 2);
        state.note_done_attempt(&s, &on_disk(2), 4);
        assert_eq!(state.effective_done_attempts(&s, &on_disk(2)), 4);
        assert_eq!(state.effective_done_attempts(&s, &on_disk(5)), 5);
        state.clear_done_attempts(&s);
        assert_eq!(state.effective_done_attempts(&s, &rec(r#"{"ts":7}"#)), 0);
    }

    /// NOM-255: a count belongs to the record episode it was made on. A hook's rewrite (a new `ts`) starts
    /// from the disk's counter alone; a record with no numeric `ts` keeps its own count.
    #[test]
    fn the_memory_count_does_not_outlive_its_episode() {
        let mut state = HelperState::new();
        let s = id("s");
        let stop = rec(r#"{"ts":1000,"op":"done","donePending":true,"doneAttempts":7}"#);
        state.note_done_attempt(&s, &stop, 8);
        assert_eq!(state.effective_done_attempts(&s, &stop), 8);
        assert_eq!(
            state.effective_done_attempts(&s, &rec(r#"{"ts":1000.0}"#)),
            8
        );
        let next_turn = rec(r#"{"ts":2000,"lastEvent":"working"}"#);
        assert_eq!(state.effective_done_attempts(&s, &next_turn), 0);
        let untimed = rec(r#"{"ts":"x"}"#);
        state.note_done_attempt(&s, &untimed, 3);
        assert_eq!(state.effective_done_attempts(&s, &rec("{}")), 3);
        assert_eq!(state.effective_done_attempts(&s, &next_turn), 0);
    }

    /// NOM-264: the done debt's own slow back-off holds only the episode it was noted on.
    #[test]
    fn a_done_retry_delay_holds_its_episode_only() {
        let mut state = HelperState::new();
        let s = id("s");
        let stop = rec(r#"{"ts":1000,"op":"done","donePending":true}"#);
        assert!(
            state.done_retry_due(&s, &stop, UnixMillis(0)),
            "nothing noted"
        );
        state.delay_done_retry(&s, UnixMillis(500));
        assert!(
            state.done_retry_due(&s, &stop, UnixMillis(0)),
            "no attempt to delay"
        );
        state.note_done_attempt(&s, &stop, 6);
        state.delay_done_retry(&s, UnixMillis(500));
        assert!(!state.done_retry_due(&s, &stop, UnixMillis(499)));
        assert!(state.done_retry_due(&s, &stop, UnixMillis(500)));
        let next_turn = rec(r#"{"ts":2000,"op":"done","donePending":true}"#);
        assert!(state.done_retry_due(&s, &next_turn, UnixMillis(0)));
        state.note_done_attempt(&s, &stop, 7);
        assert!(
            state.done_retry_due(&s, &stop, UnixMillis(0)),
            "a new note clears it"
        );
    }

    #[cfg(unix)] // Windows: folder identity, not built yet
    #[test]
    fn a_state_folder_swapped_under_the_helper_is_not_kept() {
        let rig = super::test_rig::Rig::new("helper-swap");
        let root = rig.env.paths.root().to_owned();
        assert!(rig.env.state_folder_kept());
        // Another real folder of ours renamed into place (even a full copy) is not the one we started in.
        let moved = root.with_extension("moved");
        std::fs::rename(&root, &moved).unwrap();
        std::fs::create_dir(&root).unwrap();
        assert!(!rig.env.state_folder_kept());
        // The original back: kept again. A link to it at the name is not.
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(&moved, &root).unwrap();
        assert!(rig.env.state_folder_kept());
        std::fs::rename(&root, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &root).unwrap();
        assert!(!rig.env.state_folder_kept());
        std::fs::remove_file(&root).unwrap();
        std::fs::rename(&moved, &root).unwrap();
    }

    #[test]
    fn race_and_join() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let r = race(async { 1 }, std::future::pending::<()>()).await;
            assert!(matches!(r, Raced::First(1)));
            let (a, b) = futures_join(async { 1 }, async { 2 }).await;
            assert_eq!((a, b), (1, 2));
        });
    }
}

/// A paired helper in a temp dir, for the tests of anything that takes a [`Cycle`] (the command drain,
/// the nets). The M7 services are off: no LAN socket on 0.0.0.0 and no bridge in a unit test, and nothing
/// but the code under test writes the trace a test reads. The config points at a closed port unless the
/// test points it at its own fake relay.
#[cfg(test)]
#[cfg(unix)] // its users still assert Unix file modes or use Unix-only helpers
pub(crate) mod test_rig {
    use super::{Cycle, HelperEnv, HelperState};
    use crate::base::config::{Config, PairingId, PcSecret};
    use crate::base::fsx::testdir::TestDir;
    use crate::base::paths::StatePaths;
    use crate::base::seams::Seams;
    use crate::base::trace::TraceFile;
    use crate::crypto::SymmetricKey;
    use crate::helper::services::{ServiceEnv, ServiceSinks, Services};
    use crate::outbox::courier::{Courier, CourierEnv};
    use crate::wire::relay::RelayClient;
    use serde_json::Value;

    pub(crate) const KEY_BYTES: [u8; 32] = [7; 32];

    pub(crate) struct Rig {
        pub(crate) dir: TestDir,
        pub(crate) env: HelperEnv,
        pub(crate) config: Config,
        pub(crate) key: SymmetricKey,
    }

    impl Rig {
        pub(crate) fn new(tag: &str) -> Self {
            Self::with_url(tag, "http://127.0.0.1:9")
        }

        pub(crate) fn with_url(tag: &str, url: &str) -> Self {
            let dir = TestDir::new(tag);
            let paths = StatePaths::at(dir.path());
            std::fs::create_dir_all(paths.sessions_dir()).unwrap();
            let env = HelperEnv {
                trace: TraceFile::new(paths.session_trace()),
                paths,
                seams: Seams::from_env(&|k: &str| {
                    (k == "NOMO_NO_SERVICES").then(|| "lan,bridge,activity,presence".to_owned())
                }),
                relay: RelayClient::new().unwrap(),
                sweep_once: true,
                from_desktop: false,
                state_folder: crate::base::fsx::dir_id(dir.path()),
            };
            let config = Config {
                url: url.to_owned(),
                pairing_id: PairingId::parse("0123456789abcdef0123456789abcdef").unwrap(),
                pc_secret: PcSecret::new("secret"),
                e2e_key: SymmetricKey::from_slice(&KEY_BYTES).unwrap(),
                machine_name: None,
            };
            Rig {
                dir,
                env,
                config,
                key: SymmetricKey::from_slice(&KEY_BYTES).unwrap(),
            }
        }

        pub(crate) fn sessions(&self) -> std::path::PathBuf {
            self.env.paths.sessions_dir()
        }

        pub(crate) fn record(&self, id: &str, json: &Value) {
            std::fs::write(self.sessions().join(format!("{id}.json")), json.to_string()).unwrap();
        }

        pub(crate) fn read_record(&self, id: &str) -> Value {
            let text = std::fs::read_to_string(self.sessions().join(format!("{id}.json"))).unwrap();
            serde_json::from_str(&text).unwrap()
        }

        /// Run `f` on a [`Cycle`] over `state`, inside the helper's runtime shape (current thread +
        /// `LocalSet`), with the services and the courier started as the loop starts them.
        pub(crate) fn cycle<R>(
            &self,
            state: &mut HelperState,
            f: impl AsyncFnOnce(&mut Cycle<'_>) -> R,
        ) -> R {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let local = tokio::task::LocalSet::new();
            local.block_on(&rt, async {
                let (tx, _rx) = tokio::sync::mpsc::channel(1);
                let service_env = ServiceEnv {
                    paths: &self.env.paths,
                    seams: &self.env.seams,
                };
                let (socket_tx, _socket_rx) = tokio::sync::mpsc::channel(1);
                let mut services = Services::start(
                    service_env,
                    ServiceSinks {
                        lan_commands: tx,
                        socket_commands: socket_tx,
                    },
                );
                let courier = Courier::start(
                    CourierEnv::new(&self.env),
                    std::rc::Rc::clone(&state.resend),
                )
                .await;
                let mut cx = Cycle {
                    env: &self.env,
                    config: &self.config,
                    state,
                    services: &mut services,
                    courier: &courier,
                };
                f(&mut cx).await
            })
        }

        /// Every trace line written so far (none when the trace was never written), then a fresh trace.
        pub(crate) fn take_trace(&self) -> Vec<Value> {
            let path = self.env.paths.session_trace();
            let Ok(text) = std::fs::read_to_string(&path) else {
                return Vec::new();
            };
            std::fs::remove_file(&path).unwrap();
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }
    }

    /// A fake relay on 127.0.0.1 (never the real one) that counts connections and closes each at once:
    /// every POST to it fails as a network error, so a net's retry path runs and its POSTs can be counted.
    pub(crate) fn counting_relay() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&count);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(stream);
            }
        });
        (url, count)
    }
}
