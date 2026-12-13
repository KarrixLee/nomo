//! The courier: the helper side of the hook outbox, which uploads what the hooks leave there
//! (`core/courier.ts` `createCourier`; the helper's use of it in `cc-watchdog.ts` `courierOwns`,
//! `shutdownCourier`).
//!
//! The hook writes one file per update into `<CC_DIR>/outbox/` and exits. The courier, living inside the
//! long-running helper, notices the file (a folder watch, tens of ms; the helper's 5 s sweep reads the
//! folder too, as the safety net), uploads it with the HOOK's headers and version (never `x-cc-role`) on
//! the warm connection with a 5 s budget, and deletes it. Design: docs/hook-outbox-design.md §2.3–2.6,
//! §2.10, §2.11. The sending rules are the pure planner's (`outbox/planner.rs`).
//!
//! FAILURES go to the EXISTING nets — there is no second retry system. Each file is tried once and deleted:
//! a failed start/update has become `updatePending` inside the delivery bookkeeping (the pending-update net
//! re-sends it), a failed done keeps its `donePending` (the pending-done net). The one exception: a failed
//! `end` — the only frame with no net, because its session file is already gone — is kept (renamed
//! `.held.json`) and retried on the helper's shared back-off clock for at most an hour.
//!
//! RESOLVE FRAMES (`outbox/resolve.rs`): a hook that saw a phone card answered at the terminal leaves one
//! before anything else, because Claude Code on Windows kills it right after a terminal No, often before its
//! own resolve lands. The courier CLAIMS the file by deleting it (only one of the courier, a second courier
//! and the hook taking it back can), then sends the very `POST /v1/cc/decision/resolve` the hook would have
//! (its version, the pairing's auth, the request id) on the warm connection, and traces `outbox-resolve`. At
//! most [`RESOLVE_MAX_IN_FLIGHT`] are on their way; the rest wait for the scan each answer starts. A frame it
//! will not send (another pairing, unpaired) is left for its hook to take back, so to a hook "gone" always
//! means "sent". A failed resolve is not retried here: a killed hook's `.hold` marker sends the helper's
//! hold prune after it (`helper/nets/hold_prune.rs`), and the worker's poll-liveness expiry is the last net.
//! The hold prune asks [`Courier::resolve_state`] first, so it never resolves a card the courier is
//! resolving or has just resolved.
//!
//! The helper's pending-done / pending-update nets and its reap ask [`Courier::owns`] and stand down while
//! a frame of that session is waiting or on its way, so the nets never race the courier.
//!
//! TWO COURIERS, ONE OUTBOX. Around an idle exit two helpers can run for a moment, each with its own
//! in-flight set (`outbox/locks.rs`). A courier sends a session's frames only while it holds that
//! session's lock, deletes every frame file BEFORE releasing it, and re-checks that its file still exists
//! right after taking it — so no file is sent twice, and every send of one session comes from the one
//! courier that knows all of that session's frames on their way (rules 3–5 hold across processes). `owns`
//! also answers true for a session another live courier holds, so this process's nets and reap stand down
//! for it too.
//!
//! SHAPE. All courier state is owned by ONE task (the actor below, spawned on the helper's `LocalSet`).
//! It wakes on three channels: the helper's commands (scan, drain, drop-all, stop), the folder watch's
//! doorbell, and the results of uploads, each of which runs as its own small task holding only its
//! request. Every file operation is synchronous on the helper's one thread, so a scan never interleaves
//! with another scan or with an upload's bookkeeping (TypeScript serialised them by hand). The helper's
//! synchronous questions (`owns`, `pending`) read a snapshot the actor publishes on a `watch` channel
//! after every step, before it answers any command.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::task::Poll;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

use super::deliver::{
    COURIER_POST_TIMEOUT, DeliverCtx, DeliverOpts, DeliverOutcome, DeliverResult, FrameRef, Poster,
    settle_delivery, settle_free,
};
use super::frame::{
    FrameCheck, OUTBOX_DIR_MODE, OutboxFrame, check_outbox_frame, held_name, parse_outbox_name,
    parse_outbox_tmp_name, plain_name, read_outbox_frame_text,
};
use super::locks::{SessionLocks, session_lock_name};
use super::planner::{
    Content, DropReason, InFlight, OUTBOX_RESOLVE_EXPIRE_MS, PlanEntry, PlanInput, Sendable,
    plan_outbox,
};
use super::route::{FALLBACK_LOG_MAX_BYTES, FallbackReason, outbox_dir_problem};
use crate::base::clock::UnixMillis;
use crate::base::config::{Config, PairingId, parse_config};
use crate::base::fsx::{self, ReadError};
use crate::base::json::to_js_json;
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;
use crate::base::procs::{self, Pid};
use crate::base::seams::Seams;
use crate::base::tier;
use crate::base::trace::TraceFile;
use crate::helper::nets::hold_prune::ResolveBody;
use crate::helper::nets::pending_update::{ResendBackoff, note_resend, resend_allowed};
use crate::helper::run::HelperEnv;
use crate::hold::poll::RESOLVE_TIMEOUT;
use crate::session::SessionId;
use crate::session::record::mark_update_pending_at;
use crate::wire::envelope::Op;
use crate::wire::relay::{
    self, Auth, RelayClient, RelayError, Response, Role, decision_resolve_request,
};

/// Least time between two attempts at the same held end, so a failed end never hot-loops while the shared
/// clock is still open.
pub const HELD_RETRY_GAP_MS: i64 = 5000;
/// An atomic write's temp file older than this is a crashed writer's: deleted.
pub const OUTBOX_TMP_MAX_MS: i64 = 60_000;
/// One `outbox-stats` line per window (and one on every exit).
pub const OUTBOX_STATS_EVERY_MS: i64 = 600_000;
/// Per stats window, at most this many wait and upload samples (the first ones).
/// ponytail: keeps the first 2000 samples per window; a reservoir if windows ever get busier.
pub const SAMPLE_CAP: usize = 2000;
/// The helper waits at most this long for the courier's last stats line (`COURIER_STOP_CAP_MS`).
pub const COURIER_STOP_CAP: Duration = Duration::from_millis(1000);
/// At most this many parsed frames are cached by name. A healthy outbox never holds more than
/// `OUTBOX_MAX_FILES` (200, hooks upload directly past it); a frame past the cap is simply read again at
/// the next scan.
pub const FRAME_CACHE_MAX: usize = 256;

/// At most this many resolves on their way at once (RUST-STYLE 6: a planted flood of resolve frames costs
/// a handful of sockets, not one each); the rest wait for the next scan.
pub const RESOLVE_MAX_IN_FLIGHT: usize = 8;
/// The resolves the worker answered, remembered this long so the hold prune can retire their markers
/// without a second POST (its next sweep is at most one poll, 5 s, away).
pub const RESOLVED_KEEP_MS: i64 = 60_000;
/// ... and at most this many of them.
pub const RESOLVED_KEEP_MAX: usize = 64;

/// The fallback-log lines the stats line counts; nothing else in that file ever reaches the trace.
const FALLBACK_REASONS: [FallbackReason; 6] = [
    FallbackReason::Switch,
    FallbackReason::NoHelper,
    FallbackReason::OldHelper,
    FallbackReason::Stuck,
    FallbackReason::Full,
    FallbackReason::WriteFailed,
];

/// What the courier needs from the helper at start-up.
#[derive(Debug)]
pub struct CourierEnv {
    pub paths: StatePaths,
    pub seams: Seams,
    pub relay: RelayClient,
    /// A second writer of `session-trace.log`.
    pub trace: TraceFile,
}

impl CourierEnv {
    pub fn new(env: &HelperEnv) -> Self {
        Self {
            paths: env.paths.clone(),
            seams: env.seams.clone(),
            // reqwest's client is a shared handle: the courier's uploads ride the same warm pool.
            relay: env.relay.clone(),
            trace: TraceFile::new(env.paths.session_trace()),
        }
    }
}

/// What the helper's synchronous questions are answered from: the actor's state after its last step.
#[derive(Debug, Default)]
struct View {
    /// Plain frames still waiting, per session.
    waiting: HashMap<String, usize>,
    /// Frames on their way, per session.
    flying: HashMap<String, usize>,
    /// Held ends (waiting for their retry).
    held: usize,
    /// The request ids of the resolves on their way.
    resolving: HashSet<String>,
    /// Resolve frames waiting for a free slot ([`RESOLVE_MAX_IN_FLIGHT`]).
    resolves_waiting: usize,
    /// The request ids of the resolve frames this courier will send later: waiting for a slot, or seen while
    /// `config.json` could not be read.
    resolves_later: HashSet<String>,
    /// The request ids the worker answered lately (BOUND: [`RESOLVED_KEEP_MAX`]).
    resolved: HashSet<String>,
    /// Lock names another live courier held at the last survey.
    foreign: HashSet<String>,
}

type Reply = oneshot::Sender<()>;

enum Command {
    Start(Reply),
    EnsureWatching,
    Scan(Reply),
    Drain(Reply),
    DropAll(Reply),
    Stop(Reply),
}

