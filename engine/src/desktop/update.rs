//! Nomo Desktop follows the plugin (Windows, owner 2026-12-10): when a NEWER engine version runs on a computer
//! whose install folder (`desktop::install`) holds an older one, the folder is brought up to this build, and
//! the helper and Nomo Desktop move onto the new files. No "run setup again" step.
//!
//! Who: a hook (or command) of the newer build, at the one moment it would start a helper anyway
//! (`ownership::helper_program`, which already reads the folder's build stamp). It never copies anything
//! itself: a hook's whole budget is a few ms (~180 ms on Windows), and two ~10 MB copies plus an antivirus scan
//! are not. It starts `nomo desktop-update` instead of the helper, detached as the helper would be, and that
//! process installs and then starts what runs from the new copy. The hook pays exactly the spawn it was going
//! to pay.
//!
//! Never downgrades, never swaps back and forth ([`decide`]): only a strictly newer version replaces the
//! folder's build. The same version with another build stamp is kept: one release version has several builds
//! (2.5.8 has three Windows stamps), and two plugin copies of one version would otherwise swap the folder
//! without end (only a developer's build replaces it, to test this very path; `nomo setup` installs any build
//! by hand). Two plugins at different versions on one computer (Claude Code's cache and `~/.nomo`) settle on
//! the newer one.
//!
//! What is copied is what the plugin ships: both files are checked against the `SHA256SUMS` beside them
//! before anything is copied (a half-updated `~/.nomo` never pairs a new engine with an old Nomo Desktop), and
//! each copy again inside the install folder (`install::install_staged`). An engine the release did not ship
//! (a developer's, which `tools/dev-bin.sh` writes over the release's file) installs nothing and counts no try.
//!
//! Fails quietly: a failed install puts the old pair and its stamp back (a new Nomo Desktop that does not come
//! up included: [`apply`]'s health check; a roll-back that cannot put a file back removes the stamp instead), is
//! traced (`desktop-update`), and this build tries at most [`MAX_ATTEMPTS`] times in all (`update-tried`, beside
//! the stamp), never in a loop.
//!
//! macOS and Linux need none of this: there is no install folder. A helper runs from the plugin's own file,
//! which Unix can replace while it runs, and a hook of a newer build replaces an older helper; the Mac's Nomo
//! Desktop is the app bundle, which keeps a newer helper and updates with the app.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;

use super::install::{self, Installed, Source};
use crate::base::clock::Clock;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::trace::TraceFile;
use crate::base::version::{build_differs, version_outranks};
use crate::helper::ownership;

/// The entry a hook starts instead of the helper (`cli.rs`).
pub const ENTRY: &str = "desktop-update";

/// `update-tried` in the install folder: `<version> <build stamp> <attempts>` of the build that last tried to
/// install itself there and did not finish. Gone once an install succeeds.
pub(crate) const TRIED_FILE: &str = "update-tried";

/// How many times one build tries to install itself: the first try and one retry. Past it the folder keeps its
/// build until `nomo setup` (or a newer build) replaces it.
pub const MAX_ATTEMPTS: u32 = 2;

/// The checksums the release ships beside the binaries (`plugin/bin/SHA256SUMS`).
const SUMS_FILE: &str = "SHA256SUMS";

/// Claude Code's hook launcher on Windows (`plugin/bin/nomo-hook.exe`, NOM-333): a byte copy of the engine that
/// `SHA256SUMS` does not list (`tools/check-shipped-binaries.sh`), so it is checked against the engine's line.
/// Its hooks start a helper from it, so this is how a Claude Code hook reaches the update.
const HOOK_LAUNCHER: &str = "nomo-hook.exe";
const ENGINE_PUBLISHED: &str = "nomo-windows-x86_64.exe";

/// In the state folder: touched when a busy run writes its trace line. Hooks that want a helper while an
/// install holds the lock (the health wait, a long `nomo setup`) each start a `desktop-update` that finds it
/// busy; at most one line per [`BUSY_TRACE_EVERY`] keeps them from filling the trace.
const BUSY_MARK: &str = "desktop-update-busy";
const BUSY_TRACE_EVERY: Duration = Duration::from_secs(60);

/// What a build does about the install folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The folder holds this very build.
    Current,
    /// Leave it: a newer version, the same version, one we cannot read, or this build gave up on it.
    Keep,
    /// Install this build over it.
    Replace,
}

/// THE RULE, pure. `mine`: this build's `<version> <build stamp>`. `installed`: the folder's stamp (`None`:
/// missing or unreadable). `attempts`: how often THIS build already tried ([`TRIED_FILE`]). `dev_build`: a
/// developer's build (`DEV_BUILD`).
///
/// - the same stamp: [`Decision::Current`];
/// - this build tried [`MAX_ATTEMPTS`] times: keep;
/// - no stamp: replace only when THIS build already tried (its own install cut off, or a roll-back that could
///   not put the old pair back and so removed the stamp), within the tries, so the folder recovers. Otherwise
///   keep: an `uninstall` that stopped half way (it removes the stamp first) is never undone by a hook. The
///   version is never ordered against an unknown one;
/// - a stamp: replace only a strictly older version ([`version_outranks`], fail-safe on what it cannot read). The
///   same version with another build stamp is kept (several builds of one release would swap the folder back and
///   forth), except by a developer's build ([`build_differs`]). An older build never replaces a newer one.
pub fn decide(mine: &str, installed: Option<&str>, attempts: u32, dev_build: bool) -> Decision {
    if installed == Some(mine) {
        return Decision::Current;
    }
    if attempts >= MAX_ATTEMPTS {
        return Decision::Keep;
    }
    let Some(installed) = installed else {
        return if attempts > 0 {
            Decision::Replace
        } else {
            Decision::Keep
        };
    };
    let (my_version, my_build) = split(mine);
    let (version, build) = split(installed);
    let newer = version_outranks(my_version, Some(version));
    let rebuilt = dev_build && my_version == version && build_differs(build, my_build);
    if newer || rebuilt {
        Decision::Replace
    } else {
        Decision::Keep
    }
}

/// `<version> <build stamp>` → its two words (no build stamp: `None`).
fn split(stamp: &str) -> (&str, Option<&str>) {
    match stamp.split_once(' ') {
        Some((version, build)) => (version, Some(build.trim())),
        None => (stamp, None),
    }
}

