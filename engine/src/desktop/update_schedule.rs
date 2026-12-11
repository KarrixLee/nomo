//! When the installed Nomo Desktop checks for its own signed update (NOM-368, PR 3; no TypeScript original). One
//! thread, asleep almost all the time; the check itself is `<install>\nomo.exe update --background` (the Mac
//! app's `Contents/MacOS/nomo update --background` since NOM-341 slice 8) (`self_update`), a child process, so a
//! crash or a hang there never touches the companion.
//!
//! WHEN: the first check [`FIRST_DELAY`] plus up to [`FIRST_SPREAD`] after the start, then `last_ok` (from
//! `update-state.json`, so a `nomo update` by hand moves it too) plus [`DAILY`] plus up to [`DAILY_SPREAD`],
//! rolled once per check. A check that fails (exit not 0, or no start at all) backs off 1, 2, 4, 8, 16 h, then
//! [`DAILY`]. Every random spread keeps a million computers from asking at the same second.
//!
//! NO POLLING: the thread sleeps until the check is due, at most [`MAX_SLEEP`] (1 h) at a time, in a timed
//! wait on a channel that the companion's end wakes. The cap is for Windows, whose timeouts do not count time
//! asleep (a laptop shut for a night would otherwise push the check a night late); each wake reckons the due
//! time again by the wall clock, and a clock set back is rebased onto the new one ([`Plan::due`]). No FFI for
//! wake timers.
//!
//! ONLY WHEN IDLE: no live remote-approval hold and no file in `sessions/` changed in the last [`QUIET`]. A busy
//! computer is looked at again after [`QUIET`].
//!
//! NEVER STARTED: while the release key is a placeholder, or in a developer's build without its update seam
//! (`has_source`: one in-memory compare of the key bytes at start, then no thread and no child), or with
//! `NOMO_DISABLE_AUTOUPDATE` set. The `no-auto-update` flag (`nomo update --off`) is read before each check:
//! it can come and go while the companion runs.
//!
//! WHAT IT LINKS (NOM-371): this runs inside Nomo Desktop, which links everything it calls. So it asks
//! [`update_keys`] (no crypto) whether a key is there, never `update_manifest` or `self_update::Source` (their
//! on-curve check pulled 662 KB of AWS-LC into the companion), and reads `last_ok` as one integer
//! ([`self_update::last_ok_at`], no date parser: 150 KB). Verifying is the child's job.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use super::{self_update, update_keys};
use crate::base::clock::{Clock, UnixMillis};
use crate::base::fsx;
use crate::base::paths::{EnvLookup, StatePaths};
use crate::base::trace::TraceFile;
use crate::helper::nets::hold_prune::decision_hold_is_live;
use crate::helper::ownership;
use crate::session::SessionId;
use crate::session::marker::DECISION_HOLD_SUFFIX;

const HOUR: Duration = Duration::from_hours(1);

/// The first check: at least this long after the start (the login rush is over)...
pub const FIRST_DELAY: Duration = Duration::from_mins(5);
/// ...plus up to this much more (5 to 30 minutes in all).
pub const FIRST_SPREAD: Duration = Duration::from_mins(25);
/// Between checks that ended well...
pub const DAILY: Duration = Duration::from_hours(24);
/// ...plus up to this much more.
pub const DAILY_SPREAD: Duration = Duration::from_hours(2);
/// The longest one sleep lasts: a computer that wakes from a night shut checks within this of the due time
/// (one wake an hour costs nothing).
pub const MAX_SLEEP: Duration = Duration::from_hours(1);
/// A session file changed this recently, or a live hold: the computer is busy.
pub const QUIET: Duration = Duration::from_mins(10);

/// The wait after the `n`th failure in a row: 1, 2, 4, 8, 16 h, then [`DAILY`].
pub fn back_off(fails: u32) -> Duration {
    match fails {
        0 => Duration::ZERO,
        1..=5 => HOUR * (1 << (fails - 1)),
        _ => DAILY,
    }
}

/// What the schedule needs from the world: the clock, the sleep, the dice and the check. [`Real`] is the
/// world; the tests bring a stand-in.
pub trait Host {
    fn now(&self) -> SystemTime;
    /// Sleep for `d`; `true` when the companion is ending instead (the schedule stops).
    fn sleep(&mut self, d: Duration) -> bool;
    /// A random duration below `spread`.
    fn jitter(&mut self, spread: Duration) -> Duration;
    /// Run one check and wait for it: did it end well (exit 0)?
    fn check(&mut self) -> bool;
}