/// One upload's answer, from its task back to the actor.
struct Uploaded {
    name: String,
    result: Result<Response, RelayError>,
    ms: u64,
}

/// The running courier: a handle on the actor task.
#[derive(Debug)]
pub struct Courier {
    commands: mpsc::UnboundedSender<Command>,
    view: watch::Receiver<View>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Command::Start(_) => "Start",
            Command::EnsureWatching => "EnsureWatching",
            Command::Scan(_) => "Scan",
            Command::Drain(_) => "Drain",
            Command::DropAll(_) => "DropAll",
            Command::Stop(_) => "Stop",
        })
    }
}

impl Courier {
    /// `start()`: make `outbox/` (0700, only in a trusted state dir), watch it, scan once (frames a
    /// previous helper left). Must run inside the helper's `LocalSet` (the actor is a local task).
    pub async fn start(env: CourierEnv, resend: Rc<Cell<ResendBackoff>>) -> Self {
        let (commands, command_rx) = mpsc::unbounded_channel();
        // Capacity 1: a doorbell. A ring while one is pending is the same ring, so a burst of folder
        // events costs one scan and the channel can never grow.
        let (wake_tx, wake_rx) = mpsc::channel(1);
        // BOUND: one message per upload on its way (at most two per session, rules 3-5).
        let (upload_tx, upload_rx) = mpsc::unbounded_channel();
        let (view_tx, view) = watch::channel(View::default());
        let actor = Actor::new(env, resend, wake_tx, upload_tx, view_tx);
        tokio::task::spawn_local(actor.run(command_rx, wake_rx, upload_rx));
        let courier = Self { commands, view };
        courier.ask(Command::Start).await;
        courier
    }

    /// Send one command and wait for the actor's answer (published state first, then the answer).
    async fn ask(&self, command: impl FnOnce(Reply) -> Command) {
        let (tx, rx) = oneshot::channel();
        if self.commands.send(command(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// `ensureWatching()`: re-create a watcher that died (the folder was re-made). Runs before the next
    /// command (the channel keeps order).
    pub fn ensure_watching(&mut self) {
        let _ = self.commands.send(Command::EnsureWatching);
    }

    /// `scan()`: the safety-net read the loop runs before every sweep. Resolves when this round of
    /// planning (not the uploads) is done.
    pub async fn scan(&mut self) {
        self.ask(Command::Scan).await;
    }

    /// `owns(sessionId)`: a frame of this session is waiting or in flight here, or another courier held its
    /// lock at the last scan. The reap and the retire wait while it is true (no resurrection).
    pub fn owns(&self, id: &SessionId) -> bool {
        let view = self.view.borrow();
        let id = id.as_str();
        view.waiting.get(id).is_some_and(|n| *n > 0)
            || view.flying.contains_key(id)
            // Another courier (the idle-exiting predecessor, or a successor) was sending this session at
            // the last scan. The helper scans right before its sweep asks, so the answer is fresh where it
            // counts.
            || view.foreign.contains(&session_lock_name(id))
    }

    /// `pending()`: frames waiting, in flight or held, and resolves on their way. A non-zero count keeps the
    /// helper from its idle exit.
    pub fn pending(&self) -> usize {
        let view = self.view.borrow();
        view.flying.values().sum::<usize>()
            + view.held
            + view.resolving.len()
            + view.resolves_waiting
            + view.waiting.values().sum::<usize>()
    }

    /// Where the courier stands with one card's resolve, for the hold prune (its marker names the same
    /// request): sending it now or later, or the worker answered it lately.
    pub fn resolve_state(&self, request_id: &str) -> ResolveState {
        let view = self.view.borrow();
        if view.resolving.contains(request_id) || view.resolves_later.contains(request_id) {
            ResolveState::Sending
        } else if view.resolved.contains(request_id) {
            ResolveState::Sent
        } else {
            ResolveState::Idle
        }
    }

    /// `drainForExit()`: before the helper exits, AFTER it has handed its pidfile back: read the folder
    /// once more and finish every upload. A frame that lands later is the next helper's (the hook's
    /// `ensureDrainerAfterWrite`); so is a held end still waiting for its retry.
    pub async fn drain_for_exit(&mut self) {
        self.ask(Command::Drain).await;
    }

    /// `dropAll()`: delete every frame file unsent (the pairing is gone).
    pub async fn drop_all(&mut self) {
        self.ask(Command::DropAll).await;
    }

    /// `shutdownCourier`: stop watching and scanning, and write the final `outbox-stats` line (NOM-233:
    /// on EVERY exit), waiting for it at most [`COURIER_STOP_CAP`]. Idempotent.
    pub async fn stop(&mut self) {
        let _ = tokio::time::timeout(COURIER_STOP_CAP, self.ask(Command::Stop)).await;
    }
}

/// One wake-up of the actor.
enum Event {
    Command(Command),
    Wake,
    Uploaded(Uploaded),
}

/// One frame on its way.
#[derive(Debug)]
struct Flight {
    /// Shared with the cache: the upload's bookkeeping needs the frame after a scan may have pruned it.
    entry: Rc<PlanEntry>,
    /// The pairing the frame is sent under (a re-pair mid-flight must not move its strikes).
    config: Rc<Config>,
    queued_ms: u64,
}

/// [`Courier::resolve_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveState {
    /// Nothing known: the hold prune resolves the card itself.
    Idle,
    /// On its way: the prune leaves the marker for its next sweep.
    Sending,
    /// The worker answered it lately: the prune clears the marker without a POST.
    Sent,
}

/// One resolve on its way (its file is already gone: the claim).
#[derive(Debug)]
struct ResolveFlight {
    request_id: String,
    /// From the hook's write to the claim.
    wait_ms: u64,
}

/// The pairing as the courier reads it before every batch.
#[derive(Debug)]
enum Pairing {
    Paired(Config),
    /// `config.json` is missing: every frame is deleted.
    Unpaired,
    /// It exists but does not parse as a completed pairing (half-written, mid-pairing): this scan sends
    /// and deletes nothing, and the next one looks again.
    Unknown,
}

/// A `{reason: n}` object of the stats line, keys in first-counted order (a JavaScript object).
#[derive(Debug, Default)]
struct Counts(Vec<(&'static str, u64)>);

impl Counts {
    fn bump(&mut self, key: &'static str) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some((_, n)) => *n += 1,
            None => self.0.push((key, 1)),
        }
    }
}

impl Serialize for Counts {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (k, n) in &self.0 {
            map.serialize_entry(k, n)?;
        }
        map.end()
    }
}

/// One stats window.
#[derive(Debug, Default)]
struct Stats {
    seen: u64,
    sent: u64,
    failed: u64,
    merged: u64,
    /// Resolve frames sent (each has its own `outbox-resolve` line).
    resolves: u64,
    dropped: Counts,
    /// BOUND: [`SAMPLE_CAP`].
    waits: Vec<u64>,
    /// BOUND: [`SAMPLE_CAP`].
    uploads: Vec<u64>,
}

impl Stats {
    fn sample(samples: &mut Vec<u64>, value: u64) {
        if samples.len() < SAMPLE_CAP {
            samples.push(value);
        }
    }
}

/// `pct(xs, p)`: the sample at index `floor(p*(n-1)+0.5)` of the sorted samples.
fn pct(xs: &[u64], p: f64) -> Option<u64> {
    let mut sorted = xs.to_vec();
    sorted.sort_unstable();
    let last = sorted.len().checked_sub(1)?;
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "n <= SAMPLE_CAP (2000) and p in [0, 1]: the index is a small exact non-negative integer"
    )]
    let index = ((p * last as f64 + 0.5).floor() as usize).min(last);
    sorted.get(index).copied()
}

#[derive(Serialize)]
struct StatsLine<'a> {
    event: &'static str,
    #[serde(rename = "windowMs")]
    window_ms: i64,
    written: u64,
    sent: u64,
    merged: u64,
    failed: u64,
    #[serde(skip_serializing_if = "is_zero")]
    resolves: u64,
    dropped: &'a Counts,
    #[serde(rename = "waitP50", skip_serializing_if = "Option::is_none")]
    wait_p50: Option<u64>,
    #[serde(rename = "waitP90", skip_serializing_if = "Option::is_none")]
    wait_p90: Option<u64>,
    #[serde(rename = "waitMax", skip_serializing_if = "Option::is_none")]
    wait_max: Option<u64>,
    #[serde(rename = "uploadP50", skip_serializing_if = "Option::is_none")]
    upload_p50: Option<u64>,
    #[serde(rename = "uploadP90", skip_serializing_if = "Option::is_none")]
    upload_p90: Option<u64>,
    fallbacks: &'a Counts,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
const fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// `{event:"outbox-resolve", requestId, status | error, ms, waitMs}`: one resolve frame, as it went.
#[derive(Serialize)]
struct ResolveTrace<'a> {
    event: &'static str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    ms: u64,
    #[serde(rename = "waitMs")]
    wait_ms: u64,
}

#[derive(Serialize)]
struct Untrusted<'a> {
    event: &'static str,
    problem: &'a str,
}

#[derive(Serialize)]
struct Malformed<'a> {
    event: &'static str,
    name: &'a str,
}

