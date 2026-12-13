//! Nomo.app replaces itself on the Mac (NOM-341, slice 8): the install step `nomo update` runs once the
//! signed update file (`update_manifest`, the NOM-368 trust chain) named a newer version and the app's zip
//! downloaded with exactly the signed size and SHA-256 (`self_update`). No TypeScript original.
//!
//! THE ORDER, under `setup.lock`:
//! The bundle rules themselves (unpack, signature, Gatekeeper, whose bundle, where this account may write, how an
//! app is opened) are `mac_bundle`'s, shared with `nomo setup`'s install (`setup::macos_app`).
//!
//! 1. Unpack the zip (`mac_bundle::unpack`) into a work folder BESIDE the app (`<folder>/.Nomo.app.<pid>.tmp`,
//!    owner-only, the name `nomo setup`'s install uses too), so the swap stays on one volume. It must hold exactly
//!    one plain `Nomo.app`.
//! 2. Check what it unpacked to, before anything changes (`mac_bundle::verify`): `codesign --verify --strict
//!    --deep` against a Developer ID app of team H79Y35YW74 whose identifier is `gg.nomo.desktop`, then
//!    `spctl --assess --type execute` (Gatekeeper: notarised; assessing only reads and never prompts); its
//!    `Contents/MacOS/nomo` has the SHA-256 the update file signed for the engine (`nomo-darwin`); that `nomo
//!    --version` prints the signed version. Any failure leaves the installed app untouched.
//! 3. THE SWAP: `setup::exchange`, one `renameatx_np(RENAME_SWAP)`: the path always holds a whole app, the old
//!    one lands where the new one was. Nothing inside a signed bundle is ever edited (that breaks its signature):
//!    bundles move whole. Only a volume that cannot exchange gets the two-rename swap, which parks the old app at
//!    `<app>.<pid>.swap` for a moment; a run killed there is put right by the next run's `mac_bundle::recover`.
//!    The old app then moves to the work folder's `old.app`: with no app at the path, `recover` restores a dead
//!    run's `old.app` instead of that same run's `.swap` (only its swap back cut off half way leaves both), and a
//!    `.swap` otherwise. `nomo update` recovers under the lock it holds through `apply`, so a swap never runs
//!    beside a dead run's leftovers.
//! 4. Only when Nomo Desktop ran as the update began (one the user quit is never started): the new app is opened
//!    with `/usr/bin/open -n -g` (Launch Services, as a login item or a double-click starts it), and the usual
//!    handover follows: the new companion takes the slot and stops the older one (`claim_companion`). THE HEALTH
//!    CHECK is the Windows one: unless a companion of the new build holds the slot within [`HEALTH_WAIT`], the
//!    new one is stopped (and waited for), one that claims the slot late is stopped too, the bundles are swapped
//!    back, and the old app is opened again unless a companion of another build already holds the slot (and
//!    only when its signature passes: no unsigned copy is ever started).
//! 5. The work folder (the old bundle) is deleted.
//!
//! THE LOGIN ITEM survives: `SMAppService.mainApp` registers the app by its bundle identifier and signing team
//! (Background Task Management keeps the item with the app's path), and the swap keeps all three: the same path,
//! `gg.nomo.desktop`, the same team. This is how in-place updaters (Sparkle) replace a login-item app. Not
//! proven on a device yet (slice 8's device pass). If macOS ever dropped it, the login-item rule reads it as
//! gone and never re-adds it on its own (`login_item::sync`); the menu's switch adds it back.
//!
//! NEVER ELEVATED: an app this account cannot replace (`mac_bundle::can_replace`: a root-owned bundle, a folder it
//! cannot write such as `/Applications` for a standard user), or a bundle at that path that is not Nomo Desktop
//! (`mac_bundle::is_ours`), is never touched; `nomo update` says where to download the new one
//! (`mac_bundle::DOWNLOAD_PAGE`) and Nomo Desktop's menu shows "Update available".

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::ids;
use super::mac_bundle::{self, can_replace, is_ours, temp_base};
use super::update::{
    ApplyError, DesktopStart, HEALTH_WAIT, InstallLock, VERSION_CHECK_DIR, VERSION_WAIT,
    engine_reports, sha256_of,
};
use super::update_manifest::{Manifest, Version};
use crate::base::paths::{EnvLookup, StatePaths};
use crate::base::procs::Pid;
use crate::helper::ownership;
use crate::setup::{self, SwapFailed, Swapped};

