//! What Nomo Desktop does all day (NOM-338): while the computer is paired, keep the helper running, and start
//! it again when it stops. With no timer: it sleeps in the OS until something happens.
//!
//! - Paired: make sure a helper runs (`ownership::ensure_helper`, the same call a hook makes, so "newest wins"
//!   holds: an older helper is replaced, a newer one is left alone), then block on a SHARED lock of the
//!   helper's `watchdog.lock`, which the helper holds exclusively for its whole life. The OS returns that
//!   lock only when the helper is gone, crash included. Zero wake-ups while it runs.
//! - Unpaired: no helper (an unpaired helper exits at once). Wait on the state folder's doorbell
//!   (`base/watch.rs`) until a pairing appears.
//! - A helper that stops young is started again after a growing pause (1 s doubling to 5 min), so a helper
//!   that cannot run never turns the companion into a spawn loop.
//!
//! Quitting the companion stops none of this from the helper's side: the helper is never signalled, and only
//! goes back to stopping when idle (`helper/run.rs` step 12).

use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::login_item::{self, LoginItemOs};
use crate::base::config;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::watch::{Files, FolderWatch};
use crate::helper::ownership;

/// How long a helper may take from its spawn to holding its lock: a Windows helper waits up to 15 s for an
/// outranked one to leave (`WINDOWS_TAKEOVER_WAIT`).
const START_WAIT: Duration = Duration::from_secs(20);
/// How often the start window checks for the new helper's lock. Only right after a spawn or a takeover,
/// never while a helper runs or while unpaired.
const START_POLL: Duration = Duration::from_millis(50);
/// A helper that ran at least this long was healthy: the next restart is immediate.
const HEALTHY_LIFE: Duration = Duration::from_secs(60);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(300);
/// With no folder watch (Windows until its watch lands, NOM-343, or a state folder that cannot be watched),
/// how often an unpaired companion looks for a pairing.
const NO_WATCH_RETRY: Duration = Duration::from_secs(60);

/// Run forever: keep the helper running while paired, and keep the login item in line with the rule
/// ([`login_item::sync`]) whenever pairing changes. `engine` is the `nomo` beside the companion.
pub fn keep_helper_running(paths: &StatePaths, engine: &Path, login: &mut dyn LoginItemOs) -> ! {
    let pidfile = paths.watchdog_pid();
    let lock_path = ownership::instance_lock_path(&pidfile);
    let mut pause = Pause::default();
    let mut was_paired = None;
    loop {
        let paired = is_paired(paths);
        if was_paired != Some(paired) {
            login_item::sync(paths, paired, login);
            was_paired = Some(paired);
        }
        if !paired {
            wait_until_paired(paths);
            continue;
        }
        if let Some(wait) = pause.next {
            std::thread::sleep(wait);
        }
        ownership::ensure_helper_with(&pidfile, false, &mut || spawn_helper(engine));
        let started = Instant::now();
        match wait_until_helper_holds(&lock_path) {
            Some(lock) => {
                // THE WAIT: returns when the helper is gone, however it ended. An error is a lock we cannot
                // wait on; the pause keeps that from spinning.
                let _ = lock.lock_shared();
                drop(lock);
                pause.after(started.elapsed());
            }
            None => pause.after(Duration::ZERO),
        }
    }
}

fn is_paired(paths: &StatePaths) -> bool {
    config::load_config(paths).is_some()
}

/// `<engine> cc-watchdog`, detached as a hook starts it, and reaped by a thread that sleeps in `wait` (the
/// companion outlives its helpers; an unreaped one would linger as a zombie).
fn spawn_helper(engine: &Path) {
    if let Ok(mut child) = ownership::spawn_detached(engine, &["cc-watchdog"]) {
        let _ = std::thread::Builder::new()
            .name("nomo-helper-reaper".to_owned())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

/// The helper's lock once a live helper holds it (opened by us, so the blocking wait can follow), or `None`
/// when none takes it within [`START_WAIT`].
fn wait_until_helper_holds(lock_path: &Path) -> Option<File> {
    let deadline = Instant::now() + START_WAIT;
    loop {
        if let Ok(lock) = ownership::open_lock_file(lock_path, true) {
            match lock.try_lock_shared() {
                Err(TryLockError::WouldBlock) => return Some(lock),
                // Free: no helper holds it yet. Dropping the file lets go of our shared lock at once.
                Ok(()) | Err(TryLockError::Error(_)) => drop(lock),
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(START_POLL);
    }
}

/// Block until the computer is paired. The watch is set up BEFORE the check, so a pairing written between
/// the two still rings.
fn wait_until_paired(paths: &StatePaths) {
    loop {
        let _ = fsx::create_private_dir_all(paths.root());
        let (doorbell, rang) = mpsc::channel::<()>();
        let watch = FolderWatch::new(paths.root(), Files::FolderOnly, move || {
            let _ = doorbell.send(());
        });
        if is_paired(paths) {
            return;
        }
        let Some(watch) = watch else {
            std::thread::sleep(NO_WATCH_RETRY);
            continue;
        };
        // The sender lives in the watch, so `recv` ends only with a ring.
        while rang.recv().is_ok() {
            if is_paired(paths) {
                return;
            }
            if !watch.is_alive() {
                break; // the folder was replaced: watch the new one
            }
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