/// The folder watch (base/watch.rs): its thread only rings the doorbell.
struct FolderWatch {
    watch: crate::base::watch::FolderWatch,
    /// The folder's `(dev, ino)` when it was watched: a re-made folder is a different one.
    dir: (u64, u64),
}

impl std::fmt::Debug for FolderWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderWatch")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn ms_since(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn frame_ref(frame: &OutboxFrame) -> FrameRef<'_> {
    FrameRef {
        session_id: &frame.session_id,
        op: frame.op,
        blob: frame.blob.as_deref(),
        agent: &frame.agent,
        event: &frame.event,
        version: &frame.version,
        body_json: frame.body.get(),
    }
}

/// The once-per-courier trace lines already written.
#[derive(Debug, Default)]
struct Traced {
    untrusted: bool,
    malformed: bool,
}

/// The courier's state, owned by its one task.
#[derive(Debug)]
struct Actor {
    env: CourierEnv,
    /// The helper's shared long-timeout back-off clock (`resendAllowed` / `noteResend`). A `Copy` value in
    /// an `Rc<Cell>`: the helper's nets and this task read and write it on one thread, no lock.
    resend: Rc<Cell<ResendBackoff>>,
    /// The uid the state dir must belong to (`NOMO_TEST_UID` stands in for another owner).
    uid: u32,
    locks: SessionLocks,
    /// Parsed frames by name. Frame files are immutable once renamed in, so a name is read once. BOUND:
    /// only names in the latest listing (pruned every scan), at most [`FRAME_CACHE_MAX`].
    cache: HashMap<String, Rc<PlanEntry>>,
    /// Frames on their way, by file name. BOUND: at most two per session (rules 3-5).
    in_flight: HashMap<String, Flight>,
    /// Resolves on their way, by file name. BOUND: one per request id (the planner merges the rest), each
    /// gone within its send's 3 s cap.
    resolving: HashMap<String, ResolveFlight>,
    /// Resolve frames left for the next scan by [`RESOLVE_MAX_IN_FLIGHT`].
    resolves_waiting: usize,
    /// Their request ids, and those of the resolve frames a scan saw while the pairing could not be read.
    /// BOUND: rebuilt from the listing every scan.
    resolves_later: HashSet<String>,
    /// The resolves the worker answered, oldest first, with when. BOUND: [`RESOLVED_KEEP_MAX`] entries, none
    /// older than [`RESOLVED_KEEP_MS`].
    resolved: VecDeque<(String, i64)>,
    waiting: HashMap<String, usize>,
    held_count: usize,
    /// When each held end (keyed by its plain name, which does not change when it is held) was last
    /// attempted by THIS courier. BOUND: names (plain or held) in the latest listing.
    held_attempt_at: HashMap<String, i64>,
    stats: Stats,
    stats_since: i64,
    stopped: bool,
    /// An upload finished or the folder changed: plan again (`schedule()`).
    rescan: bool,
    /// Helper calls waiting in `drain_for_exit` until no upload is on its way.
    drains: Vec<Reply>,
    watch: Option<FolderWatch>,
    wake_tx: mpsc::Sender<()>,
    upload_tx: mpsc::UnboundedSender<Uploaded>,
    view_tx: watch::Sender<View>,
    traced: Traced,
    /// Makes every fallback-log claim name unique within this process.
    fallback_reads: u64,
    /// The pairing a delivery of this courier tore down (gone-strike limit reached).
    torn_down: Option<PairingId>,
}

impl Actor {
    fn new(
        env: CourierEnv,
        resend: Rc<Cell<ResendBackoff>>,
        wake_tx: mpsc::Sender<()>,
        upload_tx: mpsc::UnboundedSender<Uploaded>,
        view_tx: watch::Sender<View>,
    ) -> Self {
        let uid = env.seams.state_uid();
        let locks = SessionLocks::new(env.paths.outbox_locks_dir());
        let stats_since = env.seams.clock.now().0;
        Self {
            env,
            resend,
            uid,
            locks,
            cache: HashMap::new(),
            in_flight: HashMap::new(),
            resolving: HashMap::new(),
            resolves_waiting: 0,
            resolves_later: HashSet::new(),
            resolved: VecDeque::new(),
            waiting: HashMap::new(),
            held_count: 0,
            held_attempt_at: HashMap::new(),
            stats: Stats::default(),
            stats_since,
            stopped: false,
            rescan: false,
            drains: Vec::new(),
            watch: None,
            wake_tx,
            upload_tx,
            view_tx,
            traced: Traced::default(),
            fallback_reads: 0,
            torn_down: None,
        }
    }

    fn now(&self) -> i64 {
        self.env.seams.clock.now().0
    }

    fn outbox(&self) -> PathBuf {
        self.env.paths.outbox_dir()
    }