/// How the new app is checked and opened. Outside the tests always [`Checks::production`]: the tests put an
/// ad-hoc-signed stand-in app and a stand-in `open` through the same steps.
#[derive(Debug, Clone)]
pub struct Checks {
    /// An ad-hoc-signed stand-in: the requirement asks the identifier alone and Gatekeeper is not asked
    /// (`mac_bundle::requirement`). Never outside the tests.
    pub adhoc: bool,
    /// What opens an app (`mac_bundle::OPEN`).
    pub open: String,
    /// How long a new companion has to hold the slot ([`HEALTH_WAIT`]).
    pub health_wait: Duration,
    /// Swap with two renames, as on a volume that cannot exchange (exFAT, SMB; APFS always can), so the tests
    /// reach that path. Never outside the tests.
    pub two_renames: bool,
}

impl Checks {
    pub fn production() -> Self {
        Checks {
            adhoc: false,
            open: mac_bundle::OPEN.to_owned(),
            health_wait: HEALTH_WAIT,
            two_renames: false,
        }
    }
}

/// The installed app `nomo update` updates: the bundle this engine runs from (`<…>.app/Contents/MacOS/nomo`,
/// what Nomo Desktop's schedule starts), else `~/Applications/Nomo.app`, else
/// `/Applications/Nomo.app` (`mac_bundle::system_apps`: the seam's in a developer's build). Never one on
/// a disk image or a translocated copy, and never another app by that name (the Nomo iPhone app on an Apple
/// silicon Mac sits at `/Applications/Nomo.app`): a copy counts when it is Nomo's (`mac_bundle::is_ours`), so
/// with only another app there `nomo update` says the app is not installed rather than that it cannot replace it.
pub fn installed_bundle(env: &impl EnvLookup) -> Option<PathBuf> {
    let own = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|exe| bundle_of(&exe));
    own.or_else(|| {
        let home = env("HOME").filter(|h| h.starts_with('/'));
        let user = home.map(|h| Path::new(&h).join("Applications"));
        let seams = crate::base::paths::SEAMS_HONOURED;
        user.into_iter()
            .chain([mac_bundle::system_apps(env, seams)])
            .map(|apps| apps.join(ids::MACOS_APP_BUNDLE))
            // A copy the two-rename swap left parked (no app at the path) is still this install: the run's
            // `mac_bundle::recover` brings it back.
            .find(|p| mac_bundle::is_ours(p) || mac_bundle::stranded(p))
    })
}

/// The bundle whose `Contents/MacOS/nomo` is `engine`, when it is an installed one (as
/// `login_item::macos_bundled_companion` says for its companion).
fn bundle_of(engine: &Path) -> Option<PathBuf> {
    let macos = engine.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let named = engine.file_name()? == ids::ENGINE_BINARY
        && macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents";
    let companion = macos.join(ids::BINARY_NAME);
    (named && super::login_item::macos_bundled_companion(&companion)).then(|| bundle.to_owned())
}

/// The app's version, `CFBundleShortVersionString` (`base::version::bundle_version`; `None`: unreadable or not
/// plain).
pub fn bundle_version(bundle: &Path) -> Option<Version> {
    Version::parse(&crate::base::version::bundle_version(bundle)?)
}

