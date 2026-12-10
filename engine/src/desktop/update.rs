//! Nomo Desktop follows the plugin (Windows, owner 2026-12-10): when a NEWER engine build runs on a computer
//! whose install folder (`desktop::install`) holds an older one, the folder is brought up to this build, and
//! the helper and Nomo Desktop move onto the new files. No "run setup again" step.
//!
//! Who: a hook (or command) of the newer build, at the one moment it would start a helper anyway
//! (`ownership::helper_program`, which already reads the folder's build stamp). It never copies anything
//! itself: a hook's whole budget is a few ms (~180 ms on Windows), and two ~10 MB copies plus an antivirus scan
//! are not. It starts `nomo desktop-update` instead of the helper, detached as the helper would be, and that
//! process installs and then starts the helper from the new copy. One process, no wait, no polling: the hook
//! pays exactly the spawn it was going to pay.
//!
//! Never downgrades ([`decide`]): only a strictly newer version, or the same version built from other sources,
//! replaces the folder's build. Two plugins at different versions on one computer (Claude Code's cache and
//! `~/.nomo`) settle on the newer one: the older one never replaces it, so nothing goes back and forth.
//!
//! Fails quietly: a failed copy leaves the old pair working (`install::install_checked` puts a file back), is
//! traced (`desktop-update`), and this build tries at most [`MAX_ATTEMPTS`] times in all (`update-tried`, beside
//! the stamp), never in a loop. `nomo setup` still installs any build by hand.
//!
//! macOS and Linux need none of this: there is no install folder. A helper runs from the plugin's own file,
//! which Unix can replace while it runs, and a hook of a newer build replaces an older helper; the Mac's Nomo
//! Desktop is the app bundle, which keeps a newer helper and updates with the app.

use std::io;
use std::path::Path;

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

/// What a build does about the install folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The folder holds this very build.
    Current,
    /// Leave it: a newer build, one we cannot read, or this build gave up on it.
    Keep,
    /// Install this build over it.
    Replace,
}

/// THE RULE, pure. `mine`: this build's `<version> <build stamp>`. `installed`: the folder's stamp (`None`:
/// missing or unreadable). `attempts`: how often THIS build already tried ([`TRIED_FILE`]).
///
/// - the same stamp: [`Decision::Current`];
/// - this build tried [`MAX_ATTEMPTS`] times: keep;
/// - no stamp: an install that is running or was cut off (a failed one puts the old stamp back). An unknown
///   version is never ordered (`version_outranks` is never asked with `None`): only this build's own try, which
///   it began against a stamp it outranked, is taken up again (its retry, or the run in progress, which a
///   second updater finds busy); any other build keeps it;
/// - a stamp: replace only a strictly older version ([`version_outranks`], fail-safe on what it cannot read), or
///   the same version with another build stamp ([`build_differs`]). An older build never replaces a newer one.
pub fn decide(mine: &str, installed: Option<&str>, attempts: u32) -> Decision {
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
    let rebuilt = my_version == version && build_differs(build, my_build);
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

/// How often this build (`mine`) already tried to install itself into `dir`: [`TRIED_FILE`] when it names
/// this build, else 0.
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
    decide(&mine, stamp, attempts(dir, &mine)) == Decision::Replace
}

/// What happened to Nomo Desktop after an install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopStart {
    /// Started on the new copy, and it holds the slot (a running older one handed over to it).
    Started,
    /// Not started: none ran, and start at sign-in does not say it should run (off, opted out, unpaired). The
    /// helper was started from the new copy instead.
    NotWanted,
    /// Not started: this process runs elevated, where Nomo Desktop would too. The helper was started instead.
    Elevated,
    /// Not started: a test run (`NOMO_SKIP_WATCHDOG=1`).
    Skipped,
}