/// How often the build `mine` already tried to install itself into `dir`: [`TRIED_FILE`] when it names that
/// build, else 0.
fn attempts(dir: &Path, mine: &str) -> u32 {
    fsx::read_limited(&dir.join(TRIED_FILE), 128).map_or(0, |text| {
        text.trim()
            .strip_prefix(mine)
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or(0)
    })
}

/// The hook's question, asked only when the folder does not hold this build: should this hook start
/// `nomo desktop-update` instead of the helper? `stamp`: the folder's, already read by the caller. One more
/// tiny read ([`TRIED_FILE`]), never the executables.
pub fn due(dir: &Path, stamp: Option<&str>) -> bool {
    let mine = install::this_build();
    decide(
        &mine,
        stamp,
        attempts(dir, &mine),
        crate::hook::shim_upkeep::DEV_BUILD,
    ) == Decision::Replace
}

/// What happened to Nomo Desktop after an install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopStart {
    /// It ran: started again on the new copy, and the new one holds the slot.
    Restarted,
    /// None ran when the update began (never started over the user's quit): the helper was started from the
    /// new copy instead.
    NotRunning,
    /// Not started: a test run (`NOMO_SKIP_WATCHDOG=1`).
    Skipped,
}

impl DesktopStart {
    pub fn as_str(self) -> &'static str {
        match self {
            DesktopStart::Restarted => "restarted",
            DesktopStart::NotRunning => "not-running",
            DesktopStart::Skipped => "skipped",
        }
    }
}

/// A file to install and the SHA-256 (hex) its copy in the install folder must have.
#[derive(Debug, Clone, Copy)]
pub struct Checked<'a> {
    pub path: &'a Path,
    pub sha256: &'a str,
}

impl<'a> Checked<'a> {
    fn source(self) -> Source<'a> {
        Source {
            path: self.path,
            sha256: Some(self.sha256),
        }
    }
}

/// Why [`apply`] did not install. The old pair and its stamp are back in every case (unless the message says
/// putting them back failed too).
#[derive(Debug)]
pub enum ApplyError {
    /// This process runs elevated: Nomo Desktop and the helper would too, out of a normal `uninstall`'s reach.
    /// Nothing was touched.
    Elevated,
    /// The copy, a check, a rename or the stamp failed (the full error, with any failed roll-back).
    Install(io::Error),
    /// The new Nomo Desktop did not hold the slot within [`HEALTH_WAIT`]: it was stopped and the old pair put
    /// back. The caller records the build as bad. `roll_back`: why putting the old pair back failed, if it did.
    DesktopNotUp {
        why: String,
        roll_back: Option<String>,
    },
    /// The new `nomo.exe` did not answer `--version` with the version being installed (it does not run, or it
    /// is another version than the stamp says): the old pair was put back before anything was started from
    /// it. `roll_back`: as for [`ApplyError::DesktopNotUp`].
    NotRunnable {
        why: String,
        roll_back: Option<String>,
    },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApplyError::Elevated => f.write_str("elevated: not updated"),
            ApplyError::Install(e) => write!(f, "{e}"),
            ApplyError::DesktopNotUp {
                why,
                roll_back: None,
            } => write!(f, "desktop-not-up: {why}"),
            ApplyError::DesktopNotUp {
                why,
                roll_back: Some(back),
            } => write!(f, "desktop-not-up: {why}; {back}"),
            ApplyError::NotRunnable {
                why,
                roll_back: None,
            } => write!(f, "engine-not-runnable: {why}"),
            ApplyError::NotRunnable {
                why,
                roll_back: Some(back),
            } => write!(f, "engine-not-runnable: {why}; {back}"),
        }
    }
}

/// `setup.lock` held: [`apply`] runs only under it.
#[derive(Debug)]
pub struct InstallLock {
    _file: std::fs::File,
}

/// How long a new Nomo Desktop may take to hold the slot: an older one's takeover (asked, the grace, then a hard
/// stop and [`super::TAKEOVER_WAIT`]) plus the time an antivirus takes over a fresh unsigned `.exe` on its first
/// start (the ~5 s `install::start_companion_checked` allows). 12 s on Windows.
pub const HEALTH_WAIT: Duration = TAKEOVER_GRACE
    .saturating_add(super::TAKEOVER_WAIT)
    .saturating_add(super::SETTLE_POLL.saturating_mul(install::START_TRIES));
/// Windows asks the older companion to stop and waits this long before a hard stop.
#[cfg(windows)]
const TAKEOVER_GRACE: Duration = ownership::STOP_GRACE;
/// Unix stops it with SIGTERM at once.
#[cfg(not(windows))]
const TAKEOVER_GRACE: Duration = Duration::ZERO;