/// THE STEP (see the module docs): replace `bundle` with the app in `zip` (already exactly the signed file),
/// checked with `checks` ([`Checks::production`] outside the tests) and against `m`. `skip_start`: a test run,
/// nothing is opened. The caller has put right a dead run's leftovers under this same lock (`mac_bundle::recover`
/// in `self_update::run_untraced`): the swap never runs beside them.
///
/// # Errors
///
/// [`ApplyError`]: the installed app is back as it was unless the message says otherwise.
pub fn apply(
    _lock: &InstallLock,
    bundle: &Path,
    zip: &Path,
    m: &Manifest,
    checks: &Checks,
    paths: &StatePaths,
    skip_start: bool,
) -> Result<DesktopStart, ApplyError> {
    let install = |why: String| ApplyError::Install(io::Error::other(why));
    if !can_replace(bundle) || !is_ours(bundle) {
        return Err(install(
            "the installed app is not a Nomo app this account may replace".to_owned(),
        ));
    }
    let mut work = Work::new(bundle).map_err(|e| install(format!("work folder: {e}")))?;
    let new = mac_bundle::unpack(zip, &work.dir.join("new")).map_err(install)?;
    mac_bundle::verify(&new, checks.adhoc).map_err(install)?;
    let engine = new.join("Contents").join("MacOS").join(ids::ENGINE_BINARY);
    match sha256_of(&engine) {
        Ok(sha) if sha == m.engine.sha256 => {}
        Ok(_) => return Err(install("its nomo is not the signed engine".to_owned())),
        Err(e) => return Err(install(format!("its nomo: {e}"))),
    }
    let version = m.version.to_string();
    let check = paths.root().join(VERSION_CHECK_DIR);
    if let Err(why) = engine_reports(&engine, &version, VERSION_WAIT, &check) {
        return Err(ApplyError::NotRunnable {
            why,
            roll_back: None,
        });
    }
    let desktop_ran = super::companion_alive(paths);
    // The old app lands where the new one was (inside the work folder), or where the two-rename swap parked it
    // (`<app>.<pid>.swap`); either way it then moves to the work folder's `old.app` (`Work::take_in`).
    // Stranded (no app at the path): the next run's `mac_bundle::recover` brings the parked one back.
    let old = exchange(&new, bundle, checks).map_err(|e| ApplyError::Install(e.into()))?;
    let old = work.take_in(old);
    if skip_start {
        return Ok(DesktopStart::Skipped);
    }
    if !desktop_ran {
        return Ok(DesktopStart::NotRunning);
    }
    let stamp = format!("{} {}", m.version, m.build);
    let Err(why) = open_checked(bundle, &stamp, paths, checks) else {
        return Ok(DesktopStart::Restarted);
    };
    // A new companion still taking over at the deadline may claim the slot after it: stop the one there is,
    // give a late claim the takeover's own wait to happen, and stop that one too, before the swap back.
    stop_new(&stamp, paths);
    if super::within(tries(super::TAKEOVER_WAIT), || {
        holder_of(&stamp, paths).is_some()
    }) {
        stop_new(&stamp, paths);
    }
    // On failure the old app may be the only good copy: kept where it is, never deleted with the work folder
    // (`keep`). The next run's `mac_bundle::recover` puts it back if the path is empty, else deletes it.
    let roll_back = if old == work.dir.join(mac_bundle::OLD_APP) {
        match exchange(&old, bundle, checks) {
            Ok(bad) if bad.starts_with(&work.dir) => {
                // The failed app now sits at `old.app`: deleted at once, so that name only ever holds the good
                // copy. If this fails, the work folder's drop deletes it.
                let _ = std::fs::remove_dir_all(&bad);
                None
            }
            Ok(bad) => {
                work.also = Some(bad);
                None
            }
            Err(SwapFailed::Unchanged(e)) => {
                work.keep = true;
                Some(format!(
                    "putting the old app back failed: {e}; the new app stays, and the previous app is at {} until \
                     Nomo next changes the app",
                    old.display()
                ))
            }
            Err(SwapFailed::Stranded { old: failed, error }) => {
                work.keep = true;
                Some(format!(
                    "putting the old app back failed half way: {error}; no app is at {}: the previous app is at {}, \
                     and Nomo puts it back the next time it changes the app (the new app that failed is at {failed})",
                    bundle.display(),
                    old.display()
                ))
            }
        }
    } else {
        // `take_in` could not move it to `old.app`: a two-rename swap back cut off half way would then leave the
        // next `recover` nothing to tell the failed app from the old one by, so the new app stays.
        work.keep = true;
        Some(format!(
            "the old app could not be set aside, so the new app stays; the previous app is at {} until Nomo next \
             changes the app. Open the Nomo app to start it again.",
            old.display()
        ))
    };
    // Never a copy whose signature fails (it passed once; this asks again before starting it).
    if roll_back.is_none()
        && !held_by_another_build(&stamp, paths)
        && mac_bundle::signature(bundle, checks.adhoc, false).is_ok()
    {
        let _ = mac_bundle::open_app(&checks.open, bundle);
    }
    Err(ApplyError::DesktopNotUp { why, roll_back })
}

/// `setup::exchange` of `new` and `bundle` (`setup::two_renames` when `checks` asks, in the tests); where the app
/// that was at `bundle` is now.
///
/// # Errors
///
/// What did not happen, and where things are ([`SwapFailed`]).
fn exchange(new: &Path, bundle: &Path, checks: &Checks) -> Result<PathBuf, SwapFailed> {
    let (a, b) = (new.to_string_lossy(), bundle.to_string_lossy());
    let swapped = if checks.two_renames && cfg!(test) {
        setup::two_renames(&a, &b)
    } else {
        setup::exchange(&a, &b)
    };
    match swapped? {
        Swapped::Done => Ok(new.to_owned()),
        Swapped::OldAt(parked) => Ok(PathBuf::from(parked)),
    }
}