/// Where the schedule stands: when it started, its last check and how many checks in a row failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    started: SystemTime,
    /// Below [`FIRST_SPREAD`].
    first_jitter: Duration,
    last_check: Option<SystemTime>,
    fails: u32,
    /// This cycle's daily spread, rolled once per check so a wake never moves the check.
    jitter: Duration,
    /// Off or busy: not before this.
    not_before: Option<SystemTime>,
}

impl Plan {
    /// The plan of a companion that started at `now`; `first_jitter` below [`FIRST_SPREAD`].
    pub fn new(now: SystemTime, first_jitter: Duration) -> Self {
        Plan {
            started: now,
            first_jitter,
            last_check: None,
            fails: 0,
            jitter: Duration::ZERO,
            not_before: None,
        }
    }

    /// When the next check is due. `last_ok`: `update-state.json`'s, which a check by hand also moves.
    ///
    /// A CLOCK SET BACK: every time stored as past that is now in the future (the start, the last check) is
    /// moved to `now` and KEPT there, so the target is reckoned by the new clock and stops moving; a put-off is
    /// cut to the longest one ([`MAX_SLEEP`]). A `last_ok` in the future is not believed at all: it neither
    /// moves the daily check nor ends a back-off.
    pub fn due(&mut self, last_ok: Option<SystemTime>, now: SystemTime) -> SystemTime {
        self.started = self.started.min(now);
        self.last_check = self.last_check.map(|at| at.min(now));
        self.not_before = self.not_before.map(|nb| nb.min(now + MAX_SLEEP));
        let last_ok = last_ok.filter(|ok| *ok <= now);
        let planned = match self.last_check {
            None => self.started + FIRST_DELAY + self.first_jitter,
            Some(at) => {
                let ok_since = last_ok.is_some_and(|ok| ok > at);
                if self.fails > 0 && !ok_since {
                    at + back_off(self.fails)
                } else {
                    // Our own check is the floor: one that ended well without writing the file.
                    last_ok.map_or(at, |ok| ok.max(at)) + DAILY + self.jitter
                }
            }
        };
        self.not_before.map_or(planned, |nb| planned.max(nb))
    }

    /// A check ran at `now` and ended well (`ok`) or not; `jitter` is the next cycle's, below [`DAILY_SPREAD`].
    pub fn checked(&mut self, now: SystemTime, ok: bool, jitter: Duration) {
        self.last_check = Some(now);
        self.fails = if ok { 0 } else { self.fails.saturating_add(1) };
        self.jitter = jitter;
        self.not_before = None;
    }

    /// Nothing ran (off, or busy): look again at `at` at the earliest.
    pub fn put_off(&mut self, at: SystemTime) {
        self.not_before = Some(at);
    }
}

/// Why a due check did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// `nomo update --off`.
    Off,
    /// A live hold, or a session file changed within [`QUIET`].
    Busy,
}

/// May a check run now? The flag is read every time; [`NOMO_DISABLE_AUTOUPDATE`](self_update::OFF_VAR) is
/// handled once, before the thread starts.
///
/// # Errors
///
/// Why not ([`Skip`]).
pub fn gate(paths: &StatePaths, now: SystemTime) -> Result<(), Skip> {
    if fsx::flag_exists(&paths.no_auto_update()) {
        return Err(Skip::Off);
    }
    if !sessions_idle(&paths.sessions_dir(), now) {
        return Err(Skip::Busy);
    }
    Ok(())
}

/// No live hold (`decision_hold_is_live`, the helper's own rule) and no file in `dir` changed within [`QUIET`]
/// before `now`. A file stamped in the future (a clock set back) is not counted: it would hold updates off
/// for as long. A folder that is missing or cannot be read counts as idle: an update is a smaller harm than
/// no update ever.
pub fn sessions_idle(dir: &Path, now: SystemTime) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    let now_ms = UnixMillis(
        now.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
    );
    for entry in entries.flatten() {
        let changed = entry.metadata().and_then(|m| m.modified());
        if changed.is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age < QUIET)) {
            return false;
        }
        let name = entry.file_name();
        let hold = name
            .to_str()
            .and_then(|n| n.strip_suffix(DECISION_HOLD_SUFFIX))
            .and_then(SessionId::parse);
        if hold.is_some_and(|id| decision_hold_is_live(dir, &id, now_ms)) {
            return false;
        }
    }
    true
}

