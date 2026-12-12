//! What Nomo Desktop does all day (NOM-338): while the computer is paired, keep the helper running, and start
//! it again when it stops. With no polling timer: it sleeps in the OS until something happens.
//!
//! - Paired: make sure a helper runs (`ownership::ensure_helper_with`, the call a hook makes, so "newest wins"
//!   holds: an older helper is replaced, a newer one is left alone; so is one a hook started from another build
//!   of this version, or the two would replace each other on every hook). The helper takes its `watchdog.lock`
//!   BEFORE it writes its pidfile, so the pidfile's rename, which rings the state folder's doorbell
//!   (`base/watch.rs`), means the lock is held. Then block on a SHARED lock of `watchdog.lock`: the OS returns
//!   it only when the helper is gone, crash included. Zero wake-ups while it runs.
//! - Unpaired: no helper (an unpaired helper exits at once). Wait on the doorbell until a pairing appears.
//! - A helper that ended is followed for [`HANDOVER_GRACE`]: a successor that takes the lock (a hook replacing
//!   it, a plugin update) is a handover, kept as it is. Only the lock says so: the OS lets go of a lock while
//!   its process is still exiting, so for that moment the ended helper's pid still reads as a live helper,
//!   and nothing rings once it is gone (a start that finds the lock free counts that helper as gone too).
//!   With none, a new one is started, after a growing pause (1 s doubling to 5 min) when the one before
//!   stopped young, so a helper that cannot run never turns the companion into a spawn loop.
//! - `reset` holds `reset.lock` while it runs; a start waits for it (shared), so no helper starts in the
//!   middle of a reset. Both waits are bounded (NOM-345): a lock is let go when its process ends, never when
//!   it hangs.
//!
//! The timers that remain, each a bound and never a poll: the restart pause (one wake per young death), the
//! handover grace (one per helper end), [`START_WAIT`] (how long a start may keep a `reset` waiting),
//! [`RESET_HOLD_WAIT`] (how long a `reset` may keep a start waiting), and,
//! only where neither the state folder nor its parent can be watched, a recheck every [`NO_WATCH_RECHECK`].
//! A state folder that is gone (uninstalled, or removed by hand) is never made again here
//! (`fsx::keep_state_root`): its parent is watched instead, so the `nomo pair` that makes it rings at once.
//!
//! - Windows: a helper of this build that runs from outside the install folder (started from the plugin's own
//!   file before Nomo Desktop was installed) is asked to stop as a start begins, so the start runs one from the
//!   installed engine, the only one that opens the LAN socket (NOM-347 L2, `Keeper::hand_off_to_installed`).
//!
//! The helpers it starts carry `--from-desktop` (their pidfile says so): they run in the login session's
//! environment, so the first hook replaces such a helper once with one in its own environment
//! (`ownership::ensure_decision`), and this loop keeps that one.
//!
//! Quitting the companion stops none of this from the helper's side: the helper is never signalled, and only
//! goes back to stopping when idle (`helper/run.rs` step 12).

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::login_item::{self, LoginItemOs};
use crate::base::clock::Clock;
use crate::base::config;
use crate::base::paths::StatePaths;
use crate::base::trace::TraceFile;
use crate::base::watch::{Files, FolderWatch};
use crate::helper::ownership;