    fn trace<E: Serialize>(&self, event: &E) {
        self.env.trace.write(self.env.seams.clock.now(), event);
    }

    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut wakes: mpsc::Receiver<()>,
        mut uploads: mpsc::UnboundedReceiver<Uploaded>,
    ) {
        loop {
            let event = std::future::poll_fn(|cx| {
                match commands.poll_recv(cx) {
                    Poll::Ready(Some(c)) => return Poll::Ready(Some(Event::Command(c))),
                    // The helper dropped its handle: it is exiting.
                    Poll::Ready(None) => return Poll::Ready(None),
                    Poll::Pending => {}
                }
                if let Poll::Ready(Some(u)) = uploads.poll_recv(cx) {
                    return Poll::Ready(Some(Event::Uploaded(u)));
                }
                if let Poll::Ready(Some(())) = wakes.poll_recv(cx) {
                    return Poll::Ready(Some(Event::Wake));
                }
                Poll::Pending
            })
            .await;
            let reply = match event {
                None => return,
                Some(Event::Command(command)) => self.command(command),
                Some(Event::Wake) => {
                    // A watch whose folder went away rang one last time: watch the new folder now if it is
                    // already there (else the next sweep's `ensure_watching` does).
                    if self.watch.as_ref().is_some_and(|w| !w.watch.is_alive()) {
                        self.ensure_watching();
                    }
                    self.rescan = true;
                    None
                }
                Some(Event::Uploaded(done)) => {
                    self.uploaded(done);
                    None
                }
            };
            if self.rescan {
                // NOMO_TEST_COURIER_GATES `plan` (test seam): a doorbell scan waits here, BEFORE its listing
                // (this scan is one synchronous step), without blocking the helper's thread.
                let gate = self.gate_async("plan").await;
                self.scan();
                drop(gate);
            }
            if self.in_flight.is_empty() && self.resolving.is_empty() && !self.rescan {
                for drain in self.drains.drain(..) {
                    let _ = drain.send(());
                }
            }
            self.publish();
            if let Some(reply) = reply {
                let _ = reply.send(());
            }
        }
    }

    /// One helper command; the reply goes out after the state it changed is published.
    fn command(&mut self, command: Command) -> Option<Reply> {
        match command {
            Command::Start(reply) => {
                if self.dir_trusted() {
                    let _ = fsx::create_dir_all_mode(&self.outbox(), OUTBOX_DIR_MODE);
                }
                self.ensure_watching();
                self.scan();
                Some(reply)
            }
            Command::EnsureWatching => {
                self.ensure_watching();
                None
            }
            Command::Scan(reply) => {
                self.scan();
                Some(reply)
            }
            Command::Drain(reply) => {
                self.scan();
                self.drains.push(reply);
                None
            }
            Command::DropAll(reply) => {
                self.drop_all();
                Some(reply)
            }
            Command::Stop(reply) => {
                if !self.stopped {
                    // NOM-233: the last stats line on EVERY exit. Uploads already on their way finish
                    // (their bookkeeping still runs if the helper lives long enough).
                    self.emit_stats(self.now(), true);
                    self.stopped = true;
                    self.watch = None;
                }
                Some(reply)
            }
        }
    }

    /// Publish what `owns` and `pending` answer from.
    fn publish(&self) {
        let mut flying: HashMap<String, usize> = HashMap::new();
        for flight in self.in_flight.values() {
            if let Some(s) = flight.entry.sendable() {
                *flying.entry(s.frame.session_id.clone()).or_default() += 1;
            }
        }
        let foreign = self.locks.foreign_names();
        let resolving = self
            .resolving
            .values()
            .map(|r| r.request_id.clone())
            .collect();
        let resolved = self.resolved.iter().map(|(id, _)| id.clone()).collect();
        self.view_tx.send_modify(|view| {
            // A snapshot for the helper's synchronous questions: a copy of a few small maps per step.
            view.waiting.clone_from(&self.waiting);
            view.flying = flying;
            view.held = self.held_count;
            view.resolving = resolving;
            view.resolves_waiting = self.resolves_waiting;
            view.resolves_later.clone_from(&self.resolves_later);
            view.resolved = resolved;
            view.foreign = foreign;
        });
    }

    /// `outboxDirProblem` as the courier asks it before every scan: in a state dir this user does not own,
    /// or one reached through a link, it reads, sends, deletes and creates nothing (the hooks upload
    /// directly and the owner's own helper drains what is left). Traced once per courier.
    fn dir_trusted(&mut self) -> bool {
        let problem = outbox_dir_problem(&self.env.paths, Some(self.uid));
        if let Some(problem) = &problem
            && !self.traced.untrusted
        {
            self.traced.untrusted = true;
            self.trace(&Untrusted {
                event: "outbox-untrusted",
                problem,
            });
        }
        problem.is_none()
    }

    /// `ensureWatching()`: (re)create the folder watch when there is none, it reported an error, or the
    /// folder was re-made. A folder that is not a trusted one of ours is not watched (watching follows a
    /// link; the scan refuses such a folder anyway).
    fn ensure_watching(&mut self) {
        if self.stopped {
            return;
        }
        let outbox = self.outbox();
        let current = fsx::dir_id(&outbox);
        if let Some(w) = &self.watch
            && w.watch.is_alive()
            && Some(w.dir) == current
        {
            return;
        }
        self.watch = None;
        let Some(dir) = current else {
            return; // folder missing: the next sweep re-creates it and tries again
        };
        if outbox_dir_problem(&self.env.paths, Some(self.uid)).is_some() {
            return;
        }
        // The doorbell's sender moves to the watcher's thread (a tokio channel handle, made for that). A full
        // slot means a wake is already pending.
        let wake = self.wake_tx.clone();
        let ring = move || {
            let _ = wake.try_send(());
        };
        // A folder that went away rings once more and reads as not alive: the next call re-watches.
        if let Some(watch) = crate::base::watch::FolderWatch::new(
            &outbox,
            crate::base::watch::Files::FolderOnly,
            ring,
        ) {
            self.watch = Some(FolderWatch { watch, dir });
        }
    }

    /// The pairing, read before every batch (a re-pair or unpair takes effect at once).
    fn load_pairing(&self) -> Pairing {
        match fsx::read_limited(&self.env.paths.config(), 64 * 1024) {
            Ok(raw) => parse_config(&Zeroizing::new(raw)).map_or(Pairing::Unknown, Pairing::Paired),
            Err(ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Pairing::Unpaired,
            Err(_) => Pairing::Unknown,
        }
    }

    fn unlink(&self, name: &str) {
        let _ = fs::remove_file(self.outbox().join(name));
    }

    /// `scan()`: read the folder now and start whatever the rules allow. Never after `stop`.
    fn scan(&mut self) {
        self.rescan = false;
        if !self.stopped {
            self.scan_once();
        }
    }

    fn scan_once(&mut self) {
        if !self.dir_trusted() {
            self.waiting.clear(); // owns nothing it is not sending, exactly like an unreadable folder below
            self.held_count = 0;
            return;
        }
        self.locks.survey();
        let outbox = self.outbox();
        let Ok(listing) = fs::read_dir(&outbox) else {
            // Unreadable or gone: nothing here can be vouched for, so the courier owns nothing it is not
            // actually sending — a stale `waiting` would keep the debt nets standing down forever.
            self.waiting.clear();
            self.held_count = 0;
            let _ = fsx::create_dir_all_mode(&outbox, OUTBOX_DIR_MODE);
            self.ensure_watching();
            return;
        };
        let names: Vec<String> = listing
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let now = self.now();
        let present: HashSet<&str> = names.iter().map(String::as_str).collect();
        self.cache.retain(|name, _| present.contains(name.as_str()));
        let entries: Vec<Rc<PlanEntry>> = names
            .iter()
            .filter_map(|name| self.entry_for(&outbox, name, now))
            .collect();
        self.plan_and_start(&entries, &present, now);
    }

    /// One listed name as a plan entry: `None` for a temp file (an old one is deleted), a frame on its way,
    /// a name that is not ours, or a file that vanished. Known frames come from the cache.
    fn entry_for(&mut self, outbox: &Path, name: &str, now: i64) -> Option<Rc<PlanEntry>> {
        if let Some(written) = parse_outbox_tmp_name(name) {
            if now - written > OUTBOX_TMP_MAX_MS {
                self.unlink(name);
            }
            return None;
        }
        if self.in_flight.contains_key(name) {
            return None;
        }
        if let Some(entry) = self.cache.get(name) {
            return Some(Rc::clone(entry));
        }
        let parsed = parse_outbox_name(name)?; // not ours — never touched
        // Gone between the listing and the read (another courier sent it), or not a regular file.
        let text = read_outbox_frame_text(&outbox.join(name)).ok()?;
        let content = match check_outbox_frame(&text) {
            FrameCheck::Send(frame) => {
                Sendable::new(frame).map_or(Content::Malformed, Content::Frame)
            }
            FrameCheck::Resolve(resolve) => Content::Resolve(resolve),
            FrameCheck::Malformed => Content::Malformed,
            FrameCheck::Unknown => Content::Unknown,
        };
        let entry = Rc::new(PlanEntry {
            name: name.to_owned(),
            written_at: parsed.written_at,
            held: parsed.held,
            content,
        });
        // Only a frame this build understands is cached: an unknown file is re-read next time (a foreign
        // writer that is not atomic must not be judged on a half-written first look).
        if entry.sendable().is_some() || entry.resolve().is_some() {
            // ponytail: past FRAME_CACHE_MAX a frame is re-read (and counted as written) every scan; hooks
            // stop queueing at 200 files, so only a planted flood gets there.
            if self.cache.len() < FRAME_CACHE_MAX {
                self.cache.insert(name.to_owned(), Rc::clone(&entry));
            }
            if !parsed.held && entry.sendable().is_some() {
                self.stats.seen += 1;
            }
        }
        Some(entry)
    }

    /// Read the pairing, plan, delete what the plan drops and start what it sends.
    fn plan_and_start(&mut self, entries: &[Rc<PlanEntry>], present: &HashSet<&str>, now: i64) {
        let config = match self.load_pairing() {
            // Not "unpaired": delete nothing, send nothing, look again next scan. The resolve frames it will
            // most likely send then are named for the hold prune (not for `pending()`: a pairing that stays
            // unreadable must not keep the helper up); only young ones, so the prune is never held off long.
            Pairing::Unknown => {
                self.resolves_waiting = 0;
                self.resolves_later = entries
                    .iter()
                    .filter(|e| now - e.written_at <= OUTBOX_RESOLVE_EXPIRE_MS)
                    .filter_map(|e| e.resolve().map(|r| r.request_id.clone()))
                    .collect();
                return;
            }
            Pairing::Unpaired => None,
            Pairing::Paired(config) => Some(Rc::new(config)),
        };
        // A held end attempted less than the gap ago sits this round out (it still counts for pending()).
        let plannable: Vec<Rc<PlanEntry>> = entries
            .iter()
            .filter(|e| {
                !e.held
                    || self
                        .held_attempt_at
                        .get(&plain_name(&e.name))
                        .is_none_or(|at| now - at >= HELD_RETRY_GAP_MS)
            })
            .map(Rc::clone)
            .collect();
        let flights: Vec<InFlight<'_>> = self
            .in_flight
            .iter()
            .filter_map(|(name, f)| {
                let s = f.entry.sendable()?;
                Some(InFlight {
                    name,
                    session_id: &s.frame.session_id,
                    ts: s.ts,
                    written_at: f.entry.written_at,
                    important: s.important(),
                })
            })
            .collect();
        let resolving: Vec<&str> = self
            .resolving
            .values()
            .map(|r| r.request_id.as_str())
            .collect();
        let plan = plan_outbox(&PlanInput {
            entries: &plannable,
            in_flight: &flights,
            resolving: &resolving,
            pairing_id: config.as_deref().map(|c| c.pairing_id.as_str()),
            now,
            retry_allowed: resend_allowed(&self.resend, UnixMillis(now)),
        });
        let dropped: HashSet<&str> = plan.drop.iter().map(|(e, _)| e.name.as_str()).collect();
        let held_count = entries
            .iter()
            .filter(|e| e.held && e.sendable().is_some() && !dropped.contains(e.name.as_str()))
            .count();
        let resolves: Vec<Rc<PlanEntry>> = plan.resolve.iter().map(|e| Rc::clone(e)).collect();
        // Set below when the slots run out.
        self.resolves_waiting = 0;
        self.resolves_later.clear();
        let send: Vec<Rc<PlanEntry>> = plan.send.iter().map(|e| Rc::clone(e)).collect();
        let drops: Vec<(Rc<PlanEntry>, DropReason)> =
            plan.drop.iter().map(|(e, r)| (Rc::clone(e), *r)).collect();
        let waiting = plan.waiting;
        for (entry, reason) in drops {
            self.drop_unsent(&entry, reason);
        }
        self.waiting = waiting;
        self.held_count = held_count;
        self.held_attempt_at.retain(|key, _| {
            present.contains(key.as_str()) || present.contains(held_name(key).as_str())
        });
        if let Some(config) = &config {
            // A card to retire goes before anything else, a bounded number at once.
            let free = RESOLVE_MAX_IN_FLIGHT.saturating_sub(self.resolving.len());
            let (start, later) = resolves.split_at(free.min(resolves.len()));
            for entry in start {
                self.start_resolve(entry, config);
            }
            self.resolves_waiting = later.len();
            self.resolves_later = later
                .iter()
                .filter_map(|e| e.resolve().map(|r| r.request_id.clone()))
                .collect();
            for entry in &send {
                self.start_send(entry, config);
            }
        }
        self.emit_stats(now, false);
    }

    /// [`Self::gate`] without blocking the thread (the doorbell scan's `plan` point).
    async fn gate_async(&self, point: &str) -> Option<GateMarker> {
        gate_wait_async(self.env.seams.courier_gates.as_deref(), point).await
    }

    /// `NOMO_TEST_COURIER_GATES` (test seam): pause here while `<dir>/<point>` exists. The returned guard
    /// removes `<dir>/<point>.waiting` when the guarded step is over. Blocking, on purpose: this actor's
    /// steps are synchronous (a lock attempt, a plan), so there is nothing for it to do meanwhile.
    fn gate(&self, point: &str) -> Option<GateMarker> {
        let dir = self.env.seams.courier_gates.as_ref()?;
        let gate = dir.join(point);
        if !gate.exists() {
            return None;
        }
        let marker = dir.join(format!("{point}.waiting"));
        fs::write(&marker, "").ok()?;
        let until = Instant::now() + Duration::from_secs(10);
        while gate.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        Some(GateMarker(marker))
    }

    /// Delete one frame unsent, count it, and hand an owed start/update to the debt check.
    fn drop_unsent(&mut self, entry: &PlanEntry, reason: DropReason) {
        self.unlink(&entry.name);
        self.cache.remove(&entry.name);
        if reason == DropReason::Merged {
            self.stats.merged += 1;
        } else {
            self.stats.dropped.bump(reason.as_str());
        }
        if reason == DropReason::Malformed && !self.traced.malformed {
            self.traced.malformed = true;
            self.trace(&Malformed {
                event: "outbox-malformed",
                name: &entry.name,
            });
        }
        // A frame deleted unsent may leave the relay behind: hand it to the debt check, which only marks
        // the session when its record still holds THIS frame's blob. Never for a merged (or superseded)
        // frame: a newer frame of the session is on its way by definition, and when parallel hooks wrote
        // the record out of ts order the record can still hold the OLDER blob — marking it would make the
        // debt net re-send an older state as the newest.
        if let Some(s) = entry.sendable()
            && s.frame.op != Op::Done
            && s.frame.op != Op::End
            && matches!(reason, DropReason::Expired | DropReason::Pairing)
            && let Some(id) = SessionId::parse(&s.frame.session_id)
        {
            let _ = mark_update_pending_at(
                &self.env.paths.sessions_dir(),
                &id,
                s.frame.blob.as_deref(),
            );
        }
    }

    fn deliver_ctx<'a>(&'a self, config: &'a Config) -> DeliverCtx<'a> {
        DeliverCtx {
            paths: &self.env.paths,
            config,
            clock: self.env.seams.clock,
            trace: &self.env.trace,
        }
    }

    /// `startSend`: take the session's lock, re-check the file, reserve the frame, then upload it. All of it
    /// up to the spawn is synchronous, so no scan can plan the frame twice meanwhile.
    fn start_send(&mut self, entry: &Rc<PlanEntry>, config: &Rc<Config>) {
        let Some(s) = entry.sendable() else {
            return;
        };
        let name = entry.name.clone();
        let session = s.frame.session_id.as_str();
        // Another courier may own this session right now: then it sends, and this one looks again on its
        // next scan (the other's delete of the file rings our doorbell).
        let gate = self.gate("lock");
        let acquired = self
            .locks
            .acquire(session, &self.env.trace, self.env.seams.clock.now());
        drop(gate);
        if !acquired {
            return;
        }
        if fs::symlink_metadata(self.outbox().join(&name)).is_err() {
            self.cache.remove(&name);
            self.session_done(&name, session); // already sent (and deleted) by the courier that held the lock before us
            return;
        }
        let queued_ms = u64::try_from((self.now() - entry.written_at).max(0)).unwrap_or(0);
        self.in_flight.insert(
            name.clone(),
            Flight {
                entry: Rc::clone(entry),
                config: Rc::clone(config),
                queued_ms,
            },
        );
        let ctx = self.deliver_ctx(config);
        let frame = frame_ref(&s.frame);
        if let Some(free) = settle_free(&ctx, &frame) {
            self.finish(&name, free);
            return;
        }
        let mut request = relay::event_request(
            &config.url,
            Auth {
                pairing_id: &config.pairing_id,
                pc_secret: &config.pc_secret,
            },
            &s.frame.version,
            tier::local_approvals(&self.env.paths),
            Role::Hook,
            s.frame.body.get().to_owned(),
        );
        request.timeout = COURIER_POST_TIMEOUT;
        // The upload task owns its handles: the client (reqwest's shared pool, so the same warm
        // connection) and the results channel's sender, both made to be cloned into tasks.
        let relay = self.env.relay.clone();
        let results = self.upload_tx.clone();
        tokio::task::spawn_local(async move {
            let started = Instant::now();
            let result = relay.send(&request).await;
            let ms = ms_since(started);
            let _ = results.send(Uploaded { name, result, ms });
        });
    }

    /// Claim one resolve frame and send it: the same request the hook would have sent. The claim is the
    /// delete: of this courier, a second one and the hook taking its frame back, only one deletes the file,
    /// and only that one sends (a double resolve is harmless on the worker one after another, but two at
    /// once can both find the record pending and push the phone twice). Anything but a clean delete leaves
    /// the file for the next look (a Windows scanner holding it for a moment) or to whoever got it.
    fn start_resolve(&mut self, entry: &PlanEntry, config: &Config) {
        let Some(r) = entry.resolve() else {
            return;
        };
        // Everything that can fail comes before the claim: a claimed frame is always sent.
        let Ok(body) = to_js_json(&ResolveBody {
            request_id: &r.request_id,
        }) else {
            return; // a string body always serialises
        };
        let request = decision_resolve_request(
            &config.url,
            Auth {
                pairing_id: &config.pairing_id,
                pc_secret: &config.pc_secret,
            },
            &r.version,
            body,
            RESOLVE_TIMEOUT,
        );
        self.cache.remove(&entry.name);
        if fs::remove_file(self.outbox().join(&entry.name)).is_err() {
            return;
        }
        let wait_ms = u64::try_from((self.now() - entry.written_at).max(0)).unwrap_or(0);
        self.resolving.insert(
            entry.name.clone(),
            ResolveFlight {
                request_id: r.request_id.clone(),
                wait_ms,
            },
        );
        let name = entry.name.clone();
        let relay = self.env.relay.clone();
        let results = self.upload_tx.clone();
        tokio::task::spawn_local(async move {
            let started = Instant::now();
            let result = relay.send(&request).await;
            let ms = ms_since(started);
            let _ = results.send(Uploaded { name, result, ms });
        });
    }

    /// A resolve's answer: one trace line, counted. Nothing to retry (see the module note).
    fn resolved(&mut self, flight: &ResolveFlight, done: &Uploaded) {
        let (status, error) = match &done.result {
            Ok(res) => (Some(res.status), None),
            Err(RelayError::Timeout) => (None, Some("timeout")),
            Err(_) => (None, Some("network")),
        };
        self.stats.resolves += 1;
        // Answered for good (as the hold prune judges its own): remembered for the prune.
        let now = self.now();
        if status.is_some_and(|s| s < 500 && s != 429) {
            self.resolved.push_back((flight.request_id.clone(), now));
        }
        while self.resolved.len() > RESOLVED_KEEP_MAX
            || self
                .resolved
                .front()
                .is_some_and(|(_, at)| now - at > RESOLVED_KEEP_MS)
        {
            self.resolved.pop_front();
        }
        self.trace(&ResolveTrace {
            event: "outbox-resolve",
            request_id: &flight.request_id,
            status,
            error,
            ms: done.ms,
            wait_ms: flight.wait_ms,
        });
    }

    /// An upload's answer: the shared bookkeeping, then the file.
    fn uploaded(&mut self, done: Uploaded) {
        if let Some(flight) = self.resolving.remove(&done.name) {
            self.resolved(&flight, &done);
            self.rescan = true; // a resolve that waited for this slot may go now
            return;
        }
        let Some(flight) = self.in_flight.get(&done.name) else {
            return;
        };
        let (entry, config, queued_ms) = (
            Rc::clone(&flight.entry),
            Rc::clone(&flight.config),
            flight.queued_ms,
        );
        let Some(s) = entry.sendable() else {
            return;
        };
        let opts = DeliverOpts {
            timeout: COURIER_POST_TIMEOUT,
            by: Poster::Courier,
            queued_ms: Some(queued_ms),
            stderr: false,
        };
        // A gone answer for a pairing this courier already tore down (two frames of it were on their way
        // when the second strike landed), or that `config.json` no longer names (the helper's own loop tore
        // it down meanwhile, D31), is moot: the pairing, its config and its strikes are gone, and
        // recording another strike would only bring `gone-strikes` back for a pairing that no longer
        // exists. (TypeScript's answers interleave across awaits, so whether its late strike survives the
        // teardown's delete is down to timing; BS-TR-98 expects none.)
        let gone_status = done
            .result
            .as_ref()
            .ok()
            .map(|r| r.status)
            .filter(|s| *s == 404 || *s == 410);
        let result = match gone_status {
            Some(status)
                if self.torn_down.as_ref() == Some(&config.pairing_id)
                    || !config_names(&self.env.paths, &config.pairing_id) =>
            {
                DeliverResult {
                    outcome: DeliverOutcome::Gone,
                    status: Some(status),
                    error: None,
                    ms: done.ms,
                    retryable: false,
                }
            }
            _ => settle_delivery(
                &self.deliver_ctx(&config),
                &frame_ref(&s.frame),
                &opts,
                done.result,
                done.ms,
            ),
        };
        if result.outcome == DeliverOutcome::Teardown {
            self.torn_down = Some(config.pairing_id.clone());
        }
        self.finish(&done.name, result);
    }

    /// After one delivery attempt (TR-44, TR-45): back-off clock, stats, then the file — deleted, held, or
    /// everything dropped on a teardown — BEFORE the lock goes (the no-duplicate rule).
    fn finish(&mut self, name: &str, result: DeliverResult) {
        let Some(flight) = self.in_flight.get(name) else {
            return;
        };
        let (entry, queued_ms) = (Rc::clone(&flight.entry), flight.queued_ms);
        let Some(s) = entry.sendable() else {
            return;
        };
        let now = self.now();
        let delivered = result.outcome.settled();
        // The shared back-off: a held end's attempt is a real retry (counted either way); any other
        // delivery proves the network is back and clears it, as the debt nets' own deliveries do.
        let (poll_ms, scale) = (self.env.seams.poll_ms, self.env.seams.time_scale);
        if entry.held {
            note_resend(&self.resend, delivered, UnixMillis(now), poll_ms, scale);
        } else if result.outcome == DeliverOutcome::Delivered {
            note_resend(&self.resend, true, UnixMillis(now), poll_ms, scale);
        }
        if !entry.held {
            Stats::sample(&mut self.stats.waits, queued_ms);
        }
        if result.outcome != DeliverOutcome::Free {
            Stats::sample(&mut self.stats.uploads, result.ms);
        }
        if delivered {
            self.stats.sent += 1;
        } else {
            self.stats.failed += 1;
        }
        if result.outcome == DeliverOutcome::Teardown {
            self.drop_all();
        } else if s.frame.op == Op::End && !delivered && result.retryable {
            // An end has no other net: keep it (held) and retry it on the shared back-off clock, at most
            // once per HELD_RETRY_GAP_MS; the planner expires it an hour after the hook wrote it.
            self.held_attempt_at.insert(plain_name(name), now);
            if !entry.held {
                let outbox = self.outbox();
                if fs::rename(outbox.join(name), outbox.join(held_name(name))).is_err() {
                    self.unlink(name);
                }
            }
        } else {
            self.unlink(name);
        }
        self.cache.remove(name);
        self.session_done(name, &s.frame.session_id); // the file is gone (or held) BEFORE the lock goes
        self.rescan = true; // the next frame of this session may go now
    }

    /// The frame is no longer on its way; the last one of its session lets the lock go.
    fn session_done(&mut self, name: &str, session: &str) {
        self.in_flight.remove(name);
        let still_flying = self.in_flight.values().any(|f| {
            f.entry
                .sendable()
                .is_some_and(|s| s.frame.session_id == session)
        });
        if !still_flying {
            self.locks.release(session);
        }
    }

    /// `dropAll()`: delete every frame file unsent (pairing torn down).
    fn drop_all(&mut self) {
        if !self.dir_trusted() {
            return;
        }
        let outbox = self.outbox();
        let Ok(listing) = fs::read_dir(&outbox) else {
            return;
        };
        for entry in listing.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // A resolve frame stays for its hook to take back ("gone" must mean "sent"); the planner drops
            // it once no hook can.
            if parse_outbox_name(&name).is_none()
                || self.cache.get(&name).is_some_and(|e| e.resolve().is_some())
            {
                continue;
            }
            let _ = fs::remove_file(outbox.join(&name));
            self.cache.remove(&name);
        }
        self.waiting.clear();
        self.held_count = 0;
    }

    /// Count the fallback log's reasons and delete it. Rename first, then read: a hook appending between a
    /// read and an unlink would be lost; after the rename it simply starts a fresh file. A `.reading` file
    /// whose pid is dead is a reader that died mid-read (SIGKILL, power loss): it is claimed (renamed to
    /// ours, so two couriers never count it twice), counted here and deleted. A live pid's is never
    /// touched. Every name this process takes is unique (`<log>.<pid>.reading.<n>`). A claimed file is
    /// read never through a link, only if it is a regular file, at most `FALLBACK_LOG_MAX_BYTES`, and only
    /// lines naming a `FallbackReason` are counted — nothing else in it ever reaches the trace.
    fn read_fallbacks(&mut self) -> Counts {
        let mut counts = Counts::default();
        if !self.dir_trusted() {
            return counts;
        }
        let log = self.env.paths.outbox_fallbacks();
        let pid = std::process::id();
        let mut taken: Vec<PathBuf> = Vec::new();
        let mine = self.claim_name(&log, pid);
        if fs::rename(&log, &mine).is_ok() {
            taken.push(mine);
        }
        let (Some(dir), Some(base)) = (log.parent(), log.file_name().and_then(|n| n.to_str()))
        else {
            return counts;
        };
        let stale_prefix = format!("{base}.");
        if let Ok(listing) = fs::read_dir(dir) {
            for entry in listing.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                // `^<base>\.(\d+)\.reading`.
                let owner = name
                    .strip_prefix(&stale_prefix)
                    .and_then(|rest| rest.split_once(".reading"))
                    .map(|(digits, _)| digits)
                    .filter(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|d| d.parse::<u32>().ok())
                    .unwrap_or(0);
                if owner == 0 || owner == pid || procs::alive(Pid(owner)) {
                    continue;
                }
                let claimed = self.claim_name(&log, pid);
                if fs::rename(dir.join(&name), &claimed).is_ok() {
                    taken.push(claimed);
                }
            }
        }
        let limit = usize::try_from(FALLBACK_LOG_MAX_BYTES).unwrap_or(usize::MAX);
        for path in taken {
            let raw = fsx::read_state_prefix(&path, limit).unwrap_or_default();
            let _ = fs::remove_file(&path);
            for line in raw.split('\n') {
                let reason = js_trim(line);
                if let Some(known) = FALLBACK_REASONS.iter().find(|r| r.as_str() == reason) {
                    counts.bump(known.as_str());
                }
            }
        }
        counts
    }

    fn claim_name(&mut self, log: &Path, pid: u32) -> PathBuf {
        let n = self.fallback_reads;
        self.fallback_reads += 1;
        let mut name = log.as_os_str().to_owned();
        name.push(format!(".{pid}.reading.{n}"));
        PathBuf::from(name)
    }

    /// The `outbox-stats` line, every [`OUTBOX_STATS_EVERY_MS`] (and forced on stop), only when there was
    /// traffic.
    fn emit_stats(&mut self, now: i64, force: bool) {
        if !force && now - self.stats_since < OUTBOX_STATS_EVERY_MS {
            return;
        }
        let s = std::mem::take(&mut self.stats);
        let since = std::mem::replace(&mut self.stats_since, now);
        let fallbacks = self.read_fallbacks();
        let traffic = s.seen
            + s.resolves
            + s.sent
            + s.failed
            + s.merged
            + u64::try_from(s.dropped.0.len() + fallbacks.0.len()).unwrap_or(u64::MAX);
        if traffic == 0 {
            return;
        }
        self.trace(&StatsLine {
            event: "outbox-stats",
            window_ms: now - since,
            written: s.seen,
            sent: s.sent,
            merged: s.merged,
            failed: s.failed,
            resolves: s.resolves,
            dropped: &s.dropped,
            wait_p50: pct(&s.waits, 0.5),
            wait_p90: pct(&s.waits, 0.9),
            wait_max: s.waits.iter().copied().max(),
            upload_p50: pct(&s.uploads, 0.5),
            upload_p90: pct(&s.uploads, 0.9),
            fallbacks: &fallbacks,
        });
    }
}