/// THE SCHEDULE: sleep toward the due time (at most [`MAX_SLEEP`] at a time), and at each wake reckon it
/// again by the wall clock and the file (a check by hand, a clock set back); once due, look at the gate,
/// check, plan the next one. Returns when the host says the companion is ending.
pub fn run(paths: &StatePaths, host: &mut dyn Host) {
    let start = host.now();
    let mut plan = Plan::new(start, host.jitter(FIRST_SPREAD));
    loop {
        let now = host.now();
        let due = plan.due(self_update::last_ok_at(paths), now);
        if let Ok(left) = due.duration_since(now)
            && !left.is_zero()
        {
            if host.sleep(left.min(MAX_SLEEP)) {
                return;
            }
            continue;
        }
        match gate(paths, now) {
            // The flag is read again at the next wake.
            Err(Skip::Off) => plan.put_off(now + MAX_SLEEP),
            Err(Skip::Busy) => plan.put_off(now + QUIET),
            Ok(()) => {
                let ok = host.check();
                let jitter = host.jitter(DAILY_SPREAD);
                plan.checked(host.now(), ok, jitter);
            }
        }
    }
}

/// The running schedule. Dropping it wakes the thread, which then ends.
#[derive(Debug)]
pub struct Scheduler {
    _stop: Sender<()>,
}

/// Start the schedule in a thread of its own, unless it would never check ([`scheduled`]). `engine` is the
/// `nomo.exe` beside the installed companion (the Mac app's `Contents/MacOS/nomo`).
pub fn start(paths: &StatePaths, engine: &Path, env: &impl EnvLookup) -> Option<Scheduler> {
    if !scheduled(env, has_source(env)) {
        return None;
    }
    let (stop, stopped) = mpsc::channel();
    let mut host = Real {
        engine: engine.to_owned(),
        // The child's state folder is ours, absolute (we left the folder a relative one was meant against).
        state_dir: env("NOMO_CC_DIR")
            .filter(|v| !v.is_empty())
            .map(|_| paths.root().to_owned()),
        trace: TraceFile::new(paths.session_trace()),
        stopped,
    };
    let trace = TraceFile::new(paths.session_trace());
    // The thread owns its copy: it lives as long as the companion.
    let paths = paths.clone();
    let spawned = std::thread::Builder::new()
        .name("nomo-update-schedule".to_owned())
        .spawn(move || run(&paths, &mut host));
    match spawned {
        Ok(_) => Some(Scheduler { _stop: stop }),
        Err(e) => {
            note(&trace, "no-thread", &e.kind().to_string());
            None
        }
    }
}

/// Will a schedule ever check? Not with `NOMO_DISABLE_AUTOUPDATE`, nor without an update source
/// (`has_source`). Both are fixed for the companion's life.
pub fn scheduled(env: &impl EnvLookup, has_source: bool) -> bool {
    has_source && !self_update::env_off(env)
}

/// Could a check here ever find an update? The same choice `self_update::Source::from_env` makes, without its
/// key parse: a developer's build only with its seam ([`self_update::MANIFEST_URL_VAR`]), a release build only
/// with the owner's key in place of the placeholder. One case differs: a key that is not the placeholder but not
/// a P-256 point either starts a schedule whose checks answer "not configured". Release CI fails such a key
/// (`nomo --update-keys` says `invalid`), so no shipped build has one.
fn has_source(env: &impl EnvLookup) -> bool {
    source_in(
        crate::hook::shim_upkeep::DEV_BUILD,
        update_keys::main_key_is_placeholder(),
        env,
    )
}

/// `has_source` for either kind of build, so the tests cover both.
fn source_in(dev_build: bool, placeholder_key: bool, env: &impl EnvLookup) -> bool {
    if dev_build {
        env(self_update::MANIFEST_URL_VAR).is_some_and(|url| !url.is_empty())
    } else {
        !placeholder_key
    }
}

