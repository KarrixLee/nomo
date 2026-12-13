//! Nomo Desktop, the companion program (NOM-338): its names, its lock, and the facts the helper and `status`
//! read about it. The program itself is `src/bin/nomo-desktop/main.rs` (its menu bar and tray icon: `tray.rs`
//! beside it, one menu for macOS and Windows, [`menu`]); what it does all day is [`keeper`].
//!
//! Why a second program, not code in `nomo`: every hook starts `nomo`, and a menu bar icon needs `AppKit`, which
//! measured 2.2 → 3.45 ms per start just by being linked (NOM-244, `tests/startup_libraries.rs`). Nothing in
//! this library module links a UI framework; the icon and the OS's login-item calls live in the companion's
//! own binary.
//!
//! The contract with the helper is one file lock, nothing else: the companion holds `companion.lock`
//! exclusively for its whole life, the OS lets go of it however the companion ends (a crash or `kill -9`
//! included), and the helper asks [`companion_alive`] before an idle exit. No socket, no heartbeat file.

pub mod agents;
pub mod bubble;
pub mod install;
pub mod keeper;
pub mod login_item;
#[cfg(target_os = "macos")]
pub mod mac_app;
pub mod mac_bundle;
pub mod menu;
pub mod self_update;
pub mod update;
pub mod update_keys;
pub mod update_manifest;
pub mod update_schedule;

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION};
use crate::helper::ownership::{self, Pidfile};

/// Every name the Nomo app is known by, one constant each, here and nowhere else (owner, 2026-12-08). The
/// installer and signing scripts (NOM-341, NOM-328) take these values; a change here is a change to the
/// login item, the Windows icon identity and the macOS "Allow in the Menu Bar" choice of every user.
/// "Nomo", not "Nomo Desktop", since NOM-398 (owner, 2026-12-13), before any release carried the old names.
pub mod ids {
    /// What people see: the app, the menu bar menu, the Login Items list, the dmg, the Windows Run-key value,
    /// Start menu, Settings > Apps entry and tray tooltip.
    pub const APP_NAME: &str = "Nomo";
    /// The companion's file name (no spaces), `nomo-desktop.exe` on Windows.
    pub const BINARY_NAME: &str = "nomo-desktop";
    /// The macOS app bundle (NOM-341).
    pub const MACOS_APP_BUNDLE: &str = "Nomo.app";
    /// The bundle id AND the code-signing identifier. Not the iOS app's (`karrix.api-status`) and not the
    /// engine's own signing identifier (`gg.nomo.engine`, tools/sign-macos.sh).
    pub const BUNDLE_ID: &str = "gg.nomo.desktop";
    /// The install folder under `%LOCALAPPDATA%` (NOM-341, NOM-328).
    pub const WINDOWS_INSTALL_DIR: &str = r"Programs\Nomo";
    /// The value name under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (NOM-328).
    pub const WINDOWS_RUN_VALUE: &str = "Nomo";
    /// The tray icon's GUID (NOM-339): Windows remembers the user's "show this icon on the taskbar" by it,
    /// across updates. Windows ties a GUID to the exe's path, so only the companion in the install folder uses
    /// it (a copy elsewhere would have its icon refused). New with the install folder `Programs\Nomo`
    /// (NOM-398): the old one stays tied to the old folder on test PCs.
    pub const WINDOWS_TRAY_GUID: u128 = 0x1954_3416_05b6_4372_a833_3773_c4c6_7593;
    /// The engine the companion starts the helper with, found beside its own executable.
    pub const ENGINE_BINARY: &str = "nomo";
}

/// `nomo` (`nomo.exe`) in the companion's own folder: no install or state path is ever written down
/// (NOM-338). `None` only for an executable path with no parent.
pub fn engine_beside(companion_exe: &Path) -> Option<PathBuf> {
    let dir = companion_exe.parent()?;
    Some(dir.join(format!(
        "{}{}",
        ids::ENGINE_BINARY,
        std::env::consts::EXE_SUFFIX
    )))
}

