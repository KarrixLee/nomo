//! When the installed Nomo Desktop checks for its own signed update (NOM-368, PR 3; no TypeScript original). One
//! thread, asleep almost all the time; the check itself is `<install>\nomo.exe update --background`
//! (`self_update`), a child process, so a crash or a hang there never touches the companion.
//!
//! WHEN: the first check [`FIRST_DELAY`] plus up to [`FIRST_SPREAD`] after the start, then `last_ok` (from
//! `update-state.json`, so a `nomo update` by hand moves it too) plus [`DAILY`] plus up to [`DAILY_SPREAD`],
//! rolled once per check. A check that fails (exit not 0, or no start at all) backs off 1, 2, 4, 8, 16 h, then
//! [`DAILY`]. Every random spread keeps a million computers from asking at the same second.
//!
//! NO POLLING: the thread sleeps until the check is due, at most [`MAX_SLEEP`] at a time, in a timed wait on a
//! channel that the companion's end wakes. The cap is for Windows, whose timeouts do not count time asleep
//! (a laptop shut for a night would otherwise push the check a night late); each wake compares the wall clock
//! again. No FFI for wake timers.
//!
//! ONLY WHEN IDLE: no live remote-approval hold and no file in `sessions/` changed in the last [`QUIET`]. A busy
//! computer is looked at again after [`QUIET`].
//!
//! NEVER STARTED: while the release key is a placeholder, or in a developer's build without its update seam
//! (`self_update::Source::from_env`: 2.5.8 without keys costs one in-memory key compare at start, then no
//! thread and no child), or with
//! `NOMO_DISABLE_AUTOUPDATE` set. The `no-auto-update` flag (`nomo update --off`) is read before each check:
//! it can come and go while the companion runs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use super::self_update::{self, Source};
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
/// The longest one sleep lasts.
pub const MAX_SLEEP: Duration = Duration::from_hours(6);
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
    first: SystemTime,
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
            first: now + FIRST_DELAY + first_jitter,
            last_check: None,
            fails: 0,
            jitter: Duration::ZERO,
            not_before: None,
        }
    }

    /// When the next check is due. `last_ok`: `update-state.json`'s, which a check by hand also moves.
    pub fn due(&self, last_ok: Option<SystemTime>, now: SystemTime) -> SystemTime {
        let planned = match self.last_check {
            None => self.first,
            Some(at) => {
                let ok_since = last_ok.is_some_and(|ok| ok > at);
                // Never later than now: a clock set back (or a `last_ok` stamped ahead) must not hold the
                // check off for as long.
                if self.fails > 0 && !ok_since {
                    at.min(now) + back_off(self.fails)
                } else {
                    // Our own check is the floor: one that ended well without writing the file.
                    let anchor = last_ok.map_or(at, |ok| ok.max(at)).min(now);
                    anchor + DAILY + self.jitter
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

/// THE SCHEDULE: sleep until due, look at the gate, check, plan the next one. Returns when the host says the
/// companion is ending.
pub fn run(paths: &StatePaths, host: &mut dyn Host) {
    let start = host.now();
    let mut plan = Plan::new(start, host.jitter(FIRST_SPREAD));
    loop {
        let due = plan.due(last_ok(paths), host.now());
        if !sleep_until(host, due) {
            return;
        }
        // The file may have moved meanwhile (a check by hand): asked again before anything runs.
        let now = host.now();
        if plan.due(last_ok(paths), now) > now {
            continue;
        }
        match gate(paths, now) {
            // The flag is read again at the next wake the cap brings anyway.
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

/// Sleep until `due`, at most [`MAX_SLEEP`] at a time, comparing the wall clock at each wake. `false` when the
/// companion is ending.
fn sleep_until(host: &mut dyn Host, due: SystemTime) -> bool {
    loop {
        let left = match due.duration_since(host.now()) {
            Ok(left) if !left.is_zero() => left,
            _ => return true,
        };
        if host.sleep(left.min(MAX_SLEEP)) {
            return false;
        }
    }
}

fn last_ok(paths: &StatePaths) -> Option<SystemTime> {
    let ms = u64::try_from(self_update::last_ok(paths)?.as_millisecond()).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_millis(ms))
}

/// The running schedule. Dropping it wakes the thread, which then ends.
#[derive(Debug)]
pub struct Scheduler {
    _stop: Sender<()>,
}

/// Start the schedule in a thread of its own, unless it would never check ([`scheduled`]). `engine` is the
/// `nomo.exe` beside the installed companion.
pub fn start(paths: &StatePaths, engine: &Path, env: &impl EnvLookup) -> Option<Scheduler> {
    if !scheduled(env, Source::from_env(env).is_some()) {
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

/// Will a schedule ever check? Not with `NOMO_DISABLE_AUTOUPDATE`, nor without an update source (`has_source`:
/// `Source::from_env`, `None` while the release key is a placeholder and in a developer's build without its
/// seam). Both are fixed for the companion's life.
pub fn scheduled(env: &impl EnvLookup, has_source: bool) -> bool {
    has_source && !self_update::env_off(env)
}

/// The variables the check must not inherit: every `NOMO_*` test seam (`NOMO_SKIP_WATCHDOG` would make the
/// update skip restarting Nomo Desktop), and the state folder, which is set again explicitly. Kept: the
/// developer's update seam (only a developer's build reads it, and without it that build has no source) and
/// the rest of the login session's environment (the proxy, `SystemRoot`), which the restarted Nomo Desktop
/// and its helper inherit in turn. Windows names are case-insensitive, so the match is too.
pub fn seam_vars(names: impl Iterator<Item = OsString>) -> Vec<OsString> {
    names
        .filter(|name| {
            name.to_str().is_some_and(|n| {
                let upper = n.to_ascii_uppercase();
                upper.starts_with("NOMO_") && upper != self_update::MANIFEST_URL_VAR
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
        for name in seam_vars(std::env::vars_os().map(|(name, _)| name)) {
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