/// How long a start may hold `reset.lock` (shared) before the new helper holds its own lock, a Windows hand-off's
/// stop (`Keeper::hand_off_to_installed`, at most `STOP_GRACE` plus 2 s) included. A Unix helper
/// waits up to 1 s for an outranked one's pidfile and 2 s for its lock, a Windows one up to 15 s for the lock
/// (`WINDOWS_TAKEOVER_WAIT`). Past it a `reset` may run; the loop goes on following the helper. A `reset` waits
/// a little longer than this before it calls the holder stuck (`commands::reset`).
pub(crate) const START_WAIT: Duration = Duration::from_secs(20);
/// How long a start waits for a running `reset` to let go of `reset.lock`. Far past a real reset (a few 2 s
/// sends and one activity upload); only a reset that is stuck or suspended keeps it longer, and then the start
/// goes ahead as it did before 2.5.8, rather than leave the computer without a helper. The trade-off: a reset
/// that resumes after that runs beside a new helper (the NOM-261 race, at worst one replayed frame or one
/// extra upload). PowerShell has no Ctrl-Z suspend, so on Windows only a reset that runs very long meets it.
const RESET_HOLD_WAIT: Duration = Duration::from_secs(120);
/// How long after a helper ended a successor may take to show up before it counts as gone. A hook's
/// replacement writes its pidfile within milliseconds of the old one's exit (its lock wait ends there).
const HANDOVER_GRACE: Duration = Duration::from_secs(2);
/// A helper that held its lock at least this long was healthy: the next restart is immediate.
const HEALTHY_LIFE: Duration = Duration::from_secs(60);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(300);
/// With no folder watch (neither the state folder nor its parent can be watched), how often a wait rechecks.
/// The helper's own loop wakes as often.
const NO_WATCH_RECHECK: Duration = Duration::from_secs(5);

/// Run forever: keep the helper running while paired, and keep the login item in line with the rule
/// ([`login_item::SyncOnChange`]): at start, and whenever pairing or Nomo's record of the item changed (a
/// `reset` that forgot the user's "off" stops the helper, which brings the loop back to that check). `engine` is the `nomo` beside the companion.
pub fn keep_helper_running(paths: &StatePaths, engine: &Path, login: &mut dyn LoginItemOs) -> ! {
    let keeper = Keeper {
        paths,
        engine,
        pidfile: paths.watchdog_pid(),
        lock_path: ownership::instance_lock_path(&paths.watchdog_pid()),
        trace: TraceFile::new(paths.session_trace()),
    };
    let mut bell = Doorbell::new(paths);
    let mut pause = Pause::default();
    let mut login_sync = login_item::SyncOnChange::default();
    loop {
        let paired = keeper.is_paired();
        login_sync.sync(paths, paired, login);
        if !paired {
            bell.wait_until(None, || keeper.is_paired());
            continue;
        }
        if let Some(wait) = pause.next {
            std::thread::sleep(wait);
            if !keeper.is_paired() {
                continue;
            }
        }
        match keeper.start(&mut bell) {
            Start::Held(lock) => {
                let held_at = Instant::now();
                // THE WAIT: returns when the helper is gone, however it ended. An error is a lock we cannot
                // wait on; the grace and the pause keep that from spinning.
                if let Err(e) = lock.lock_shared() {
                    keeper.note("lock-wait-failed", &e.kind().to_string());
                }
                drop(lock);
                // The helper that held it is gone, even if its pid still looks live for a moment (it is still
                // exiting). A successor is a helper that holds the lock again; it writes its pidfile after
                // taking it, and that rename rings.
                let grace = Instant::now() + HANDOVER_GRACE;
                if !bell.wait_until(Some(grace), || matches!(keeper.lock(), Lock::Held(_))) {
                    pause.after(held_at.elapsed());
                }
            }
            // A live helper without its lock (no `flock` on this filesystem, or ours still without it at
            // START_WAIT): follow it on the doorbell until it holds one or is gone.
            Start::Unlocked => {
                bell.wait_until(None, || {
                    matches!(keeper.lock(), Lock::Held(_)) || !keeper.live_helper()
                });
            }
            Start::Failed => pause.after(Duration::ZERO),
        }
    }
}

/// How a start ended.
#[derive(Debug)]
enum Start {
    /// A live helper holds its lock (opened here, so the blocking wait can follow).
    Held(File),
    /// A live helper runs without its lock.
    Unlocked,
    /// No helper runs: the one started exited without taking the slot or could not be spawned, or the one
    /// the pidfile names has let go of its lock (it is exiting).
    Failed,
}

/// `watchdog.lock`, as [`Keeper::lock`] finds it.
enum Lock {
    /// A helper holds it (opened here, so a blocking wait can follow).
    Held(File),
    Free,
    /// It cannot be opened or locked here (no `flock` on this filesystem).
    Unknown,
}