/// Is a live Nomo Desktop holding its lock? A shared try-lock that is refused means yes; a missing file, a
/// free lock or any error means no (the helper then idles out as it always has). Never creates the file.
pub fn companion_alive(paths: &StatePaths) -> bool {
    ownership::open_lock_file(&paths.companion_lock(), false)
        .is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

/// Does a live helper hold its instance lock (`watchdog.lock`, taken before its pidfile and held until it
/// exits, crash included)? The same shared try-lock as [`companion_alive`].
pub fn helper_alive(paths: &StatePaths) -> bool {
    ownership::open_lock_file(&ownership::instance_lock_path(&paths.watchdog_pid()), false)
        .is_ok_and(|lock| matches!(lock.try_lock_shared(), Err(TryLockError::WouldBlock)))
}

/// How far apart [`within`] looks.
pub const SETTLE_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Is `done()` true within `tries` looks, [`SETTLE_POLL`] apart? For the one-shot commands that wait while
/// another process takes or lets go of its lock (setup starting and stopping Nomo Desktop, `reset`).
// ponytail: a bounded poll (a few seconds at most, CLI only); a blocking lock on a thread is the upgrade if the
// wait ever matters.
pub fn within(tries: u32, mut done: impl FnMut() -> bool) -> bool {
    for _ in 1..tries {
        if done() {
            return true;
        }
        std::thread::sleep(SETTLE_POLL);
    }
    done()
}

/// Which companion runs, for `status`: its pidfile when a live companion holds the lock (`Some(None)` when
/// the pidfile cannot be read), `None` when none runs.
pub fn running(paths: &StatePaths) -> Option<Option<Pidfile>> {
    companion_alive(paths).then(|| ownership::read_pidfile(&paths.companion_pid()))
}

/// What the running companion holds until it ends. Dropping it (or the process ending, however) lets the
/// helper idle out again.
#[derive(Debug)]
pub struct CompanionClaim {
    _lock: File,
}

/// How long a starting companion waits for the lock while another process holds it: an older companion it
/// asked to stop (SIGTERM; on Windows after the stop request's grace), or one whose pidfile does not name a
/// live companion (still starting, or a stale file). Only at start, and bounded. The older companion is waited
/// for by a blocked thread that lets go of the lock if the claim gave up ([`lock_in_background`]); the other
/// case tries every [`TAKEOVER_POLL`], so a process that goes on after a failed claim (the in-process tests)
/// never sees the lock taken behind its back, not even for a moment.
pub(crate) const TAKEOVER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const TAKEOVER_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Why a companion did not start, for its one trace line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoClaim {
    /// A live companion of this build or a newer version runs (the normal case of a second start).
    Kept,
    /// The lock file could not be opened or locked.
    LockFailed,
    /// The lock stayed held past [`TAKEOVER_WAIT`].
    StillHeld,
    /// `companion.pid` could not be written.
    PidfileFailed,
}

impl NoClaim {
    pub fn as_str(self) -> &'static str {
        match self {
            NoClaim::Kept => "kept",
            NoClaim::LockFailed => "lock-failed",
            NoClaim::StillHeld => "still-held",
            NoClaim::PidfileFailed => "pidfile-failed",
        }
    }
}

/// Become THE companion: take `companion.lock` and write `companion.pid`.
///
/// The slot rule is the helper's ([`ownership::keeps_slot`]): a live companion of this build or a newer
/// version keeps it. An older one (the app was updated in place while it ran) is asked to stop with SIGTERM,
/// only when its executable is named `nomo-desktop` (a recycled pid is never signalled). Whenever the lock is
/// held and no live companion keeps the slot, the lock is waited for, within [`TAKEOVER_WAIT`]. On Windows an
/// older one is asked with `companion.stop` and stopped hard only after a grace ([`take_over`]).
///
/// # Errors
///
/// Why this process is not the companion ([`NoClaim`]); it exits then.
pub fn claim_companion(paths: &StatePaths) -> Result<CompanionClaim, NoClaim> {
    let lock = ownership::open_lock_file(&paths.companion_lock(), true)
        .map_err(|_| NoClaim::LockFailed)?;
    let lock = match lock.try_lock() {
        Ok(()) => lock,
        Err(TryLockError::Error(_)) => return Err(NoClaim::LockFailed),
        Err(TryLockError::WouldBlock) => {
            let holder = ownership::read_pidfile(&paths.companion_pid())
                .filter(|h| h.pid != Pid::current() && is_live_companion(h.pid));
            if holder
                .as_ref()
                .is_some_and(|h| ownership::keeps_slot(h, false))
            {
                return Err(NoClaim::Kept);
            }
            take_over(paths, lock, holder.map(|h| h.pid))?
        }
    };
    fsx::atomic_write(
        &paths.companion_pid(),
        ownership::format_pidfile(Pid::current(), PLUGIN_VERSION, Some(BUILD_STAMP)).as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    )
    .map_err(|_| NoClaim::PidfileFailed)?;
    Ok(CompanionClaim { _lock: lock })
}