/// THE REUSABLE STEP (the downloading self-updater calls it too). Under `setup.lock` (`_lock`), install
/// `engine` and `companion` into `dir`, each copy checked against its SHA-256 inside the folder
/// (`install::install_staged`; a running file is renamed aside), and move what runs onto the new copy:
/// - Nomo Desktop, only when one ran as the update began (one the user quit is never started): started from
///   the new copy, where the running older one hands over to it (`claim_companion`). Before anything is started,
///   the new `nomo.exe --version` must print the stamp's version, or the old pair goes back
///   ([`ApplyError::NotRunnable`]). THE HEALTH CHECK: unless the
///   new one holds the slot within [`HEALTH_WAIT`] (it exits, or never claims), it is stopped and the old pair
///   goes back ([`ApplyError::DesktopNotUp`]), and the old one is started again if it already quit. Its path
///   never changes, so the sign-in entry and the user's Task Manager switch stay as they are, and its first
///   login-item sync finds nothing to do (#116's rules hold as at any start). A GUI program started with no
///   window: nothing flashes. It starts the helper itself.
/// - Otherwise the helper: an older one is replaced by one started from the new `nomo.exe` (the hook's own rule,
///   `ownership::ensure_helper_with`), so no helper is left running from a plugin folder.
///
/// `stamp` (`<version> <build stamp>` of the build BEING INSTALLED, which is not the running build when an old
/// engine installs a downloaded one) is written only after the health check passed; until then the folder keeps
/// its old stamp. Refused when this process runs elevated (not in a test run, as setup). `skip_start`: a test run, nothing is
/// started.
///
/// # Errors
///
/// [`ApplyError`].
pub fn apply(
    _lock: &InstallLock,
    dir: &Path,
    engine: Checked<'_>,
    companion: Checked<'_>,
    stamp: &str,
    paths: &StatePaths,
    skip_start: bool,
) -> Result<(Installed, DesktopStart), ApplyError> {
    // As setup: a test run starts nothing, so nothing would run elevated.
    if !skip_start && install::starts_elevated(&crate::base::paths::process_env) {
        return Err(ApplyError::Elevated);
    }
    let desktop_ran = super::companion_alive(paths);
    let mut staged = install::install_staged(dir, engine.source(), companion.source(), stamp)
        .map_err(ApplyError::Install)?;
    if skip_start {
        let installed = staged.commit(stamp).map_err(ApplyError::Install)?;
        return Ok((installed, DesktopStart::Skipped));
    }
    // THE FIRST HEALTH CHECK, before anything is started from the new pair: the new engine runs and is the
    // version the stamp names (a pair signed or listed by mistake is caught here, not by a user).
    let version = stamp.split_once(' ').map_or(stamp, |(version, _)| version);
    let check = paths.root().join(VERSION_CHECK_DIR);
    if let Err(why) = engine_reports(&staged.installed.engine, version, VERSION_WAIT, &check) {
        let roll_back = staged.roll_back().err().map(|e| e.to_string());
        // A swapped pair's Nomo Desktop, run as `nomo.exe --version`, takes the slot over before it is killed.
        restart_old_desktop(
            desktop_ran,
            roll_back.as_deref(),
            &staged.installed.companion,
            paths,
        );
        return Err(ApplyError::NotRunnable { why, roll_back });
    }
    if desktop_ran
        && let Err(why) = start_desktop_checked(&staged.installed.companion, stamp, paths)
    {
        let roll_back = staged.roll_back().err().map(|e| e.to_string());
        // The old one may have quit already, asked by the new one before it was stopped.
        restart_old_desktop(
            desktop_ran,
            roll_back.as_deref(),
            &staged.installed.companion,
            paths,
        );
        return Err(ApplyError::DesktopNotUp { why, roll_back });
    }
    let installed = staged.commit(stamp).map_err(ApplyError::Install)?;
    if desktop_ran {
        return Ok((installed, DesktopStart::Restarted));
    }
    // `me_desktop` false: no Nomo Desktop runs here (a hook's `desktop-update`, or `nomo update` with Desktop quit),
    // and the helper started is not `--from-desktop`, so its own claim takes the plugin side's rule too.
    ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
        // Raced or refused: the next hook starts one.
        let _ = ownership::spawn_detached(&installed.engine, &["cc-watchdog"]);
    });
    Ok((installed, DesktopStart::NotRunning))
}

/// After a roll-back: Nomo Desktop ran before the install and none runs now (the new pair's quit it, or took
/// its slot and was stopped), so the old one starts again on the old pair. Not when the roll-back failed:
/// then the folder holds no pair to start.
fn restart_old_desktop(
    desktop_ran: bool,
    roll_back: Option<&str>,
    companion: &Path,
    paths: &StatePaths,
) {
    if desktop_ran && roll_back.is_none() && !super::companion_alive(paths) {
        let _ = install::start_companion(companion);
    }
}

/// How long a new engine may take to answer `--version` and exit: its first start, which an antivirus may scan
/// first (the ~5 s `install::start_companion_checked` allows), with room to spare.
pub(super) const VERSION_WAIT: Duration = Duration::from_secs(15);
/// In the state folder: the `--version` check's private working and temp folder, deleted after it.
pub(super) const VERSION_CHECK_DIR: &str = "version-check";

/// Does `engine --version` print exactly `want` and exit 0, all within `limit`? Run by the usage collector's
/// locked-down runner (`usage::sandbox::run_sandboxed`): full path, no shell, a cleared environment, no
/// window, output capped, and the whole run (output AND exit) under the one deadline, after which everything
/// it started is killed (Windows: its job object). `tmp` is its private folder, deleted after.
///
/// # Errors
///
/// Why it is not that version, for the trace.
pub(super) fn engine_reports(
    engine: &Path,
    want: &str,
    limit: Duration,
    tmp: &Path,
) -> Result<(), String> {
    use crate::usage::sandbox::{ChildSpec, RunError, run_sandboxed};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("--version: no runtime: {e}"))?;
    let spec = ChildSpec {
        program: engine,
        args: &["--version"],
        env: &[],
        timeout: limit,
    };
    let ran = runtime.block_on(run_sandboxed(
        &spec,
        tmp,
        &crate::base::paths::process_env,
        &|_| {},
    ));
    drop(runtime);
    let _ = std::fs::remove_dir_all(tmp);
    let out = match ran {
        Ok(out) => out,
        Err(RunError::Spawn(kind)) => return Err(format!("--version could not start: {kind}")),
        Err(RunError::Timeout) => {
            return Err(format!(
                "--version did not finish within {} ms",
                limit.as_millis()
            ));
        }
        Err(e) => return Err(format!("--version: {e}")),
    };
    let printed = String::from_utf8_lossy(&out.stdout);
    let printed = printed.trim();
    match out.code {
        Some(0) if printed == want => Ok(()),
        Some(0) => Err(format!("--version says {printed:?}, not {want}")),
        code => Err(format!("--version exited ({code:?})")),
    }
}

/// Start the companion and wait (up to [`HEALTH_WAIT`]) until a live Nomo Desktop of `stamp` holds the slot:
/// the one just started (its pidfile names it), or one of that build already running (the one just started
/// then exits at once). An older one still handing over does not count. The one started exiting otherwise ends
/// the wait at once. When none holds it, the one started is stopped (in-process, no `taskkill`), so nothing
/// runs the files about to be put back.
///
/// # Errors
///
/// Why it is not up, for the trace.
fn start_desktop_checked(companion: &Path, stamp: &str, paths: &StatePaths) -> Result<(), String> {
    let mut child =
        ownership::spawn_detached(companion, &[]).map_err(|e| format!("could not start: {e}"))?;
    let pid = child.id();
    let holds = || {
        super::companion_alive(paths)
            && ownership::read_pidfile(&paths.companion_pid()).is_some_and(|h| {
                h.pid.0 == pid
                    || h.version
                        .as_deref()
                        .zip(h.build.as_deref())
                        .is_some_and(|(v, b)| stamp.split_once(' ') == Some((v, b)))
            })
    };
    let deadline = Instant::now() + HEALTH_WAIT;
    // ponytail: SETTLE_POLL checks of a bounded wait (≤ HEALTH_WAIT, once per update, never in a hook); a watch
    // on companion.pid plus a thread waiting on the child is the upgrade, at the cost of the in-process kill.
    loop {
        if holds() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return if holds() {
                Ok(())
            } else {
                Err(format!("it exited ({status})"))
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "it did not hold the slot within {} s",
                HEALTH_WAIT.as_secs()
            ));
        }
        std::thread::sleep(super::SETTLE_POLL);
    }
}