/// What the loop reads and starts.
struct Keeper<'a> {
    paths: &'a StatePaths,
    engine: &'a Path,
    pidfile: PathBuf,
    lock_path: PathBuf,
    trace: TraceFile,
}

impl Keeper<'_> {
    fn is_paired(&self) -> bool {
        config::load_config(self.paths).is_some()
    }

    /// Does the pidfile name a live helper (any build, any starter)?
    fn live_helper(&self) -> bool {
        ownership::read_pidfile(&self.pidfile).is_some_and(|h| ownership::holder_is_live(&h))
    }

    /// Who has `watchdog.lock` right now.
    fn lock(&self) -> Lock {
        let Ok(lock) = ownership::open_lock_file(&self.lock_path, true) else {
            return Lock::Unknown;
        };
        match lock.try_lock_shared() {
            Err(TryLockError::WouldBlock) => Lock::Held(lock),
            // Dropping the file lets go of our shared lock at once.
            Ok(()) => Lock::Free,
            Err(TryLockError::Error(_)) => Lock::Unknown,
        }
    }

    /// Make sure a helper runs, behind `reset.lock`, and wait until it holds its lock (or [`START_WAIT`]).
    fn start(&self, bell: &mut Doorbell) -> Start {
        let began = Instant::now();
        let _gate = self.reset_gate();
        // From here: the hand-off's stop counts against the same bound, so `reset.lock` is never held past it.
        let deadline = Instant::now() + START_WAIT;
        #[cfg(windows)]
        self.hand_off_to_installed();
        let mut starting = None;
        let doorbell = bell.sender();
        ownership::ensure_helper_with(&self.pidfile, false, true, &mut || {
            starting = self.spawn_helper(&doorbell, began.elapsed());
        });
        loop {
            bell.ensure_watch();
            match self.lock() {
                Lock::Held(lock) => return Start::Held(lock),
                // A helper takes its lock before it writes its pidfile, so with the lock free the helper the
                // pidfile names is gone, or still exiting, and that end rings nothing. (Ours, still starting,
                // rings when it takes the slot or exits.)
                Lock::Free if starting.is_none() => return Start::Failed,
                Lock::Free | Lock::Unknown => {}
            }
            let live = self.live_helper();
            if starting.is_none() && !live {
                return Start::Failed;
            }
            match bell.next(Some(deadline)) {
                Some(Event::ChildExited(pid)) if starting == Some(pid) => starting = None,
                // Asked again: the helper read as live above may have finished exiting since, with no ring.
                None if Instant::now() >= deadline => {
                    return if self.live_helper() {
                        Start::Unlocked
                    } else {
                        Start::Failed
                    };
                }
                // A ring, another child's exit, or the no-watch recheck: look again.
                _ => {}
            }
        }
    }

    /// `reset.lock`, shared: waits while a `reset` runs, up to [`RESET_HOLD_WAIT`] (NOM-345: a reset the user
    /// suspended with Ctrl-Z holds it as long as it stays suspended).
    fn reset_gate(&self) -> Option<File> {
        // Safe to go on without it: a reset then races this start as it races a hook's.
        match super::lock_within(
            &self.paths.reset_lock(),
            super::LockMode::Shared,
            RESET_HOLD_WAIT,
            || {},
        ) {
            super::Gate::Held(gate) => Some(gate),
            super::Gate::StillHeld => {
                self.note("reset-lock-still-held", "started without it");
                None
            }
            super::Gate::Failed(kind) => {
                self.note("no-reset-lock", &kind.to_string());
                None
            }
        }
    }

    /// `<engine> cc-watchdog --from-desktop`, detached as a hook starts it, and reaped by a thread that sleeps
    /// in `wait` (the companion outlives its helpers; an unreaped one would linger as a zombie) and then rings
    /// the loop. The child's pid, or `None` when it could not be spawned. `waited`: how long this start took
    /// before the spawn (the `reset.lock` wait, a Windows hand-off), traced with the child's pid.
    fn spawn_helper(&self, doorbell: &Sender<Event>, waited: Duration) -> Option<u32> {
        let mut child =
            match ownership::spawn_detached(self.engine, &["cc-watchdog", "--from-desktop"]) {
                Ok(child) => child,
                Err(e) => {
                    self.note("spawn-failed", &e.kind().to_string());
                    return None;
                }
            };
        let pid = child.id();
        self.trace.write(
            Clock::real().now(),
            &SpawnTrace {
                event: "desktop-keeper",
                result: "spawn",
                child: pid,
                wait_ms: u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
            },
        );
        let doorbell = doorbell.clone();
        let reaper = std::thread::Builder::new()
            .name("nomo-helper-reaper".to_owned())
            .spawn(move || {
                let _ = child.wait();
                let _ = doorbell.send(Event::ChildExited(pid));
            });
        if let Err(e) = reaper {
            // The start window then ends at START_WAIT instead of at the child's exit; the zombie is the cost.
            self.note("no-reaper", &e.kind().to_string());
        }
        Some(pid)
    }

    /// Windows (NOM-347 L2): a live helper of this build that runs from another program file than `engine` (the
    /// plugin's own, started before Nomo Desktop was installed) is asked to stop, so the start that follows runs
    /// one from the installed engine, the only one that opens the LAN socket ([`hand_off_due`]). One open of the
    /// helper per start, no timer. The helper's start time is read first and the stop is pinned to it, so a pid
    /// reused meanwhile is never asked nor stopped hard.
    #[cfg(windows)]
    fn hand_off_to_installed(&self) {
        use crate::base::paths::process_env;
        use crate::helper::ownership::HelperStop;
        if crate::base::seams::Seams::from_env(&process_env).lan_any_exe {
            return;
        }
        let Some(installed) = super::install::installed(&process_env) else {
            return;
        };
        let Some(holder) = ownership::read_pidfile(&self.pidfile) else {
            return;
        };
        let Some(started) = crate::base::procs::process(holder.pid).and_then(|p| p.started_at)
        else {
            return;
        };
        if !ownership::holder_is_live(&holder) {
            return;
        }
        let Some(program) = crate::base::procs::exe_path(holder.pid) else {
            return;
        };
        let folder = super::install::installed_build(&installed.dir);
        if !hand_off_due(
            &holder,
            &program,
            self.engine,
            &installed.engine,
            folder.as_deref(),
        ) {
            return;
        }
        let why = match ownership::stop_helper_started_and_wait(&self.pidfile, holder.pid, started)
        {
            None => "pid-reused",
            Some(HelperStop::Exited) => "exited",
            Some(HelperStop::Killed) => "killed",
            Some(HelperStop::NotStopped) => "not-stopped",
        };
        self.note("hand-off", why);
    }

    fn note(&self, result: &str, why: &str) {
        let _ = note(&self.trace, result, why);
    }
}