/// Is `pid` a running Nomo Desktop? Its command line is its executable's path alone (the companion takes no
/// arguments, and the app's path can have spaces, `…/Nomo.app/Contents/MacOS/nomo-desktop`), whose file
/// name must be exactly `nomo-desktop`: never a process that merely mentions the name.
pub fn is_live_companion(pid: Pid) -> bool {
    crate::base::procs::command_line(pid).is_some_and(|cmd| names_nomo_desktop(&cmd))
}

/// The command line's executable file name is the companion's (`nomo-desktop`, `nomo-desktop.exe`).
fn names_nomo_desktop(cmd: &str) -> bool {
    Path::new(cmd)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == format!("{}{}", ids::BINARY_NAME, std::env::consts::EXE_SUFFIX))
}

/// Take the lock, after asking the older companion `older` (when one runs) to quit: SIGTERM on Unix.
#[cfg(unix)]
fn take_over(_paths: &StatePaths, lock: File, older: Option<Pid>) -> Result<File, NoClaim> {
    let Some(pid) = older else {
        return wait_for_lock(&lock, TAKEOVER_WAIT).map(|()| lock);
    };
    let held = lock_in_background(lock, LockMode::Exclusive).map_err(|_| NoClaim::LockFailed)?;
    // A process that already exited cannot be signalled; the lock wait decides either way.
    let _ = crate::base::procs::terminate(pid);
    taken_within(&held, TAKEOVER_WAIT)
}

/// Windows (NOM-328): ask with `companion.stop` (the companion quits when it sees it,
/// [`exit_when_asked_to_stop`]); stop hard (`TerminateProcess`) only a companion still running after
/// [`ownership::STOP_GRACE`]. Safe even then: a companion holds a lock and nothing else.
#[cfg(windows)]
fn take_over(paths: &StatePaths, lock: File, older: Option<Pid>) -> Result<File, NoClaim> {
    let Some(pid) = older else {
        return wait_for_lock(&lock, TAKEOVER_WAIT).map(|()| lock);
    };
    let held = lock_in_background(lock, LockMode::Exclusive).map_err(|_| NoClaim::LockFailed)?;
    let request = ownership::StopRequest::send(paths.companion_stop(), pid);
    let mut taken = taken_within(&held, ownership::STOP_GRACE);
    // Only the very companion asked (pid and start time, checked right before the kill).
    if matches!(taken, Err(NoClaim::StillHeld)) && request.terminate_if_same() {
        taken = taken_within(&held, TAKEOVER_WAIT);
    }
    request.clear();
    taken
}

/// Which lock [`lock_in_background`] and [`lock_within`] take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockMode {
    Exclusive,
    Shared,
}

/// Block on `lock` in a thread of its own (no polling: the OS wakes it when the holder is gone) and hand the
/// file back once it is locked, or the lock call's error. A caller that gave up meanwhile has dropped the receiver: the thread's send
/// then fails and the file, and its lock, are let go at once, so a process that goes on (a test, Nomo Desktop)
/// never keeps a lock it stopped waiting for. Until then the thread stays blocked, one per wait given up.
fn lock_in_background(
    lock: File,
    mode: LockMode,
) -> std::io::Result<std::sync::mpsc::Receiver<std::io::Result<File>>> {
    let (tell, held) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("nomo-lock-wait".to_owned())
        .spawn(move || {
            let locked = match mode {
                LockMode::Exclusive => lock.lock(),
                LockMode::Shared => lock.lock_shared(),
            };
            // A caller that gave up has dropped the receiver: the send fails, the file and its lock go.
            let _ = tell.send(locked.map(|()| lock));
        })?;
    Ok(held)
}

/// What [`lock_within`] got.
#[derive(Debug)]
pub(crate) enum Gate {
    Held(File),
    /// Another process still held it when the wait ran out.
    StillHeld,
    /// It could not be opened or locked here (no `flock` on this filesystem, a thread that would not start).
    Failed(std::io::ErrorKind),
}