/// The test seams and per-process markers the engine reads (`base/seams.rs` and the few read elsewhere), by
/// name; every `NOMO_TEST_*` and `*_TEST_*` name is one too ([`seam_vars`]). A test checks that every name
/// `base/seams.rs` reads is denied.
const SEAMS: [&str; 19] = [
    // base/seams.rs
    "NOMO_POLL_MS",
    "NOMO_IDLE_GRACE_MS",
    "NOMO_HOLD_POLL_MS",
    "NOMO_TIME_SCALE",
    "NOMO_NO_SERVICES",
    "NOMO_CODEX_REQUIREMENTS_PATH",
    "NOMO_SKIP_WATCHDOG",
    "NOMO_OUTBOX",
    "NOMO_NOTIFY_DEFER_MS",
    // read elsewhere
    "NOMO_APPROVE_ENTRY_CAP_MS",
    "NOMO_APPROVE_HOLD_DEADLINE_MS",
    "NOMO_AGY_BIN",
    "NOMO_AGY_SYNC",
    "NOMO_DEVIN_CONFIG",
    "NOMO_WORKER_URL",
    "NOMO_DEV_UPKEEP",
    "NOMO_CQ_DB",
    "NOMO_CQ_IDS",
    "NOMO_HOOK_PPID",
];

/// The variables the check must not inherit: the test seams (a DENY-list, [`SEAMS`] plus every `NOMO_TEST_*`
/// and `*_TEST_*`: `NOMO_SKIP_WATCHDOG` would make the update skip restarting Nomo Desktop), and the state
/// folder, which is set again explicitly. Everything else passes, the user's own settings included:
/// `NOMO_ALLOW_ELEVATED` (an account that always runs elevated, the built-in Administrator or a remote `WinRM` session, would fail
/// every check without it), the developer's update seam, the proxy, `SystemRoot`; the restarted Nomo Desktop
/// and its helper inherit them in turn. Windows names are case-insensitive, so the match is too.
pub fn seam_vars(names: impl Iterator<Item = OsString>) -> Vec<OsString> {
    names
        .filter(|name| {
            name.to_str().is_some_and(|n| {
                let upper = n.to_ascii_uppercase();
                crate::base::paths::is_test_seam(n)
                    || upper == "NOMO_CC_DIR"
                    || SEAMS.contains(&upper.as_str())
            })
        })
        .collect()
}

/// The world.
struct Real {
    engine: PathBuf,
    state_dir: Option<PathBuf>,
    trace: TraceFile,
    stopped: Receiver<()>,
}

impl Host for Real {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&mut self, d: Duration) -> bool {
        // Nothing is ever sent: the sender dropped (the companion ending) is the only other way out.
        !matches!(self.stopped.recv_timeout(d), Err(RecvTimeoutError::Timeout))
    }

    fn jitter(&mut self, spread: Duration) -> Duration {
        // No randomness (it never fails in practice): no spread, which only loses the spreading.
        let roll = crate::crypto::random_bytes::<8>().map_or(0, u64::from_le_bytes);
        Duration::from_secs(roll % spread.as_secs().max(1))
    }

    /// `<engine> update --background`: by full path, no shell, no window (`ownership::detached_command`:
    /// `CREATE_NO_WINDOW`, stdio closed, its own folder), without the test seams ([`seam_vars`]).
    // ponytail: waits as long as the child runs; `nomo update` bounds itself (30 s for the file, 10 min per
    // program, 15 s for the version check), so only a child stuck in the kernel holds the next check back.
    fn check(&mut self) -> bool {
        let mut command = ownership::detached_command(
            &self.engine,
            &[self_update::ENTRY, self_update::BACKGROUND],
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "only the NAMES, to remove: no value is read, so no seam can act through it"
        )]
        let names = std::env::vars_os().map(|(name, _)| name);
        for name in seam_vars(names) {
            command.env_remove(name);
        }
        if let Some(dir) = &self.state_dir {
            command.env("NOMO_CC_DIR", dir);
        }
        match command.spawn().and_then(|mut child| child.wait()) {
            Ok(status) => status.success(),
            Err(e) => {
                note(&self.trace, "spawn-failed", &e.kind().to_string());
                false
            }
        }
    }
}

/// `{event:"update-schedule",result,why}`: a check that could not even start (the check traces its own line).
fn note(trace: &TraceFile, result: &str, why: &str) {
    #[derive(Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'a str,
        why: &'a str,
    }
    trace.write(
        Clock::real().now(),
        &Line {
            event: "update-schedule",
            result,
            why,
        },
    );
}

#[cfg(test)]
mod tests;