/// Windows (NOM-347 L2): should Nomo Desktop ask the live helper `holder`, running from `program`, to stop so it
/// can start one from its own `engine`? Only when all hold:
/// - the helper is this very build (an older one is replaced anyway, a newer one is never touched);
/// - the install folder holds this build too (`folder_build`, its stamp): the rule `ownership::helper_program`
///   uses, so every other starter of this build also picks the installed engine and no hook starts the plugin's
///   file again (a missing stamp, mid-uninstall or after a failed roll-back, or a mixed pair: no hand-off);
/// - `engine` is the installed engine and `program` is not ([`crate::lan::listener::lan_moves_to`]).
#[cfg(any(windows, test))]
fn hand_off_due(
    holder: &ownership::Pidfile,
    program: &Path,
    engine: &Path,
    installed_engine: &Path,
    folder_build: Option<&str>,
) -> bool {
    ownership::is_this_build(holder)
        && folder_build == Some(super::install::this_build().as_str())
        && crate::lan::listener::lan_moves_to(program, engine, Some(installed_engine))
}

/// One `{event:"desktop-keeper",result,why}` line: something the loop could not do, and went on without, or a
/// `hand-off` (Windows: a helper from outside the install folder asked to stop).
/// `false` when the line could not be written.
fn note(trace: &TraceFile, result: &str, why: &str) -> bool {
    trace.wrote(
        Clock::real().now(),
        &KeeperTrace {
            event: "desktop-keeper",
            result,
            why,
        },
    )
}