/// `path`'s lock (made if missing), for the two sides of `reset.lock` (NOM-345): at once when it is free,
/// else within `wait`, blocked in the OS ([`lock_in_background`]), never polled. `waiting` runs once, only
/// when there is a wait. Bounded because the holder may be alive but stuck: a lock is let go only when its
/// process ends, never when it hangs.
pub(crate) fn lock_within(
    path: &Path,
    mode: LockMode,
    wait: std::time::Duration,
    waiting: impl FnOnce(),
) -> Gate {
    let lock = match ownership::open_lock_file(path, true) {
        Ok(lock) => lock,
        Err(e) => return Gate::Failed(e.kind()),
    };
    let tried = match mode {
        LockMode::Exclusive => lock.try_lock(),
        LockMode::Shared => lock.try_lock_shared(),
    };
    match tried {
        Ok(()) => return Gate::Held(lock),
        Err(TryLockError::Error(e)) => return Gate::Failed(e.kind()),
        Err(TryLockError::WouldBlock) => {}
    }
    waiting();
    let held = match lock_in_background(lock, mode) {
        Ok(held) => held,
        Err(e) => return Gate::Failed(e.kind()),
    };
    match held.recv_timeout(wait) {
        Ok(Ok(lock)) => Gate::Held(lock),
        Ok(Err(e)) => Gate::Failed(e.kind()),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Gate::StillHeld,
        // The thread ended without a word, which it never does; the lock is not ours either way.
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Gate::Failed(std::io::ErrorKind::BrokenPipe)
        }
    }
}

/// The lock [`lock_in_background`] took, within `wait`.
fn taken_within(
    held: &std::sync::mpsc::Receiver<std::io::Result<File>>,
    wait: std::time::Duration,
) -> Result<File, NoClaim> {
    match held.recv_timeout(wait) {
        Ok(Ok(lock)) => Ok(lock),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(NoClaim::StillHeld),
        Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(NoClaim::LockFailed)
        }
    }
}

/// Windows (NOM-328): quit this companion as soon as `companion.stop` names it (a newer one taking over),
/// seen through the state folder's doorbell. Quitting at once is its whole teardown: it holds a lock and
/// nothing else, and its helper runs on. A request seen later calls `quit`, which takes the tray icon down on
/// its own thread first (NOM-339; a process that just exits leaves a dead icon in the tray until the mouse
/// passes over it). Keep the watch for the companion's life; `None` when the folder cannot be watched (a newer
/// companion then stops it hard after the grace).
#[cfg(windows)]
pub fn exit_when_asked_to_stop(
    paths: &StatePaths,
    quit: fn(),
) -> Option<crate::base::watch::FolderWatch> {
    use crate::base::watch::{Files, FolderWatch};
    fn asked(stop_file: &Path, own: &str) -> bool {
        let asked = ownership::stop_requested(stop_file, own);
        if asked {
            ownership::clear_stop_request(stop_file, own);
        }
        asked
    }
    let stop_file = paths.companion_stop();
    let own = ownership::stop_request_text(Pid::current());
    let watch = {
        // The watch thread owns its copy; this thread keeps one for the first look below.
        let (stop_file, own) = (stop_file.clone(), own.clone());
        FolderWatch::new(paths.root(), Files::FolderOnly, move || {
            if asked(&stop_file, &own) {
                quit();
            }
        })
    };
    // A request written before the watch began: no icon yet.
    if asked(&stop_file, &own) {
        std::process::exit(0);
    }
    watch
}

/// Take the lock once its holder lets go, within `wait`, when no live companion holds it (one still starting,
/// or a stale pidfile): checked every [`TAKEOVER_POLL`], bounded, only at start.
// ponytail: 20 ms checks, here only; the takeover of a live older companion blocks in a thread instead.
fn wait_for_lock(lock: &File, wait: std::time::Duration) -> Result<(), NoClaim> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(TAKEOVER_POLL);
            }
            Err(TryLockError::WouldBlock) => return Err(NoClaim::StillHeld),
            Err(TryLockError::Error(_)) => return Err(NoClaim::LockFailed),
        }
    }
}

#[cfg(test)]
mod tests;