impl DesktopStart {
    pub fn as_str(self) -> &'static str {
        match self {
            DesktopStart::Started => "started",
            DesktopStart::NotWanted => "not-wanted",
            DesktopStart::Elevated => "elevated",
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

/// Why [`apply`] did not install.
#[derive(Debug)]
pub enum ApplyError {
    /// The copy, a check or a rename failed: the old pair and its stamp are back.
    Install(io::Error),
    /// The new Nomo Desktop did not hold the slot within ~5 s (or could not be started): it was stopped and
    /// the old pair and its stamp put back. The caller records the build as bad.
    DesktopNotUp,
}

impl ApplyError {
    pub fn as_str(&self) -> String {
        match self {
            ApplyError::Install(e) => e.kind().to_string(),
            ApplyError::DesktopNotUp => "desktop-not-up".to_owned(),
        }
    }
}

/// `setup.lock` held: [`apply`] runs only under it.
#[derive(Debug)]
pub struct InstallLock {
    _file: std::fs::File,
}

/// THE REUSABLE STEP (the downloading self-updater calls it too). Under `setup.lock` (`_lock`), install
/// `engine` and `companion` into `dir`, each copy checked against its SHA-256 inside the folder
/// (`install::install_staged`; a running file is renamed aside), with `stamp` (`<version> <build stamp>` of
/// the build BEING INSTALLED, which is not the running build when an old engine installs a downloaded one),
/// then move what runs onto the new copy:
/// - Nomo Desktop, when one was running or start at sign-in says it should run (on, and paired): started from
///   the new copy, where a running older one hands over to it (`claim_companion`). THE HEALTH CHECK: unless the
///   new one holds the slot within ~5 s, it is stopped and the old pair and stamp go back
///   ([`ApplyError::DesktopNotUp`]). Its path never changes, so the sign-in entry and the user's Task Manager
///   switch stay as they are, and its first login-item sync finds nothing to do (#116's rules hold as at any
///   start). A GUI program started with no window: nothing flashes. It starts the helper itself.
/// - Otherwise the helper: an older one is replaced by one started from the new `nomo.exe` (the hook's own rule,
///   `ownership::ensure_helper_with`), so no helper is left running from a plugin folder.
///
/// `skip_start`: a test run, nothing is started.
///
/// # Errors
///
/// [`ApplyError`]; the folder then holds its old pair under its old stamp.
pub fn apply(
    _lock: &InstallLock,
    dir: &Path,
    engine: Checked<'_>,
    companion: Checked<'_>,
    stamp: &str,
    paths: &StatePaths,
    skip_start: bool,
) -> Result<(Installed, DesktopStart), ApplyError> {
    let desktop_ran = super::companion_alive(paths);
    let mut staged = install::install_staged(dir, engine.source(), companion.source(), stamp)
        .map_err(ApplyError::Install)?;
    if skip_start {
        return Ok((staged.commit(), DesktopStart::Skipped));
    }
    let desktop = if !desktop_ran && !wants_desktop(paths) {
        DesktopStart::NotWanted
    } else if install::starts_elevated(&crate::base::paths::process_env) {
        DesktopStart::Elevated
    } else if start_desktop_checked(&staged.installed.companion, stamp, paths) {
        DesktopStart::Started
    } else {
        // Best-effort: what could not be put back, the next install (or `nomo setup`) replaces.
        let rolled_back = staged.roll_back().is_ok();
        // The old one may have quit already, asked by the new one before it was stopped: start it again on
        // the old pair, so the computer is not left without a Nomo Desktop.
        if rolled_back && desktop_ran && !super::companion_alive(paths) {
            let _ = install::start_companion(&staged.installed.companion);
        }
        return Err(ApplyError::DesktopNotUp);
    };
    let installed = staged.commit();
    if desktop != DesktopStart::Started {
        ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
            // Raced or refused: the next hook starts one.
            let _ = ownership::spawn_detached(&installed.engine, &["cc-watchdog"]);
        });
    }
    Ok((installed, desktop))
}

/// Start the companion and wait (up to ~5 s, `install::START_TRIES`) until a live Nomo Desktop of `stamp` holds
/// the slot: the one just started (its pidfile names it), or one of that build already running (the one just
/// started then exits at once). An older one still handing over does not count. When none does, the one started
/// is stopped (in-process, no `taskkill`), so nothing runs the files about to be put back.
fn start_desktop_checked(companion: &Path, stamp: &str, paths: &StatePaths) -> bool {
    let Ok(mut child) = ownership::spawn_detached(companion, &[]) else {
        return false;
    };
    let pid = child.id();
    let up = super::within(install::START_TRIES, || {
        super::companion_alive(paths)
            && ownership::read_pidfile(&paths.companion_pid()).is_some_and(|h| {
                h.pid.0 == pid
                    || h.version
                        .as_deref()
                        .zip(h.build.as_deref())
                        .is_some_and(|(v, b)| stamp.split_once(' ') == Some((v, b)))
            })
    });
    if !up {
        let _ = child.kill();
        let _ = child.wait();
    }
    up
}

