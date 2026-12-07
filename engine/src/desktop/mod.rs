//! Nomo Desktop, the companion program (NOM-338): its names, its lock, and the facts the helper and `status`
//! read about it. The program itself is `src/bin/nomo-desktop.rs`; what it does all day is [`keeper`].
//!
//! Why a second program, not code in `nomo`: every hook starts `nomo`, and a menu bar icon needs `AppKit`, which
//! measured 2.2 → 3.45 ms per start just by being linked (NOM-244, `tests/startup_libraries.rs`). Nothing in
//! this library module links a UI framework; the icon and the OS's login-item calls live in the companion's
//! own binary.
//!
//! The contract with the helper is one file lock, nothing else: the companion holds `companion.lock`
//! exclusively for its whole life, the OS lets go of it however the companion ends (a crash or `kill -9`
//! included), and the helper asks [`companion_alive`] before an idle exit. No socket, no heartbeat file.

pub mod keeper;
pub mod login_item;

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION};
use crate::helper::ownership::{self, Pidfile};

/// Every name Nomo Desktop is known by, one constant each, here and nowhere else (owner, 2026-12-08). The
/// installer and signing scripts (NOM-341, NOM-328) take these values; a change here is a change to the
/// login item, the Windows icon identity and the macOS "Allow in the Menu Bar" choice of every user.
pub mod ids {
    /// What people see: the app, the Login Items list, the Windows Run-key value and Start menu.
    pub const APP_NAME: &str = "Nomo Desktop";
    /// The companion's file name (no spaces), `nomo-desktop.exe` on Windows.
    pub const BINARY_NAME: &str = "nomo-desktop";
    /// The macOS app bundle (NOM-341).
    pub const MACOS_APP_BUNDLE: &str = "Nomo Desktop.app";
    /// The bundle id AND the code-signing identifier. Not the iOS app's (`karrix.api-status`) and not the
    /// engine's own signing identifier (`gg.nomo.engine`, tools/sign-macos.sh).
    pub const BUNDLE_ID: &str = "gg.nomo.desktop";
    /// The install folder under `%LOCALAPPDATA%` (NOM-341, NOM-328).
    pub const WINDOWS_INSTALL_DIR: &str = r"Programs\Nomo Desktop";
    /// The value name under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (NOM-328).
    pub const WINDOWS_RUN_VALUE: &str = "Nomo Desktop";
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

/// How long a newer companion waits for the older one it asked to stop (SIGTERM) to let go of the lock.
#[cfg(unix)]
const TAKEOVER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(unix)]
const TAKEOVER_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Become THE companion: take `companion.lock` and write `companion.pid`. `None` = another companion keeps
/// the slot, exit quietly.
///
/// The slot rule is the helper's ([`ownership::keeps_slot`]): a live companion of this build or a newer
/// version keeps it. An older one (the app was updated in place while it ran) is asked to stop with SIGTERM,
/// only when its command line names Nomo Desktop (a recycled pid is never signalled), and the lock is taken
/// once it lets go, within [`TAKEOVER_WAIT`]. On Windows the older one is left alone (`terminate` there is a
/// hard kill, and the installer stops the companion before an upgrade, NOM-341).
pub fn claim_companion(paths: &StatePaths) -> Option<CompanionClaim> {
    let lock = ownership::open_lock_file(&paths.companion_lock(), true).ok()?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::Error(_)) => return None,
        Err(TryLockError::WouldBlock) => take_over(paths, &lock)?,
    }
    fsx::atomic_write(
        &paths.companion_pid(),
        ownership::format_pidfile(Pid::current(), PLUGIN_VERSION, Some(BUILD_STAMP)).as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    )
    .ok()?;
    Some(CompanionClaim { _lock: lock })
}

#[cfg(unix)]
fn take_over(paths: &StatePaths, lock: &File) -> Option<()> {
    let holder = ownership::read_pidfile(&paths.companion_pid())?;
    if ownership::keeps_slot(&holder)
        || !crate::base::procs::command_line(holder.pid)
            .is_some_and(|cmd| cmd.contains(ids::BINARY_NAME))
    {
        return None;
    }
    crate::base::procs::terminate(holder.pid);
    let deadline = std::time::Instant::now() + TAKEOVER_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Some(()),
            Err(TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(TAKEOVER_POLL);
            }
            Err(_) => return None,
        }
    }
}

#[cfg(windows)]
fn take_over(_paths: &StatePaths, _lock: &File) -> Option<()> {
    None
}

#[cfg(test)]
mod tests;
