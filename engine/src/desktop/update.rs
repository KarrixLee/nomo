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
/// - no stamp: an install that did not finish. Only this build's own unfinished try is taken up again (its
///   retry); any other build keeps it, because the folder may hold a newer engine than ours;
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
    /// Started on the new copy (a running older one handed over to it).
    Started,
    /// Started, but no Nomo Desktop held its lock within ~5 s.
    NotUp,
    /// Not started: none ran, and start at sign-in does not say it should run (off, opted out, unpaired).
    NotWanted,
    /// Not started: this process runs elevated, where Nomo Desktop would too.
    Elevated,
    /// Not started: a test run (`NOMO_SKIP_WATCHDOG=1`).
    Skipped,
    /// The start failed.
    Failed,
}

impl DesktopStart {
    pub fn as_str(self) -> &'static str {
        match self {
            DesktopStart::Started => "started",
            DesktopStart::NotUp => "not-up",
            DesktopStart::NotWanted => "not-wanted",
            DesktopStart::Elevated => "elevated",
            DesktopStart::Skipped => "skipped",
            DesktopStart::Failed => "start-failed",
        }
    }
}

/// THE REUSABLE STEP (the downloading self-updater calls it too): install `engine` and `companion` into `dir`
/// (`install::install_checked`: a running file is renamed aside, each copy checked when a hash is given), then
/// move what runs onto the new copy:
/// - the helper: an older one is replaced by one started from the new `nomo.exe` (the hook's own rule,
///   `ownership::ensure_helper_with`), so no helper is left running from a plugin folder;
/// - Nomo Desktop: started from the new copy, where a running older one hands over to it
///   (`claim_companion`), only when one was running or start at sign-in says it should run (on, and paired).
///   Its path never changes, so the sign-in entry and the user's Task Manager switch stay as they are, and the
///   new one's first login-item sync finds nothing to do (#116's rules hold as at any start). A GUI program
///   started with no window: nothing flashes.
///
/// The caller holds [`install_lock`]. `skip_start`: a test run, nothing is started.
///
/// # Errors
///
/// The install's error; the folder then keeps a working pair and nothing was started or stopped.
pub fn apply(
    dir: &Path,
    engine: Source<'_>,
    companion: Source<'_>,
    paths: &StatePaths,
    skip_start: bool,
) -> io::Result<(Installed, DesktopStart)> {
    let desktop_ran = super::companion_alive(paths);
    let installed = install::install_checked(dir, engine, companion)?;
    if skip_start {
        return Ok((installed, DesktopStart::Skipped));
    }
    // The helper first, in the environment of the hook that asked: a Nomo Desktop keeps a same-build helper
    // whoever started it, so the one it starts next keeps this one instead of starting a second.
    ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
        // Raced or refused: Nomo Desktop (or the next hook) starts one.
        let _ = ownership::spawn_detached(&installed.engine, &["cc-watchdog"]);
    });
    let desktop = if !desktop_ran && !wants_desktop(paths) {
        DesktopStart::NotWanted
    } else if install::starts_elevated(&crate::base::paths::process_env) {
        DesktopStart::Elevated
    } else {
        match install::start_companion_checked(&installed.companion, paths) {
            Ok(true) => DesktopStart::Started,
            Ok(false) => DesktopStart::NotUp,
            Err(_) => DesktopStart::Failed,
        }
    };
    Ok((installed, desktop))
}

/// None ran: should one? Only while paired and start at sign-in is on (never over the user's "off", Nomo's
/// opt-out, or an item the OS turned off).
fn wants_desktop(paths: &StatePaths) -> bool {
    crate::base::config::load_config(paths).is_some()
        && super::login_item::report(paths) == super::login_item::Report::On
}

/// `setup.lock` in the state folder, the lock `nomo setup` and `uninstall` hold while they change the install
/// folder (`setup/checkout.rs`), taken at once or not at all: one install folder changer at a time. `None`:
/// another holds it (it starts what runs itself), or it cannot be locked.
pub fn install_lock(paths: &StatePaths) -> Option<std::fs::File> {
    let lock = ownership::open_lock_file(&paths.root().join("setup.lock"), true).ok()?;
    lock.try_lock().ok().map(|()| lock)
}

/// How a `desktop-update` run ended, for its trace line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Installed; what happened to Nomo Desktop.
    Updated(DesktopStart),
    /// Another install runs (or the lock failed): nothing done, that one starts what runs.
    Busy,
    /// Under the lock the folder no longer needs this build (another install finished first, or a newer build).
    Kept,
    /// The install failed: the old pair stays, and the helper was started from this build's own file, as
    /// before this feature.
    Failed(io::ErrorKind),
}

/// `nomo desktop-update` with its facts passed in: `engine` is this build's own file (the plugin's), whose
/// Nomo Desktop is beside it. Re-decides under [`install_lock`], counts the try in [`TRIED_FILE`] BEFORE the
/// copy (a try cut off half way counts too), [`apply`]s, and traces one `desktop-update` line with the builds.
pub fn run(dir: &Path, engine: &Path, paths: &StatePaths, skip_start: bool) -> Outcome {
    let mine = install::this_build();
    // Nothing to do (several hooks started one each, and another finished first): the lock is never touched.
    if !due(dir, install::installed_build(dir).as_deref()) {
        return Outcome::Kept;
    }
    let Some(_lock) = install_lock(paths) else {
        return Outcome::Busy;
    };
    let from = install::installed_build(dir);
    let tried = attempts(dir, &mine);
    if decide(&mine, from.as_deref(), tried) != Decision::Replace {
        return Outcome::Kept;
    }
    let tried_file = dir.join(TRIED_FILE);
    // Unwritable: then nothing can be installed there either, and the install below fails the same way.
    let _ = fsx::atomic_write(
        &tried_file,
        format!("{mine} {}", tried + 1).as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    );
    let applied = crate::setup::windows::companion_beside(engine)
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        .and_then(|companion| {
            apply(
                dir,
                Source::unchecked(engine),
                Source::unchecked(&companion),
                paths,
                skip_start,
            )
        });
    let outcome = match applied {
        Ok((_, desktop)) => {
            fsx::remove_if_present(&tried_file);
            Outcome::Updated(desktop)
        }
        Err(e) => {
            // What the hook would have done without this feature: the helper from this build's own file.
            if !skip_start {
                ownership::ensure_helper_with(&paths.watchdog_pid(), false, false, &mut || {
                    let _ = ownership::spawn_detached(engine, &["cc-watchdog"]);
                });
            }
            Outcome::Failed(e.kind())
        }
    };
    trace(paths, from.as_deref(), &mine, outcome, tried + 1);
    outcome
}

/// `{event:"desktop-update",result,from,to,attempt,desktop?,why?}`: one line per install tried.
fn trace(paths: &StatePaths, from: Option<&str>, to: &str, outcome: Outcome, attempt: u32) {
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
        why: Option<String>,
    }
    let (result, desktop, why) = match outcome {
        Outcome::Updated(desktop) => ("updated", Some(desktop.as_str()), None),
        Outcome::Failed(kind) => ("failed", None, Some(kind.to_string())),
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
                Outcome::Failed(io::ErrorKind::NotFound)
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