/// None ran: should one? Only while paired and start at sign-in is on (never over the user's "off", Nomo's
/// opt-out, or an item the OS turned off).
fn wants_desktop(paths: &StatePaths) -> bool {
    crate::base::config::load_config(paths).is_some()
        && super::login_item::report(paths) == super::login_item::Report::On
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

/// How a `desktop-update` run ended, for its trace line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Installed; what happened to Nomo Desktop.
    Updated(DesktopStart),
    /// Another install runs: nothing done, that one starts what runs.
    Busy,
    /// The folder does not need this build (another install finished first, or a newer build).
    Kept,
    /// Not installed (why, for the trace): the old pair stays, and the helper was started from this build's
    /// own file, as before this feature.
    Failed(String),
}

/// SHA-256 (hex) of `file`, read whole: the two ~10 MB programs, once per update.
fn sha256_of(file: &Path) -> io::Result<String> {
    Ok(crate::crypto::hex(&crate::crypto::kdf::sha256(
        &std::fs::read(file)?,
    )))
}

/// `nomo desktop-update` with its facts passed in: `engine` is this build's own file (the plugin's), whose
/// Nomo Desktop is beside it. Re-decides under [`install_lock`], counts the try in [`TRIED_FILE`] BEFORE the
/// copy (a try cut off half way counts too), hashes both files (each copy is checked against what was read
/// here, so a file swapped while it is copied is refused), [`apply`]s with this build's stamp, and traces one
/// `desktop-update` line with the builds. A new Nomo Desktop that did not come up marks this build as done
/// trying: it is never tried again.
pub fn run(dir: &Path, engine: &Path, paths: &StatePaths, skip_start: bool) -> Outcome {
    let mine = install::this_build();
    // Nothing to do (several hooks started one each, and another finished first): the lock is never touched.
    if !due(dir, install::installed_build(dir).as_deref()) {
        return Outcome::Kept;
    }
    let lock = match install_lock(paths) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Outcome::Busy,
        Err(e) => {
            // The hook asked for a helper and nobody else will start one.
            start_own_helper(engine, paths, skip_start);
            let outcome = Outcome::Failed(format!("lock: {}", e.kind()));
            trace(
                paths,
                install::installed_build(dir).as_deref(),
                &mine,
                &outcome,
                0,
            );
            return outcome;
        }
    };
    let from = install::installed_build(dir);
    let tried = attempts(dir, &mine);
    if decide(&mine, from.as_deref(), tried) != Decision::Replace {
        return Outcome::Kept;
    }
    let tried_file = dir.join(TRIED_FILE);
    let mark = |n: u32| {
        // Unwritable: then nothing can be installed there either, and the install fails the same way.
        let _ = fsx::atomic_write(
            &tried_file,
            format!("{mine} {n}").as_bytes(),
            Some(fsx::MODE_OWNER_ONLY),
        );
    };
    mark(tried + 1);
    let applied = match crate::setup::windows::companion_beside(engine) {
        None => Err(ApplyError::Install(io::ErrorKind::NotFound.into())),
        Some(companion) => match (sha256_of(engine), sha256_of(&companion)) {
            (Ok(engine_sha), Ok(companion_sha)) => apply(
                &lock,
                dir,
                Checked {
                    path: engine,
                    sha256: &engine_sha,
                },
                Checked {
                    path: &companion,
                    sha256: &companion_sha,
                },
                &mine,
                paths,
                skip_start,
            ),
            (Err(e), _) | (_, Err(e)) => Err(ApplyError::Install(e)),
        },
    };
    let outcome = match applied {
        Ok((_, desktop)) => {
            fsx::remove_if_present(&tried_file);
            Outcome::Updated(desktop)
        }
        Err(e) => {
            if matches!(e, ApplyError::DesktopNotUp) {
                mark(MAX_ATTEMPTS);
            }
            start_own_helper(engine, paths, skip_start);
            Outcome::Failed(e.as_str())
        }
    };
    drop(lock);
    trace(paths, from.as_deref(), &mine, &outcome, tried + 1);
    outcome
}

/// What the hook would have done without this feature: the helper from this build's own file.
fn start_own_helper(engine: &Path, paths: &StatePaths, skip_start: bool) {
    if !skip_start {
        ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
            let _ = ownership::spawn_detached(engine, &["cc-watchdog"]);
        });
    }
}