/// `setup.lock` in the state folder, the lock `nomo setup` and `uninstall` hold while they change the install
/// folder (`setup/checkout.rs`), taken at once or not at all: one install folder changer at a time.
///
/// # Errors
///
/// `WouldBlock`: another holds it (it starts what runs itself); otherwise it could not be opened or locked.
pub fn install_lock(paths: &StatePaths) -> io::Result<InstallLock> {
    let file = ownership::open_lock_file(&paths.root().join("setup.lock"), true)?;
    match file.try_lock() {
        Ok(()) => Ok(InstallLock { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// At the installed Nomo Desktop's start: delete the copies the last install renamed aside
/// ([`install::prune_old_copies`]; that install's own prune ran while the old pair still ran from them). Only
/// under [`install_lock`], so never in the middle of an install, whose roll-back needs its `.old` copies (an update
/// starts the new Nomo Desktop before it commits): one that holds the lock prunes at its own commit.
pub fn prune_old_copies_at_start(paths: &StatePaths, dir: &Path) {
    if let Ok(_lock) = install_lock(paths) {
        install::prune_old_copies(dir);
    }
}

/// How a `desktop-update` run ended, for its trace line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Installed; what happened to Nomo Desktop.
    Updated(DesktopStart),
    /// Another install runs: nothing done, that one starts what runs.
    Busy,
    /// The folder does not need this build (another install finished first, a newer or the same version, or
    /// this build is done trying).
    Kept,
    /// This engine is not the file the plugin's `SHA256SUMS` lists (why): a build the release did not ship (a
    /// developer's) or a plugin folder caught half way through an update. Nothing installed, no try counted, the
    /// helper started from this build's own file. Traced as `kept`.
    NotShipped(String),
    /// Not installed (why, for the trace): the old pair stays, and the helper was started from this build's
    /// own file, as before this feature.
    Failed(String),
}

/// SHA-256 (hex) of `file`, read whole: the two ~10 MB programs, once per update.
pub(super) fn sha256_of(file: &Path) -> io::Result<String> {
    Ok(crate::crypto::hex(&crate::crypto::kdf::sha256(
        &std::fs::read(file)?,
    )))
}

/// The hash `sums` (a `SHA256SUMS` text: `<hex>  <name>` per line) lists for `name`.
pub(crate) fn listed<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        // `sha256sum`'s binary-mode marker.
        (file.trim_start().trim_start_matches('*') == name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hash)
    })
}

/// The `SHA256SUMS` beside the plugin's engine.
///
/// # Errors
///
/// Why there is none to read.
pub(crate) fn sums_beside(engine: &Path) -> Result<String, String> {
    sums_beside_if_any(engine)?.ok_or_else(|| format!("no readable {SUMS_FILE}"))
}

/// The `SHA256SUMS` beside the plugin's engine, `None` only when no such file exists at all.
///
/// # Errors
///
/// Why one that exists cannot be read (a link, too large, an I/O error), or there is no plugin folder.
pub(crate) fn sums_beside_if_any(engine: &Path) -> Result<Option<String>, String> {
    let sums_file = engine
        .parent()
        .map(|bin| bin.join(SUMS_FILE))
        .ok_or("no plugin folder")?;
    match fsx::read_limited(&sums_file, 4096) {
        Ok(sums) => Ok(Some(sums)),
        Err(fsx::ReadError::Io(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!("no readable {SUMS_FILE}")),
    }
}

/// `file`'s SHA-256, checked against what `sums` lists for its name, before anything is copied.
///
/// # Errors
///
/// Why it is not the file the release ships: a name `sums` does not list, another hash, unreadable.
pub(crate) fn shipped(sums: &str, file: &Path) -> Result<String, String> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("an unnamed file")?;
    let name = if name == HOOK_LAUNCHER {
        ENGINE_PUBLISHED
    } else {
        name
    };
    let want = listed(sums, name).ok_or_else(|| format!("{SUMS_FILE} does not list {name}"))?;
    let got = sha256_of(file).map_err(|e| format!("{name}: {e}"))?;
    if got.eq_ignore_ascii_case(want) {
        Ok(got)
    } else {
        Err(format!("{name} is not the file {SUMS_FILE} lists"))
    }
}