/// How many [`super::SETTLE_POLL`] looks fill `wait`.
fn tries(wait: Duration) -> u32 {
    u32::try_from(wait.as_millis() / super::SETTLE_POLL.as_millis().max(1)).unwrap_or(u32::MAX)
}

/// A work folder beside the app, deleted whole when dropped (with the old bundle in it, or `also`, where the
/// two-rename swap parked a copy), unless `keep`: a failed swap back left the only good copy in it.
struct Work {
    dir: PathBuf,
    also: Option<PathBuf>,
    keep: bool,
}

impl Work {
    fn new(bundle: &Path) -> io::Result<Self> {
        let mut dir = temp_base(bundle).into_os_string();
        dir.push(format!(".{}.tmp", std::process::id()));
        let dir = PathBuf::from(dir);
        crate::base::fsx::create_dir_mode(&dir, 0o700)?;
        Ok(Work {
            dir,
            also: None,
            keep: false,
        })
    }

    /// Move `old` (where the forward swap left the old app: the work folder's `new/`, or the two-rename swap's
    /// `<app>.<pid>.swap`) to the work folder's `mac_bundle::OLD_APP`; where it is now. That name tells the next
    /// run's `mac_bundle::recover` the forward swap finished, so with no app at the path it restores this copy and
    /// not a `.swap` (then the failed new app, parked by a swap back cut off half way); and a swap back never parks
    /// onto it. Left where it is if the move fails (outside the folder: `also`, deleted with it).
    fn take_in(&mut self, old: PathBuf) -> PathBuf {
        let inside = self.dir.join(mac_bundle::OLD_APP);
        if old == inside {
            return old;
        }
        if std::fs::rename(&old, &inside).is_ok() {
            return inside;
        }
        if !old.starts_with(&self.dir) {
            self.also = Some(old.clone());
        }
        old
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        for dir in std::iter::once(&self.dir).chain(&self.also) {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The live companion holding the slot, and whether it is of `stamp` (`<version> <build>`).
fn slot_holder(stamp: &str, paths: &StatePaths) -> Option<(Pid, bool)> {
    let holder = ownership::read_pidfile(&paths.companion_pid())?;
    let same = holder
        .version
        .as_deref()
        .zip(holder.build.as_deref())
        .is_some_and(|vb| stamp.split_once(' ') == Some(vb));
    (super::companion_alive(paths) && super::is_live_companion(holder.pid))
        .then_some((holder.pid, same))
}

/// Is the slot held by a live companion of `stamp`? Its pid, then.
fn holder_of(stamp: &str, paths: &StatePaths) -> Option<Pid> {
    slot_holder(stamp, paths).and_then(|(pid, same)| same.then_some(pid))
}

/// Does a live companion of another build than `stamp` hold the slot (the old one still runs: nothing to open)?
fn held_by_another_build(stamp: &str, paths: &StatePaths) -> bool {
    slot_holder(stamp, paths).is_some_and(|(_, same)| !same)
}

/// Open the new app and wait (up to `checks.health_wait`) until a companion of `stamp` holds the slot.
///
/// # Errors
///
/// Why it is not up, for the trace.
fn open_checked(
    bundle: &Path,
    stamp: &str,
    paths: &StatePaths,
    checks: &Checks,
) -> Result<(), String> {
    mac_bundle::open_app(&checks.open, bundle).map_err(|e| format!("could not open it: {e}"))?;
    let deadline = Instant::now() + checks.health_wait;
    // ponytail: SETTLE_POLL checks of a bounded wait, once per update (as `update::start_desktop_checked`); a
    // watch on companion.pid is the upgrade.
    loop {
        if holder_of(stamp, paths).is_some() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "it did not hold the slot within {} ms",
                checks.health_wait.as_millis()
            ));
        }
        std::thread::sleep(super::SETTLE_POLL);
    }
}

/// Stop the companion of the new build holding the slot (it was not up within the wait, so it is not trusted to
/// stay) and wait, within the takeover's wait, until it is gone. One that never claimed the slot cannot be
/// named, and exits on its own when it finds the slot taken.
fn stop_new(stamp: &str, paths: &StatePaths) {
    if let Some(pid) = holder_of(stamp, paths) {
        let _ = crate::base::procs::terminate(pid);
        let _ = super::within(tries(super::TAKEOVER_WAIT), || {
            !super::is_live_companion(pid)
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;