/// `{event:"desktop-update",result,from,to,attempt,desktop?,why?}`: one line per install tried.
fn trace(paths: &StatePaths, from: Option<&str>, to: &str, outcome: &Outcome, attempt: u32) {
    #[derive(Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'static str,
        from: Option<&'a str>,
        to: &'a str,
        attempt: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        desktop: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<&'a str>,
    }
    let (result, desktop, why) = match outcome {
        Outcome::Updated(desktop) => ("updated", Some(desktop.as_str()), None),
        Outcome::Failed(why) => ("failed", None, Some(why.as_str())),
        Outcome::Busy | Outcome::Kept => return,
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
            run(&dir, &engine, &paths, seams.skip_helper);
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

    #[test]
    fn the_decision_table() {
        use Decision::{Current, Keep, Replace};
        for (mine, installed, attempts, want, why) in [
            (
                NEW,
                Some(OLD),
                0,
                Replace,
                "a newer version replaces an older one",
            ),
            (
                OLD,
                Some(NEW),
                0,
                Keep,
                "never an older version over a newer one",
            ),
            (NEW, Some(NEW), 0, Current, "the same build: nothing to do"),
            (
                NEW,
                Some(NEW),
                5,
                Current,
                "the same build, whatever was tried",
            ),
            (
                "2.5.10 cccc",
                Some(NEW),
                0,
                Replace,
                "the same version, other sources",
            ),
            (
                "2.5.10",
                Some(NEW),
                0,
                Keep,
                "no build stamp of ours: not a different build",
            ),
            (
                "2.10.0 x",
                Some("2.9.0 y"),
                0,
                Replace,
                "numeric, not text: 2.10 beats 2.9",
            ),
            (
                NEW,
                Some("garbage"),
                0,
                Keep,
                "a stamp we cannot read: keep",
            ),
            (
                "0.0.0-dev x",
                Some(OLD),
                0,
                Keep,
                "a developer build never replaces a release",
            ),
            (
                NEW,
                None,
                0,
                Keep,
                "no stamp, another build's cut-off install: keep",
            ),
            (
                NEW,
                None,
                1,
                Replace,
                "no stamp after our own failed try: the retry",
            ),
            (NEW, Some(OLD), 1, Replace, "one failed try: one retry"),
            (
                NEW,
                Some(OLD),
                MAX_ATTEMPTS,
                Keep,
                "tried enough: never a loop",
            ),
            (
                NEW,
                None,
                MAX_ATTEMPTS,
                Keep,
                "tried enough, no stamp: keep",
            ),
        ] {
            assert_eq!(decide(mine, installed, attempts), want, "{why}");
        }
    }

    /// Two plugins at different versions on one computer (Claude Code's cache and `~/.nomo`), their hooks taking
    /// turns in every order: the folder changes once, to the newer build, and stays there.
    #[test]
    fn two_plugin_versions_never_ping_pong() {
        for order in [[OLD, NEW], [NEW, OLD]] {
            let mut installed = Some(OLD);
            let mut changes = 0;
            for _ in 0..10 {
                for mine in order {
                    if decide(mine, installed, 0) == Decision::Replace {
                        installed = Some(mine);
                        changes += 1;
                    }
                }
            }
            assert_eq!((installed, changes), (Some(NEW), 1), "{order:?}");
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    /// The plugin's `bin`: this build's engine and Nomo Desktop under their published names.
    fn plugin(tmp: &TestDir, engine: &str, companion: Option<&str>) -> std::path::PathBuf {
        let bin = tmp.path().join("plugin").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("nomo-windows-x86_64.exe");
        write(&exe, engine);
        let beside = bin.join(crate::setup::windows::COMPANION_PUBLISHED);
        match companion {
            Some(text) => write(&beside, text),
            None => drop(std::fs::remove_file(&beside)),
        }
        exe
    }

    /// [`run`], taken again while it reads [`Outcome::Busy`] (a few tries): another test of this binary that
    /// forks a child at that moment holds a copy of our lock until the child execs (test-only: the real
    /// `desktop-update` is one thread). The Busy case itself is asserted with `run`.
    fn run_settled(dir: &Path, engine: &Path, paths: &StatePaths) -> Outcome {
        for _ in 0..50 {
            match run(dir, engine, paths, true) {
                Outcome::Busy => std::thread::sleep(std::time::Duration::from_millis(20)),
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
            .filter(|v: &serde_json::Value| v["event"] == ENTRY)
            .collect()
    }

    /// The hand-off: the installed pair of another build is replaced by the plugin's (both files, the stamp says
    /// this build, nothing left aside), traced with both builds; a second run finds nothing to do. Nothing is
    /// started (a test run).
    #[test]
    fn an_older_install_is_replaced_by_this_build_and_traced() {
        let tmp = TestDir::new("update-run");
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let dir = tmp.path().join("Programs").join("Nomo Desktop");
        let engine = plugin(&tmp, "engine old", Some("desktop old"));
        install::install(
            &dir,
            &engine,
            &crate::setup::windows::companion_beside(&engine).unwrap(),
        )
        .unwrap();
        // Another build of this version installed it.
        let mine = install::this_build();
        let (version, _) = split(&mine);
        let other = format!("{version} 0ther");
        write(&dir.join("build-stamp"), &other);
        assert!(due(&dir, Some(&other)));

        let engine = plugin(&tmp, "engine new", Some("desktop new"));
        let outcome = run_settled(&dir, &engine, &paths);
        assert_eq!(outcome, Outcome::Updated(DesktopStart::Skipped));
        let installed = Installed::at(&dir);
        assert_eq!(
            std::fs::read_to_string(&installed.engine).unwrap(),
            "engine new"
        );
        assert_eq!(
            std::fs::read_to_string(&installed.companion).unwrap(),
            "desktop new"
        );
        assert!(install::is_this_build(&dir));
        assert!(
            !dir.join(TRIED_FILE).exists(),
            "a finished install forgets its tries"
        );
        let lines = trace_lines(&paths);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["result"], "updated");
        assert_eq!(lines[0]["from"], other.as_str());
        assert_eq!(lines[0]["to"], mine.as_str());
        assert_eq!(lines[0]["desktop"], "skipped");

        assert!(!due(&dir, install::installed_build(&dir).as_deref()));
        assert_eq!(run_settled(&dir, &engine, &paths), Outcome::Kept);
        assert_eq!(
            trace_lines(&paths).len(),
            1,
            "nothing to do, nothing traced"
        );
    }

    /// A newer build in the folder is never touched; an install that fails keeps the old pair, is retried once,
    /// and then never again for this build; another install holding the lock means this one does nothing.
    #[test]
    fn a_newer_install_is_kept_and_a_failing_one_is_tried_twice_at_most() {
        let tmp = TestDir::new("update-fail");
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let dir = tmp.path().join("Nomo Desktop");
        let engine = plugin(&tmp, "engine installed", Some("desktop installed"));
        install::install(
            &dir,
            &engine,
            &crate::setup::windows::companion_beside(&engine).unwrap(),
        )
        .unwrap();

        write(&dir.join("build-stamp"), "999.0.0 newer");
        let engine = plugin(&tmp, "engine mine", None);
        assert!(!due(&dir, Some("999.0.0 newer")));
        assert_eq!(run_settled(&dir, &engine, &paths), Outcome::Kept);

        // Another build of this version, but no Nomo Desktop beside this engine: the install fails, the pair stays.
        let mine = install::this_build();
        let other = format!("{} 0ther", split(&mine).0);
        write(&dir.join("build-stamp"), &other);
        for attempt in 1..=MAX_ATTEMPTS {
            assert!(
                due(&dir, install::installed_build(&dir).as_deref()),
                "try {attempt}"
            );
            assert_eq!(
                run_settled(&dir, &engine, &paths),
                Outcome::Failed(io::ErrorKind::NotFound.to_string())
            );
            assert_eq!(
                std::fs::read_to_string(Installed::at(&dir).engine).unwrap(),
                "engine installed"
            );
            assert_eq!(attempts(&dir, &mine), attempt);
        }
        assert!(
            !due(&dir, install::installed_build(&dir).as_deref()),
            "never a third try"
        );
        assert_eq!(run_settled(&dir, &engine, &paths), Outcome::Kept);
        let lines = trace_lines(&paths);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[1]["result"], "failed");
        assert_eq!(lines[1]["attempt"], 2);

        // A newer build of the plugin gets its own tries.
        write(&dir.join(TRIED_FILE), "0.0.1 x 2");
        assert!(due(&dir, Some(&other)));
        let _held = install_lock(&paths).unwrap();
        assert_eq!(
            run(&dir, &engine, &paths, true),
            Outcome::Busy,
            "setup holds the lock"
        );
    }
}