/// `nomo desktop-update` with its facts passed in: `engine` is this build's own file (the plugin's), whose
/// Nomo Desktop is beside it; `mine` its `<version> <build stamp>`. Skipped when this process runs elevated.
/// Re-decides under [`install_lock`], checks this engine against the plugin's `SHA256SUMS` (not listed: a build
/// the release did not ship, [`Outcome::NotShipped`], no try), counts the try in [`TRIED_FILE`] BEFORE the copy
/// (a try cut off half way counts too), checks Nomo Desktop against `SHA256SUMS` as well, [`apply`]s with `mine`,
/// and traces one `desktop-update` line with the builds, whatever the end (a busy one at most once a minute).
pub fn run(dir: &Path, engine: &Path, mine: &str, paths: &StatePaths, skip_start: bool) -> Outcome {
    let dev = crate::hook::shim_upkeep::DEV_BUILD;
    let installed_build = install::installed_build(dir);
    let trace_end = |outcome: Outcome, from: Option<&str>, attempt: Option<u32>| {
        trace(paths, from, mine, &outcome, attempt);
        outcome
    };
    // Setup refuses an elevated terminal too: Nomo Desktop and the helper would run elevated. A test run starts
    // nothing, so nothing would run elevated (setup's own exception).
    if !skip_start && install::starts_elevated(&crate::base::paths::process_env) {
        start_own_helper(engine, paths, skip_start);
        return trace_end(
            Outcome::Failed(ApplyError::Elevated.to_string()),
            installed_build.as_deref(),
            None,
        );
    }
    // Nothing to do (several hooks started one each, and another finished first): the lock is never touched.
    if decide(mine, installed_build.as_deref(), attempts(dir, mine), dev) != Decision::Replace {
        return trace_end(Outcome::Kept, installed_build.as_deref(), None);
    }
    let lock = match install_lock(paths) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            return trace_end(Outcome::Busy, installed_build.as_deref(), None);
        }
        Err(e) => {
            // The hook asked for a helper and nobody else will start one.
            start_own_helper(engine, paths, skip_start);
            return trace_end(
                Outcome::Failed(format!("lock: {e}")),
                installed_build.as_deref(),
                None,
            );
        }
    };
    let from = install::installed_build(dir);
    let tried = attempts(dir, mine);
    if decide(mine, from.as_deref(), tried, dev) != Decision::Replace {
        return trace_end(Outcome::Kept, from.as_deref(), None);
    }
    // Not the engine the release ships: nothing failed, so no try is counted (a developer's build would burn
    // both on a check it can never pass). Bounded all the same: this runs only when a hook wants a helper and
    // none runs, and it starts one.
    let sums =
        match sums_beside(engine).and_then(|sums| shipped(&sums, engine).map(|sha| (sums, sha))) {
            Ok(found) => found,
            Err(why) => {
                drop(lock);
                start_own_helper(engine, paths, skip_start);
                return trace_end(Outcome::NotShipped(why), from.as_deref(), None);
            }
        };
    let tried_file = dir.join(TRIED_FILE);
    // Unwritable: then nothing can be installed there either, and the install fails the same way.
    let _ = fsx::atomic_write(
        &tried_file,
        format!("{mine} {}", tried + 1).as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    );
    let applied = crate::setup::windows::companion_beside(engine)
        .ok_or_else(|| {
            format!(
                "no {} beside the engine",
                crate::setup::windows::COMPANION_PUBLISHED
            )
        })
        .and_then(|companion| {
            let (sums, engine_sha) = &sums;
            let companion_sha = shipped(sums, &companion)?;
            apply(
                &lock,
                dir,
                Checked {
                    path: engine,
                    sha256: engine_sha,
                },
                Checked {
                    path: &companion,
                    sha256: &companion_sha,
                },
                mine,
                paths,
                skip_start,
            )
            .map_err(|e| e.to_string())
        });
    let outcome = match applied {
        Ok((_, desktop)) => {
            fsx::remove_if_present(&tried_file);
            Outcome::Updated(desktop)
        }
        Err(why) => {
            start_own_helper(engine, paths, skip_start);
            Outcome::Failed(why)
        }
    };
    drop(lock);
    trace_end(outcome, from.as_deref(), Some(tried + 1))
}

/// What the hook would have done without this feature: the helper from this build's own file.
fn start_own_helper(engine: &Path, paths: &StatePaths, skip_start: bool) {
    if !skip_start {
        ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
            let _ = ownership::spawn_detached(engine, &["cc-watchdog"]);
        });
    }
}

/// `{event:"desktop-update",result,from,to,attempt?,desktop?,why?}`: one line per run.
fn trace(
    paths: &StatePaths,
    from: Option<&str>,
    to: &str,
    outcome: &Outcome,
    attempt: Option<u32>,
) {
    #[derive(Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'static str,
        from: Option<&'a str>,
        to: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        desktop: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<&'a str>,
    }
    let (result, desktop, why) = match outcome {
        Outcome::Updated(desktop) => ("updated", Some(desktop.as_str()), None),
        Outcome::Failed(why) => ("failed", None, Some(why.as_str())),
        Outcome::Busy if !busy_trace_due(paths) => return,
        Outcome::Busy => ("busy", None, None),
        Outcome::Kept => ("kept", None, None),
        Outcome::NotShipped(why) => ("kept", None, Some(why.as_str())),
    };
    TraceFile::new(paths.session_trace()).write(
        Clock::real().now(),
        &Line {
            event: ENTRY,
            result,
            from,
            to,
            attempt,
            desktop,
            why,
        },
    );
}

/// Is a busy line due ([`BUSY_MARK`] untouched for [`BUSY_TRACE_EVERY`])? If so, touches it. Racing runs may
/// each write one at the turn of the minute; still a handful, never one per hook.
fn busy_trace_due(paths: &StatePaths) -> bool {
    let mark = paths.root().join(BUSY_MARK);
    let recent = std::fs::metadata(&mark)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < BUSY_TRACE_EVERY));
    if recent {
        return false;
    }
    let _ = fsx::atomic_write(&mark, b"", Some(fsx::MODE_OWNER_ONLY));
    true
}