#[derive(Serialize)]
struct KeeperTrace<'a> {
    event: &'static str,
    result: &'a str,
    why: &'a str,
}

/// `{event:"desktop-keeper",result:"spawn",child,wait_ms}`: a helper started, `wait_ms` after its start began.
/// With the child's `helper-start` line it splits a slow start into the keeper's wait, the process start and
/// the helper's claim.
#[derive(Serialize)]
struct SpawnTrace {
    event: &'static str,
    result: &'static str,
    child: u32,
    wait_ms: u64,
}

/// What wakes the loop.
#[derive(Debug)]
enum Event {
    /// Something in the state folder was created, removed or renamed.
    Ring,
    /// A helper this companion started has exited.
    ChildExited(u32),
}

/// The state folder's doorbell plus the helpers' exits, on one channel. The watch lives as long as the loop
/// (made again if the folder is replaced), so a ring between a check and the wait after it is never lost.
/// While the folder is gone the watch is on its parent, and moves back onto the folder once it is there.
struct Doorbell {
    root: PathBuf,
    trace: TraceFile,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    watch: Option<FolderWatch>,
    /// The watch is on the state folder itself, not on its parent.
    on_root: bool,
    /// The "no-watch" note is in the trace (it lives in the state folder, so not while that is gone).
    noted: bool,
}

impl Doorbell {
    fn new(paths: &StatePaths) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            root: paths.root().to_owned(),
            trace: TraceFile::new(paths.session_trace()),
            tx,
            rx,
            watch: None,
            on_root: false,
            noted: false,
        }
    }

    fn sender(&self) -> Sender<Event> {
        self.tx.clone()
    }

    /// A live watch on the state folder, made (again) when there is none. With the folder gone, a watch on its
    /// parent: what makes the folder again (a `nomo pair`) rings, and the next call moves the watch onto it.
    fn ensure_watch(&mut self) {
        // Looked at again once a parent watch has begun: a folder made just before it rang nothing.
        loop {
            let root_there = self.root.is_dir();
            if self.watch.as_ref().is_some_and(FolderWatch::is_alive)
                && (self.on_root || !root_there)
            {
                return;
            }
            let dir = if root_there {
                Some(self.root.as_path())
            } else {
                self.root.parent()
            };
            let ring = self.tx.clone();
            self.on_root = root_there;
            self.watch = dir.and_then(|dir| {
                FolderWatch::new(dir, Files::FolderOnly, move || {
                    let _ = ring.send(Event::Ring);
                })
            });
            if self.watch.is_none() {
                break;
            }
        }
        if !self.noted {
            self.noted = note(&self.trace, "no-watch", "rechecks every 5 s instead");
        }
    }

    /// The next event, or `None` at `deadline` (or at the next recheck when there is no watch).
    fn next(&mut self, deadline: Option<Instant>) -> Option<Event> {
        let recheck = self
            .watch
            .is_none()
            .then(|| Instant::now() + NO_WATCH_RECHECK);
        match [deadline, recheck].into_iter().flatten().min() {
            // This struct holds a sender, so the wait ends only with an event.
            None => self.rx.recv().ok(),
            Some(until) => self
                .rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .ok(),
        }
    }

    /// Wait until `cond` holds (true) or `deadline` passes (false), checking at each event.
    fn wait_until(&mut self, deadline: Option<Instant>, mut cond: impl FnMut() -> bool) -> bool {
        loop {
            self.ensure_watch();
            if cond() {
                return true;
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return false;
            }
            self.next(deadline);
        }
    }
}

/// The pause before the next start: none after a healthy helper, growing after each one that stopped young
/// (or never took its lock).
#[derive(Debug, Default)]
struct Pause {
    next: Option<Duration>,
}