/// `NOMO_TEST_COURIER_GATES` (test seam), awaited: while `<dir>/<point>` exists, wait (at most 10 s) with
/// `<dir>/<point>.waiting` on disk; the returned marker removes it when dropped. Also the helper loop's
/// `sweep` point (`helper/run.rs`).
pub async fn gate_wait_async(dir: Option<&std::path::Path>, point: &str) -> Option<GateMarker> {
    let dir = dir?;
    let gate = dir.join(point);
    if !gate.exists() {
        return None;
    }
    let marker = dir.join(format!("{point}.waiting"));
    fs::write(&marker, "").ok()?;
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    while gate.exists() && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Some(GateMarker(marker))
}

/// A courier gate's `.waiting` marker, removed when the guarded step is over (test seam).
#[derive(Debug)]
pub struct GateMarker(std::path::PathBuf);

impl Drop for GateMarker {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Does `config.json` still hold this pairing (D31)? A missing, pending or other pairing's config does not.
fn config_names(paths: &crate::base::paths::StatePaths, pairing: &PairingId) -> bool {
    crate::base::config::load_config(paths).is_some_and(|c| &c.pairing_id == pairing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn actor(dir: &Path) -> Actor {
        actor_with_wakes(dir).0
    }

    /// An actor and the receiving end of its doorbell.
    fn actor_with_wakes(dir: &Path) -> (Actor, mpsc::Receiver<()>) {
        let paths = StatePaths::at(dir);
        let seams = Seams::from_env(&|_: &str| None);
        let env = CourierEnv {
            trace: TraceFile::new(paths.session_trace()),
            paths,
            seams,
            relay: RelayClient::new().unwrap(),
        };
        let (wake_tx, wake_rx) = mpsc::channel(1);
        let (upload_tx, _upload_rx) = mpsc::unbounded_channel();
        let (view_tx, _view) = watch::channel(View::default());
        let actor = Actor::new(
            env,
            Rc::new(Cell::new(ResendBackoff::default())),
            wake_tx,
            upload_tx,
            view_tx,
        );
        (actor, wake_rx)
    }

    /// An actor and a [`Courier`] handle reading the view it publishes (no command channel behind it).
    fn actor_and_courier(dir: &Path) -> (Actor, Courier) {
        let paths = StatePaths::at(dir);
        let env = CourierEnv {
            trace: TraceFile::new(paths.session_trace()),
            paths,
            seams: Seams::from_env(&|_: &str| None),
            relay: RelayClient::new().unwrap(),
        };
        let (wake_tx, _wake_rx) = mpsc::channel(1);
        let (upload_tx, _upload_rx) = mpsc::unbounded_channel();
        let (view_tx, view) = watch::channel(View::default());
        let actor = Actor::new(
            env,
            Rc::new(Cell::new(ResendBackoff::default())),
            wake_tx,
            upload_tx,
            view_tx,
        );
        let (commands, _) = mpsc::unbounded_channel();
        (actor, Courier { commands, view })
    }

    fn frame_text(session: &str, ts: i64) -> String {
        format!(
            r#"{{"v":1,"sessionId":"{session}","op":"update","prio":0,"pairingId":"0123456789abcdef0123456789abcdef","agent":"claude","event":"PostToolUse","version":"2.5.4","writtenAt":{ts},"body":{{"v":2,"sessionId":"{session}","op":"update","prio":0,"ts":{ts},"blob":"QUJD"}}}}"#
        )
    }

    /// A deleted and re-made `outbox/` is watched again: the old watch ends, and the courier's next
    /// `ensure_watching` (its last ring, or the sweep) watches the new folder, which then rings.
    #[test]
    fn a_remade_outbox_is_watched_again() {
        let dir = TestDir::new("courier-rewatch");
        let (mut actor, mut wakes) = actor_with_wakes(dir.path());
        let outbox = actor.outbox();
        fs::create_dir_all(&outbox).unwrap();
        actor.ensure_watching();
        assert!(actor.watch.is_some());
        fs::remove_dir(&outbox).unwrap();
        fs::create_dir(&outbox).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while actor.watch.as_ref().is_some_and(|w| w.watch.is_alive())
            && std::time::Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        actor.ensure_watching();
        let w = actor.watch.as_ref().unwrap();
        assert!(w.watch.is_alive());
        // No "the `(dev, ino)` changed" check: Linux file systems hand the re-made folder the freed inode
        // number (seen on ext4 in CI). The ring below proves the NEW folder is watched.
        assert_eq!(Some(w.dir), fsx::dir_id(&outbox));
        // And it rings for a frame written into the new folder.
        while wakes.try_recv().is_ok() {}
        fs::write(
            outbox.join("1700000000000-1-0.json"),
            frame_text("s1", 1_700_000_000_000),
        )
        .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let mut rang = false;
        while !rang && std::time::Instant::now() < until {
            rang = wakes.try_recv().is_ok();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(rang);
    }

    /// A resolve frame: claimed by its delete and sent once (a second frame of the same request is merged
    /// away), its answer traced and counted; a frame someone else deleted first is never sent.
    #[tokio::test(flavor = "current_thread")]
    async fn a_resolve_frame_is_claimed_sent_once_and_traced() {
        use crate::outbox::frame::{NewResolveFrame, write_resolve_frame};
        const PAIRING: &str = "0123456789abcdef0123456789abcdef";
        let dir = TestDir::new("courier-resolve");
        let paths = StatePaths::at(dir.path());
        fs::create_dir_all(paths.outbox_dir()).unwrap();
        // Nothing listens on port 9: the resolve fails fast with a network error.
        fs::write(
            paths.config(),
            format!(
                r#"{{"url":"http://127.0.0.1:9","pairingId":"{PAIRING}","pcSecret":"s","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}"#
            ),
        )
        .unwrap();
        let env = CourierEnv {
            trace: TraceFile::new(paths.session_trace()),
            paths: paths.clone(),
            seams: Seams::from_env(&|_: &str| None),
            relay: RelayClient::new().unwrap(),
        };
        let (wake_tx, _wake_rx) = mpsc::channel(1);
        let (upload_tx, mut upload_rx) = mpsc::unbounded_channel();
        let (view_tx, view) = watch::channel(View::default());
        let mut a = Actor::new(
            env,
            Rc::new(Cell::new(ResendBackoff::default())),
            wake_tx,
            upload_tx,
            view_tx,
        );
        let now = a.now();
        for at in [now - 2, now - 1] {
            let frame = NewResolveFrame::new("R1", PAIRING, "2.5.8", UnixMillis(at));
            write_resolve_frame(&paths, &frame).unwrap();
        }
        tokio::task::LocalSet::new()
            .run_until(async {
                a.scan_once();
                assert_eq!(fs::read_dir(paths.outbox_dir()).unwrap().count(), 0);
                assert_eq!(a.resolving.len(), 1);
                assert_eq!(a.stats.merged, 1);
                a.publish();
                assert!(
                    view.borrow().resolving.contains("R1"),
                    "pending() keeps the helper up"
                );
                let done = upload_rx.recv().await.unwrap();
                a.uploaded(done);
            })
            .await;
        assert!(a.resolving.is_empty());
        assert_eq!(a.stats.resolves, 1);
        let trace = fs::read_to_string(paths.session_trace()).unwrap();
        assert!(
            trace.contains(r#""event":"outbox-resolve","requestId":"R1","error":"network","ms":"#),
            "{trace}"
        );

        // The hook took its frame back before the claim: nothing is sent.
        let frame = NewResolveFrame::new("R2", PAIRING, "2.5.8", UnixMillis(now));
        let name = write_resolve_frame(&paths, &frame).unwrap();
        let entry = Rc::new(PlanEntry {
            name: name.clone(),
            written_at: now,
            held: false,
            content: match check_outbox_frame(
                &fs::read_to_string(paths.outbox_dir().join(&name)).unwrap(),
            ) {
                FrameCheck::Resolve(r) => Content::Resolve(r),
                other => panic!("{other:?}"),
            },
        });
        fs::remove_file(paths.outbox_dir().join(&name)).unwrap();
        let config = parse_config(&fs::read_to_string(paths.config()).unwrap()).unwrap();
        a.start_resolve(&entry, &config);
        assert!(a.resolving.is_empty());
    }

    /// RUST-STYLE 6: at most `RESOLVE_MAX_IN_FLIGHT` resolves on their way, the rest wait (counted for
    /// `pending()`); a frame under another pairing is left for its hook to take back, never deleted unsent
    /// while it could.
    #[tokio::test(flavor = "current_thread")]
    async fn resolves_are_capped_and_an_unsendable_one_is_left_for_its_hook() {
        use crate::outbox::frame::{NewResolveFrame, write_resolve_frame};
        const PAIRING: &str = "0123456789abcdef0123456789abcdef";
        let dir = TestDir::new("courier-resolve-cap");
        let (mut a, courier) = actor_and_courier(dir.path());
        let paths = a.env.paths.clone();
        fs::create_dir_all(paths.outbox_dir()).unwrap();
        fs::write(
            paths.config(),
            format!(
                r#"{{"url":"http://127.0.0.1:9","pairingId":"{PAIRING}","pcSecret":"s","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}"#
            ),
        )
        .unwrap();
        let now = a.now();
        let total = RESOLVE_MAX_IN_FLIGHT + 2;
        for n in 0..total {
            let id = format!("R{n}");
            let frame = NewResolveFrame::new(&id, PAIRING, "2.5.8", UnixMillis(now));
            write_resolve_frame(&paths, &frame).unwrap();
        }
        let other = NewResolveFrame::new(
            "OTHER",
            "ffffffffffffffffffffffffffffffff",
            "2.5.8",
            UnixMillis(now),
        );
        let other = write_resolve_frame(&paths, &other).unwrap();
        tokio::task::LocalSet::new()
            .run_until(async {
                a.scan_once();
                assert_eq!(a.resolving.len(), RESOLVE_MAX_IN_FLIGHT);
                assert_eq!(a.resolves_waiting, 2);
                a.publish();
                let waiting: Vec<&String> = a.resolves_later.iter().collect();
                assert_eq!(waiting.len(), 2);
                // The prune holds off on a card the courier will send once a slot frees.
                assert_eq!(courier.resolve_state(waiting[0]), ResolveState::Sending);
                // The two waiting and the other pairing's are still on disk.
                assert_eq!(fs::read_dir(paths.outbox_dir()).unwrap().count(), 3);
                assert!(paths.outbox_dir().join(&other).exists());
            })
            .await;
    }

    /// A resolve frame seen while `config.json` cannot be read is one the courier will send at its next
    /// look: the prune holds off on its card, but `pending()` does not keep the helper up for it.
    #[test]
    fn a_resolve_seen_with_an_unreadable_pairing_is_named_for_the_prune_only() {
        use crate::outbox::frame::{NewResolveFrame, write_resolve_frame};
        let dir = TestDir::new("courier-resolve-unknown");
        let (mut a, courier) = actor_and_courier(dir.path());
        let paths = a.env.paths.clone();
        fs::create_dir_all(paths.outbox_dir()).unwrap();
        fs::write(paths.config(), "{\"url\":").unwrap(); // half-written: Pairing::Unknown
        a.resolves_waiting = 3; // left from an earlier scan
        let now = a.now();
        let frame = NewResolveFrame::new(
            "R1",
            "0123456789abcdef0123456789abcdef",
            "2.5.8",
            UnixMillis(now),
        );
        write_resolve_frame(&paths, &frame).unwrap();
        a.scan_once();
        a.publish();
        assert_eq!(courier.resolve_state("R1"), ResolveState::Sending);
        assert_eq!(courier.resolve_state("R2"), ResolveState::Idle);
        assert_eq!(courier.pending(), 0);
        assert_eq!(fs::read_dir(paths.outbox_dir()).unwrap().count(), 1);
    }

    #[test]
    fn percentiles_use_the_rounded_index() {
        assert_eq!(pct(&[], 0.5), None);
        assert_eq!(pct(&[7], 0.9), Some(7));
        // floor(p*(n-1)+0.5): n=4, p=0.5 → index 2; p=0.9 → index 3.
        assert_eq!(pct(&[40, 10, 30, 20], 0.5), Some(30));
        assert_eq!(pct(&[40, 10, 30, 20], 0.9), Some(40));
    }

    #[test]
    fn stats_samples_stop_at_the_cap() {
        let mut samples = Vec::new();
        for n in 0..(SAMPLE_CAP as u64 + 500) {
            Stats::sample(&mut samples, n);
        }
        assert_eq!(samples.len(), SAMPLE_CAP);
        assert_eq!(samples.last().copied(), Some(SAMPLE_CAP as u64 - 1));
    }

    #[test]
    fn counts_keep_first_counted_order() {
        let mut c = Counts::default();
        c.bump("stuck");
        c.bump("switch");
        c.bump("stuck");
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            r#"{"stuck":2,"switch":1}"#
        );
    }

    /// The parsed-frame cache holds only names of the latest listing, never more than `FRAME_CACHE_MAX`.
    #[test]
    fn the_frame_cache_is_bounded_and_pruned_to_the_listing() {
        let dir = TestDir::new("courier-cache");
        let mut a = actor(dir.path());
        let outbox = a.outbox();
        fs::create_dir_all(&outbox).unwrap();
        // A config that exists but does not parse: the scan reads and caches, then sends and deletes nothing.
        fs::write(a.env.paths.config(), "{\"url\":").unwrap();
        let now = a.now();
        let total = FRAME_CACHE_MAX + 44;
        for n in 0..total {
            let ts = now + i64::try_from(n).unwrap();
            fs::write(
                outbox.join(format!("{ts:013}-1-{n}.json")),
                frame_text(&format!("s{n}"), ts),
            )
            .unwrap();
        }
        a.scan_once();
        assert_eq!(a.cache.len(), FRAME_CACHE_MAX);
        assert_eq!(fs::read_dir(&outbox).unwrap().count(), total);
        let mut names: Vec<PathBuf> = fs::read_dir(&outbox)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        names.sort();
        for path in names.iter().skip(10) {
            fs::remove_file(path).unwrap();
        }
        a.scan_once();
        assert!(a.cache.len() <= 10, "{}", a.cache.len());
        assert!(a.cache.keys().all(|name| outbox.join(name).exists()));
    }

    /// The fallback log: renamed, read never through a link and only for known reasons, then deleted.
    #[cfg(unix)] // plants a Unix symbolic link (a Windows one needs a privilege)
    #[test]
    fn the_fallback_log_counts_only_known_reasons_and_never_follows_a_link() {
        let dir = TestDir::new("courier-fallbacks");
        let mut a = actor(dir.path());
        let log = a.env.paths.outbox_fallbacks();
        fs::write(&log, "stuck\nnot-a-reason\n switch \nstuck\n").unwrap();
        let secret = dir.path().join("secret");
        fs::write(&secret, "full\n").unwrap();
        let mut dead = log.as_os_str().to_owned();
        dead.push(".999999.reading.0");
        std::os::unix::fs::symlink(&secret, PathBuf::from(&dead)).unwrap();
        let counts = a.read_fallbacks();
        assert_eq!(
            serde_json::to_string(&counts).unwrap(),
            r#"{"stuck":2,"switch":1}"#
        );
        assert_eq!(fs::read_to_string(&secret).unwrap(), "full\n");
        let left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("outbox-fallbacks"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// TR-38: scans are serialised and a wake during a scan buys exactly ONE more. TypeScript did it with a
    /// `rescan` flag the running scan loops on; here every scan runs synchronously on the courier's one
    /// task, and wakes arrive through a capacity-1 doorbell (`try_send`, a full slot is the same ring).
    /// Driven through the real `run` loop, a doorbell scan paused at the `plan` gate (before its listing):
    /// rings meanwhile coalesce into one pending wake, which is NOT taken while the scan runs (no second,
    /// overlapping scan); once the scan ends that one wake is taken, then the courier rests until the next
    /// ring, which scans again.
    #[tokio::test(flavor = "current_thread")]
    async fn a_wake_during_a_scan_buys_exactly_one_more_scan() {
        async fn until(what: &str, mut check: impl FnMut() -> bool) {
            for _ in 0..400 {
                if check() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("{what} never happened");
        }
        // The production doorbell: capacity 1, rung with `try_send`.
        let source = include_str!("courier.rs");
        let body = |signature: &str| {
            let at = source.find(signature).unwrap();
            &source[at..at + source[at..].find("\n    }\n").unwrap()]
        };
        assert!(body("pub async fn start(").contains("let (wake_tx, wake_rx) = mpsc::channel(1);"));
        assert!(
            body("fn ensure_watching(&mut self) {\n        if self.stopped")
                .contains("let _ = wake.try_send(());")
        );

        let dir = TestDir::new("courier-rescan");
        let gates = dir.path().join("gates");
        fs::create_dir_all(&gates).unwrap();
        let paths = StatePaths::at(dir.path());
        fs::create_dir_all(paths.outbox_dir()).unwrap();
        let mut seams = Seams::from_env(&|_: &str| None);
        seams.courier_gates = Some(gates.clone());
        let env = CourierEnv {
            trace: TraceFile::new(paths.session_trace()),
            paths,
            seams,
            relay: RelayClient::new().unwrap(),
        };
        let (wake_tx, wake_rx) = mpsc::channel(1);
        let (upload_tx, upload_rx) = mpsc::unbounded_channel();
        let (view_tx, _view) = watch::channel(View::default());
        let (_commands, command_rx) = mpsc::unbounded_channel();
        let ring = wake_tx.clone();
        let actor = Actor::new(
            env,
            Rc::new(Cell::new(ResendBackoff::default())),
            wake_tx,
            upload_tx,
            view_tx,
        );
        let gate = gates.join("plan");
        let paused = gates.join("plan.waiting");
        tokio::task::LocalSet::new()
            .run_until(async {
                fs::write(&gate, "").unwrap();
                ring.try_send(()).unwrap();
                tokio::task::spawn_local(actor.run(command_rx, wake_rx, upload_rx));
                until("the first scan pausing", || paused.exists()).await;
                // A burst of rings while the scan runs: one pending wake, the rest are the same ring.
                let rings: Vec<bool> = (0..3).map(|_| ring.try_send(()).is_ok()).collect();
                assert_eq!(rings, [true, false, false]);
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(ring.capacity(), 0, "no overlapping scan takes the wake");
                assert!(paused.exists());
                // The scan ends; the one pending wake is taken (its scan runs, ungated now).
                fs::remove_file(&gate).unwrap();
                until("the pending wake being taken", || {
                    ring.capacity() == 1 && !paused.exists()
                })
                .await;
                // Then nothing scans until the next ring.
                fs::write(&gate, "").unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(!paused.exists(), "no scan without a wake");
                ring.try_send(()).unwrap();
                until("the next ring's scan", || paused.exists()).await;
                fs::remove_file(&gate).unwrap();
                until("the last scan ending", || !paused.exists()).await;
            })
            .await;
    }
}