/// The `desktop-update` entry: Windows' install folder, this process's own file, the state folder. Elsewhere
/// (no install folder) it does nothing. Leaves the folder it was started in at once (the plugin's `bin`, which
/// a plugin update must be able to replace).
pub fn main() -> i32 {
    #[cfg(windows)]
    {
        use crate::base::paths::process_env;
        let paths = StatePaths::from_env(&process_env);
        let _ = std::env::set_current_dir(paths.root());
        let seams = crate::base::seams::Seams::from_env(&process_env);
        if let (Some(dir), Ok(engine)) = (
            install::windows_install_dir(&process_env),
            std::env::current_exe(),
        ) {
            run(
                &dir,
                &engine,
                &install::this_build(),
                &paths,
                seams.skip_helper,
            );
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    const OLD: &str = "2.5.9 aaaa";
    const NEW: &str = "2.5.10 bbbb";

    /// `(mine, installed, attempts, dev_build, want, why)`.
    type Case = (
        &'static str,
        Option<&'static str>,
        u32,
        bool,
        Decision,
        &'static str,
    );
    const CASES: &[Case] = &[
        (
            NEW,
            Some(OLD),
            0,
            false,
            Decision::Replace,
            "a newer version replaces an older one",
        ),
        (
            OLD,
            Some(NEW),
            0,
            false,
            Decision::Keep,
            "never an older version over a newer one",
        ),
        (
            NEW,
            Some(NEW),
            0,
            false,
            Decision::Current,
            "the same build: nothing to do",
        ),
        (
            NEW,
            Some(NEW),
            5,
            false,
            Decision::Current,
            "the same build, whatever was tried",
        ),
        (
            "2.5.10 cccc",
            Some(NEW),
            0,
            false,
            Decision::Keep,
            "a release: the same version is kept",
        ),
        (
            "2.5.10 cccc",
            Some(NEW),
            0,
            true,
            Decision::Replace,
            "a developer's build of it replaces",
        ),
        (
            "2.5.10",
            Some(NEW),
            0,
            true,
            Decision::Keep,
            "no build stamp of ours: not a different build",
        ),
        (
            "2.10.0 x",
            Some("2.9.0 y"),
            0,
            false,
            Decision::Replace,
            "numeric, not text: 2.10 beats 2.9",
        ),
        (
            NEW,
            Some("garbage"),
            0,
            false,
            Decision::Keep,
            "a stamp we cannot read: keep",
        ),
        (
            "0.0.0-dev x",
            Some(OLD),
            0,
            true,
            Decision::Keep,
            "a developer build never replaces a release",
        ),
        (
            NEW,
            None,
            0,
            false,
            Decision::Keep,
            "no stamp, never tried: a half-done uninstall is not undone",
        ),
        (
            NEW,
            None,
            0,
            true,
            Decision::Keep,
            "no stamp, never tried: not by a developer's build either",
        ),
        (
            NEW,
            None,
            1,
            false,
            Decision::Replace,
            "no stamp after our own failed try: the retry",
        ),
        (
            NEW,
            Some(OLD),
            1,
            false,
            Decision::Replace,
            "one failed try: one retry",
        ),
        (
            NEW,
            Some(OLD),
            MAX_ATTEMPTS,
            false,
            Decision::Keep,
            "tried enough: never a loop",
        ),
        (
            NEW,
            None,
            MAX_ATTEMPTS,
            false,
            Decision::Keep,
            "tried enough, no stamp: keep",
        ),
    ];

    #[test]
    fn the_decision_table() {
        for &(mine, installed, attempts, dev, want, why) in CASES {
            assert_eq!(decide(mine, installed, attempts, dev), want, "{why}");
        }
    }

    /// Two plugins on one computer (Claude Code's cache and `~/.nomo`), their hooks taking turns in every order,
    /// each install a success (so `update-tried` is gone each time): at different versions the folder changes
    /// once, to the newer build; two release builds of ONE version (2.5.8 has three Windows stamps) never swap it.
    #[test]
    fn two_plugin_copies_never_ping_pong() {
        let one_version = ["2.5.8 scxzbd", "2.5.8 p2fcqt"];
        for (pair, start, want, changes) in [
            ([OLD, NEW], OLD, NEW, 1),
            ([NEW, OLD], OLD, NEW, 1),
            (one_version, one_version[0], one_version[0], 0),
            (
                [one_version[1], one_version[0]],
                one_version[0],
                one_version[0],
                0,
            ),
        ] {
            let mut installed = start;
            let mut changed = 0;
            for _ in 0..10 {
                for mine in pair {
                    if decide(mine, Some(installed), 0, false) == Decision::Replace {
                        installed = mine;
                        changed += 1;
                    }
                }
            }
            assert_eq!((installed, changed), (want, changes), "{pair:?}");
        }
    }

    /// The first health check: the new engine must print exactly the version being installed. Another version,
    /// a failing one, one that never answers, and one that answers, closes its output and then hangs (each
    /// killed at the limit) fail it. Unix only: the stand-in engine is a shell script.
    #[cfg(unix)]
    #[test]
    fn the_new_engine_must_answer_version_with_the_stamped_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = TestDir::new("update-version");
        let engine = |name: &str, body: &str| {
            let path = tmp.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        // A script just written can be "busy" for a moment while another test's fork still holds its write
        // handle (Linux ETXTBSY): asked again then.
        let ask = |path: &Path, want: &str, wait: Duration| {
            for _ in 0..50 {
                match engine_reports(path, want, wait, &tmp.path().join("check")) {
                    Err(why) if why.contains("busy") => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    answer => return answer,
                }
            }
            Err("busy".to_owned())
        };
        let good = engine("good", "echo 2.5.10");
        assert_eq!(ask(&good, "2.5.10", Duration::from_secs(10)), Ok(()));
        let why = ask(&good, "2.5.11", Duration::from_secs(10)).unwrap_err();
        assert!(why.contains("not 2.5.11"), "{why}");
        let failing = engine("failing", "echo 2.5.10; exit 3");
        let why = ask(&failing, "2.5.10", Duration::from_secs(10)).unwrap_err();
        assert!(why.contains("exited"), "{why}");
        for (name, body) in [
            ("hung", "exec sleep 30"),
            ("closes-then-hangs", "echo 2.5.10; exec >&-; exec sleep 30"),
            (
                "too-long-then-hangs",
                "head -c 300000 /dev/zero | tr '\\0' x; exec >&-; exec sleep 30",
            ),
        ] {
            let hung = engine(name, body);
            let started = Instant::now();
            let why = ask(&hung, "2.5.10", Duration::from_millis(500)).unwrap_err();
            assert!(why.contains("did not finish"), "{name}: {why}");
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{name}: killed at the limit"
            );
        }
        assert!(!tmp.path().join("check").exists(), "its folder is deleted");
        let why = ask(
            &tmp.path().join("missing"),
            "2.5.10",
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(why.contains("could not start"), "{why}");
    }

    /// After a roll-back, the old Nomo Desktop starts again when it ran before and none runs now; never when
    /// it did not run, nor when the roll-back failed. Unix only: the stand-in Nomo Desktop is a shell script
    /// that leaves a mark.
    #[cfg(unix)]
    #[test]
    fn a_roll_back_restarts_the_old_desktop_that_ran() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = TestDir::new("update-restart");
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let mark = tmp.path().join("started");
        let companion = tmp.path().join("desktop");
        std::fs::write(
            &companion,
            format!("#!/bin/sh\necho x >> '{}'\n", mark.display()),
        )
        .unwrap();
        std::fs::set_permissions(&companion, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = |desktop_ran: bool, roll_back: Option<&str>| {
            let _ = std::fs::remove_file(&mark);
            restart_old_desktop(desktop_ran, roll_back, &companion, &paths);
            // The start is detached: its mark lands within moments.
            for _ in 0..100 {
                if mark.exists() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        assert!(started(true, None));
        assert!(!started(false, None), "it did not run before");
        assert!(
            !started(true, Some("could not put back")),
            "no pair to start"
        );
    }

    #[test]
    fn sha256sums_lines_are_read_by_name() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let sums = format!(
            "{a}  nomo-windows-x86_64.exe\n{b} *nomo-desktop-windows-x86_64.exe\nzz  bad\n"
        );
        assert_eq!(listed(&sums, "nomo-windows-x86_64.exe"), Some(a.as_str()));
        assert_eq!(
            listed(&sums, "nomo-desktop-windows-x86_64.exe"),
            Some(b.as_str())
        );
        assert_eq!(listed(&sums, "bad"), None, "not a SHA-256");
        assert_eq!(listed(&sums, "nomo-darwin"), None);
    }

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    /// The plugin's `bin`: an engine and Nomo Desktop under their published names, with the `SHA256SUMS` of
    /// what was written (`sums: false`: none).
    fn plugin(
        tmp: &TestDir,
        engine: &str,
        companion: Option<&str>,
        sums: bool,
    ) -> std::path::PathBuf {
        let bin = tmp.path().join("plugin").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("nomo-windows-x86_64.exe");
        write(&exe, engine);
        let beside = bin.join(crate::setup::windows::COMPANION_PUBLISHED);
        match companion {
            Some(text) => write(&beside, text),
            None => drop(std::fs::remove_file(&beside)),
        }
        let hash = |text: &str| crate::crypto::hex(&crate::crypto::kdf::sha256(text.as_bytes()));
        let sums_file = bin.join(SUMS_FILE);
        if sums {
            let listed = format!(
                "{}  nomo-windows-x86_64.exe\n{}  {}\n",
                hash(engine),
                hash(companion.unwrap_or("")),
                crate::setup::windows::COMPANION_PUBLISHED
            );
            write(&sums_file, &listed);
        } else {
            drop(std::fs::remove_file(&sums_file));
        }
        exe
    }

    /// [`run`], taken again while it reads [`Outcome::Busy`] (a few tries): another test of this binary that
    /// forks a child at that moment holds a copy of our lock until the child execs (test-only: the real
    /// `desktop-update` is one thread). The Busy case itself is asserted with `run`.
    fn run_settled(dir: &Path, engine: &Path, mine: &str, paths: &StatePaths) -> Outcome {
        for _ in 0..50 {
            match run(dir, engine, mine, paths, true) {
                Outcome::Busy => std::thread::sleep(Duration::from_millis(20)),
                outcome => return outcome,
            }
        }
        Outcome::Busy
    }

    fn trace_lines(paths: &StatePaths) -> Vec<serde_json::Value> {
        std::fs::read_to_string(paths.session_trace())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .filter(|v: &serde_json::Value| v["event"] == ENTRY && v["result"] != "busy")
            .collect()
    }

    /// A state folder and an install folder holding the plugin's first pair under the stamp `OLD`.
    fn installed_old(tmp: &TestDir) -> (StatePaths, std::path::PathBuf) {
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let dir = tmp.path().join("Programs").join("Nomo Desktop");
        let engine = plugin(tmp, "engine old", Some("desktop old"), true);
        install::install(
            &dir,
            &engine,
            &crate::setup::windows::companion_beside(&engine).unwrap(),
        )
        .unwrap();
        write(&dir.join("build-stamp"), OLD);
        (paths, dir)
    }

    /// The hand-off: an older version's pair is replaced by the plugin's (both files, the stamp says the new
    /// build, nothing left aside), traced with both builds; a second run finds nothing to do and says so.
    /// Nothing is started (a test run).
    #[test]
    fn an_older_install_is_replaced_by_this_build_and_traced() {
        let tmp = TestDir::new("update-run");
        let (paths, dir) = installed_old(&tmp);
        let engine = plugin(&tmp, "engine new", Some("desktop new"), true);
        assert_eq!(
            run_settled(&dir, &engine, NEW, &paths),
            Outcome::Updated(DesktopStart::Skipped)
        );
        let installed = Installed::at(&dir);
        assert_eq!(
            std::fs::read_to_string(&installed.engine).unwrap(),
            "engine new"
        );
        assert_eq!(
            std::fs::read_to_string(&installed.companion).unwrap(),
            "desktop new"
        );
        assert_eq!(install::installed_build(&dir).as_deref(), Some(NEW));
        assert!(
            !dir.join(TRIED_FILE).exists(),
            "a finished install forgets its tries"
        );
        let lines = trace_lines(&paths);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["result"], "updated");
        assert_eq!(lines[0]["from"], OLD);
        assert_eq!(lines[0]["to"], NEW);
        assert_eq!(lines[0]["attempt"], 1);
        assert_eq!(lines[0]["desktop"], "skipped");

        assert_eq!(run_settled(&dir, &engine, NEW, &paths), Outcome::Kept);
        let lines = trace_lines(&paths);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[1]["result"], "kept");
    }

    /// Claude Code's hooks run `bin/nomo-hook.exe` (NOM-333), which `SHA256SUMS` does not list: checked against
    /// the engine's line, so its update installs; a launcher with other bytes is never copied.
    #[test]
    fn the_claude_code_hook_launcher_updates_too() {
        let tmp = TestDir::new("update-launcher");
        let (paths, dir) = installed_old(&tmp);
        let launcher =
            plugin(&tmp, "engine new", Some("desktop new"), true).with_file_name(HOOK_LAUNCHER);
        write(&launcher, "engine from another build");
        let Outcome::NotShipped(why) = run_settled(&dir, &launcher, NEW, &paths) else {
            panic!("a launcher SHA256SUMS does not match was installed");
        };
        assert!(why.contains("is not the file"), "{why}");
        write(&launcher, "engine new");
        assert_eq!(
            run_settled(&dir, &launcher, NEW, &paths),
            Outcome::Updated(DesktopStart::Skipped)
        );
        assert_eq!(
            std::fs::read_to_string(Installed::at(&dir).engine).unwrap(),
            "engine new"
        );
    }

    /// AV audit item 6: the installed Nomo Desktop's start deletes the renamed-aside copies of ours, never a file of
    /// the user's with the same suffix, and nothing at all while an install holds `setup.lock` (its roll-back needs
    /// them).
    #[test]
    fn the_companion_start_prunes_old_copies_only_between_installs() {
        let tmp = TestDir::new("update-start-prune");
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let dir = tmp.path().join("install");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::consts::EXE_SUFFIX;
        let old = [
            dir.join(format!("nomo{exe}.old-41-7")),
            dir.join(format!("nomo-desktop{exe}.old-41-8")),
        ];
        let theirs = [
            dir.join(format!("notes{exe}.old-41-7")),
            dir.join("report.old-draft"),
            dir.join(format!("nomo{exe}")),
        ];
        for file in old.iter().chain(&theirs) {
            write(file, "x");
        }
        let held = install_lock(&paths).unwrap();
        prune_old_copies_at_start(&paths, &dir);
        assert!(old.iter().all(|f| f.exists()), "an install is running");
        drop(held);
        prune_old_copies_at_start(&paths, &dir);
        for file in &old {
            assert!(!file.exists(), "{} is an old copy", file.display());
        }
        for file in &theirs {
            assert!(file.exists(), "{} stays", file.display());
        }
    }

    /// A newer version in the folder is never touched, nor the same version under another build stamp in a
    /// release (a developer's build installs over that one); a pair that is not what the plugin's `SHA256SUMS`
    /// lists is never copied; an engine it does not list (a developer's build) counts no try; an install that
    /// fails keeps the old pair and stamp, is retried once, and then never again for this build; another install
    /// holding the lock means this one does nothing (traced once a minute); a folder with no stamp is left alone
    /// (a half-done uninstall) unless this build's own install was cut off there.
    #[test]
    fn what_is_kept_refused_and_retried() {
        let tmp = TestDir::new("update-fail");
        let (paths, dir) = installed_old(&tmp);
        write(&dir.join("build-stamp"), "999.0.0 newer");
        let engine = plugin(&tmp, "engine mine", Some("desktop mine"), true);
        assert_eq!(run_settled(&dir, &engine, NEW, &paths), Outcome::Kept);
        assert_eq!(
            std::fs::read_to_string(Installed::at(&dir).engine).unwrap(),
            "engine old"
        );

        // The same version under another build stamp: a release keeps it (builds of one release would swap the
        // folder back and forth), a developer's build installs over it (`decide`'s `dev_build`, from
        // `DEV_BUILD`). In its own folder, so that install leaves the cases below alone.
        let same = TestDir::new("update-same-version");
        let (same_paths, same_dir) = installed_old(&same);
        write(&same_dir.join("build-stamp"), "2.5.10 0ther");
        let engine = plugin(&same, "engine mine", Some("desktop mine"), true);
        let (want, engine_after) = if crate::hook::shim_upkeep::DEV_BUILD {
            (Outcome::Updated(DesktopStart::Skipped), "engine mine")
        } else {
            (Outcome::Kept, "engine old")
        };
        assert_eq!(run_settled(&same_dir, &engine, NEW, &same_paths), want);
        assert_eq!(
            std::fs::read_to_string(Installed::at(&same_dir).engine).unwrap(),
            engine_after
        );

        // An older stamp, but the plugin's Nomo Desktop is not what its SHA256SUMS lists: never copied, the old
        // pair and stamp stay; two tries at most.
        write(&dir.join("build-stamp"), OLD);
        let engine = plugin(&tmp, "engine mine", Some("desktop mine"), true);
        write(
            &engine.with_file_name(crate::setup::windows::COMPANION_PUBLISHED),
            "desktop from an older pull",
        );
        let Outcome::Failed(why) = run_settled(&dir, &engine, NEW, &paths) else {
            panic!("a pair SHA256SUMS does not list was installed");
        };
        assert!(why.contains("is not the file SHA256SUMS lists"), "{why}");
        // An engine SHA256SUMS does not list, or no SHA256SUMS: not a build the release shipped. Nothing
        // copied, and no try counted.
        for sums in [false, true] {
            let engine = plugin(&tmp, "engine mine", Some("desktop mine"), sums);
            if sums {
                write(&engine, "engine from tools/dev-bin.sh");
            }
            let Outcome::NotShipped(why) = run_settled(&dir, &engine, NEW, &paths) else {
                panic!("an engine SHA256SUMS does not list was installed");
            };
            let want = if sums {
                "nomo-windows-x86_64.exe is not the file"
            } else {
                "no readable SHA256SUMS"
            };
            assert!(why.contains(want), "{why}");
            assert_eq!(attempts(&dir, NEW), 1, "no try counted");
        }
        let engine = plugin(&tmp, "engine mine", None, true);
        let Outcome::Failed(_) = run_settled(&dir, &engine, NEW, &paths) else {
            panic!("an install without Nomo Desktop beside the engine");
        };
        assert_eq!(attempts(&dir, NEW), MAX_ATTEMPTS);
        assert_eq!(
            std::fs::read_to_string(Installed::at(&dir).engine).unwrap(),
            "engine old"
        );
        assert_eq!(install::installed_build(&dir).as_deref(), Some(OLD));
        let engine = plugin(&tmp, "engine mine", Some("desktop mine"), true);
        assert_eq!(
            run_settled(&dir, &engine, NEW, &paths),
            Outcome::Kept,
            "never a third try"
        );
        let lines = trace_lines(&paths);
        let failed: Vec<_> = lines.iter().filter(|l| l["result"] == "failed").collect();
        assert_eq!(failed.len(), 2, "{lines:?}");
        assert_eq!(failed[1]["attempt"], 2);
        let not_shipped = lines
            .iter()
            .filter(|l| l["result"] == "kept" && l["why"].is_string());
        assert_eq!(not_shipped.count(), 2, "{lines:?}");

        // Another build of the plugin gets its own tries; setup holding the lock means it does nothing, and
        // many hooks finding it busy write one line, not one each.
        let other = "2.5.11 cccc";
        let held = install_lock(&paths).unwrap();
        for _ in 0..3 {
            assert_eq!(
                run(&dir, &engine, other, &paths, true),
                Outcome::Busy,
                "setup holds the lock"
            );
        }
        drop(held);
        let busy = std::fs::read_to_string(paths.session_trace()).unwrap();
        assert_eq!(busy.matches(r#""result":"busy""#).count(), 1, "{busy}");

        // No stamp and no try of this build: an uninstall that stopped half way. Never undone.
        std::fs::remove_file(dir.join("build-stamp")).unwrap();
        assert_eq!(run_settled(&dir, &engine, other, &paths), Outcome::Kept);
        assert_eq!(
            std::fs::read_to_string(Installed::at(&dir).engine).unwrap(),
            "engine old"
        );

        // This build's own install cut off half way (no stamp, its try recorded): taken up again and finished.
        write(&dir.join(TRIED_FILE), &format!("{other} 1"));
        assert_eq!(
            run_settled(&dir, &engine, other, &paths),
            Outcome::Updated(DesktopStart::Skipped)
        );
        assert_eq!(install::installed_build(&dir).as_deref(), Some(other));
    }
}