impl Pause {
    fn after(&mut self, lived: Duration) {
        self.next = if lived >= HEALTHY_LIFE {
            None
        } else {
            Some(self.next.map_or(FIRST_PAUSE, |p| (p * 2).min(MAX_PAUSE)))
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hand-off rule (NOM-347 L2): a same-build helper from the plugin's file gives way to the installed
    /// engine, only while the install folder holds this build; never the reverse, never another build.
    #[test]
    fn a_plugin_path_helper_hands_off_only_to_an_installed_engine_of_this_build()
    -> std::io::Result<()> {
        use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION};
        let dir = crate::base::fsx::testdir::TestDir::new("keeper-hand-off");
        let installed = dir.path().join("Nomo Desktop").join("nomo.exe");
        let plugin = dir.path().join("plugin").join("bin").join("nomo-hook.exe");
        for file in [&installed, &plugin] {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(file, b"engine")?;
        }
        let helper = |version: &str, build: &str| ownership::Pidfile {
            pid: crate::base::procs::Pid(4242),
            version: Some(version.to_owned()),
            build: Some(build.to_owned()),
            from_desktop: false,
        };
        let same = helper(PLUGIN_VERSION, BUILD_STAMP);
        let this = super::super::install::this_build();
        let folder = Some(this.as_str());
        assert!(hand_off_due(&same, &plugin, &installed, &installed, folder));
        // The install folder is not this build: hooks would start the plugin's file again.
        assert!(
            !hand_off_due(&same, &plugin, &installed, &installed, None),
            "no stamp"
        );
        assert!(
            !hand_off_due(&same, &plugin, &installed, &installed, Some("0.0.1 other")),
            "a mixed pair"
        );
        // Already the installed engine, or Nomo Desktop not running from the install folder.
        assert!(!hand_off_due(
            &same, &installed, &installed, &installed, folder
        ));
        assert!(!hand_off_due(&same, &plugin, &plugin, &installed, folder));
        // Another build: the usual "newest wins" rules, not this one.
        assert!(!hand_off_due(
            &helper("0.0.1", BUILD_STAMP),
            &plugin,
            &installed,
            &installed,
            folder
        ));
        assert!(!hand_off_due(
            &helper(PLUGIN_VERSION, "otherstamp"),
            &plugin,
            &installed,
            &installed,
            folder
        ));
        Ok(())
    }

    /// A state folder that is gone is not made again: its parent is watched, so the folder's return rings, and
    /// the watch moves onto it (so the config written there rings too).
    #[test]
    fn a_gone_state_folder_is_waited_for_on_its_parent() -> std::io::Result<()> {
        let dir = crate::base::fsx::testdir::TestDir::new("keeper-parent");
        let paths = StatePaths::at(dir.path().join("cc-status"));
        let mut bell = Doorbell::new(&paths);
        bell.ensure_watch();
        assert!(bell.watch.is_some() && !bell.on_root);
        assert!(!paths.root().exists(), "never made here");
        std::fs::create_dir(paths.root())?;
        let rang = bell.rx.recv_timeout(Duration::from_secs(5));
        assert!(matches!(rang, Ok(Event::Ring)), "{rang:?}");
        bell.ensure_watch();
        assert!(bell.watch.is_some() && bell.on_root);
        while bell.rx.try_recv().is_ok() {}
        std::fs::write(paths.root().join("config.json"), b"{}")?;
        let rang = bell.rx.recv_timeout(Duration::from_secs(5));
        assert!(matches!(rang, Ok(Event::Ring)), "{rang:?}");
        Ok(())
    }

    #[test]
    fn the_restart_pause_grows_only_after_short_lives() {
        let mut p = Pause::default();
        assert_eq!(p.next, None, "the first start is immediate");
        p.after(Duration::from_secs(3));
        assert_eq!(p.next, Some(FIRST_PAUSE));
        p.after(Duration::ZERO);
        assert_eq!(p.next, Some(Duration::from_secs(2)));
        for _ in 0..20 {
            p.after(Duration::ZERO);
        }
        assert_eq!(p.next, Some(MAX_PAUSE), "capped");
        p.after(HEALTHY_LIFE);
        assert_eq!(p.next, None, "a healthy helper resets it");
    }
}
