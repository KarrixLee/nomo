//! `nomo setup` on Windows (NOM-331). Claude Code's and OpenCode's legs run as on macOS and Linux (NOM-333,
//! NOM-334: `flow.rs`'s `windows_flow`); the other agents get one line here ([`agent_line`]). Setup puts Nomo (the engine and Nomo Desktop) into the
//! install folder, starts Nomo Desktop, which keeps the helper running while paired and adds the sign-in entry
//! (NOM-328), and pairs. The helper then sends usage limits (Antigravity's through `agy`) and the activity
//! summary. `uninstall` takes Nomo out again: Nomo Desktop and the helper stopped (asked first, as everywhere on
//! Windows), the sign-in entry and the install folder removed. The flow itself is `flow.rs`'s `windows_flow`;
//! this file holds its Windows facts.
//!
//! WHAT IS INSTALLED IS WHAT WAS CHECKED: the npx bootstrap verified both files against the SHA256SUMS in its
//! package and passes those hashes on (`NOMO_AI_SHA256`); each copy is checked again inside the install folder
//! before it is renamed in (`install::install_checked`), so a file put beside the engine after the check, or
//! any file that merely has Nomo Desktop's name, is refused. Without the hashes only a developer's build installs.
//!
//! NO SHELL, EVER: nothing here or in the bootstrap starts `powershell.exe` or `cmd.exe` (downloads, copies,
//! the companion's start, the pairing page). Field finding on the owner's PC: Bitdefender's behaviour engine
//! flagged `nomo.exe` as malware when it ran at the end of `powershell -EncodedCommand → cmd.exe`, while the
//! same file started directly ran fine. Programs are started by their absolute path, work is done in-process.
//!
//! Compiled on every system so the flow and its tests build everywhere; the install folder is Windows' alone.

use std::path::{Path, PathBuf};

use super::agents::AgentId;
use super::ctx::Ctx;
use crate::base::fsx::retry_while_in_use;
use crate::desktop::{ids, install};

/// Nomo Desktop as the release publishes it (`plugin/bin/`, SHA256SUMS) and the npx bootstrap saves it,
/// beside the engine.
pub const COMPANION_PUBLISHED: &str = "nomo-desktop-windows-x86_64.exe";

/// What the row of an agent that is not set up on Windows ([`AgentId::on_windows`]) says there.
pub const fn agent_line(agent: AgentId) -> &'static str {
    match agent {
        // The usage collector runs `agy usage --json` (usage/antigravity.rs): nothing to install for it.
        AgentId::Antigravity => {
            "usage limits only (through agy); its sessions are not on Windows yet"
        }
        _ => "not on Windows yet",
    }
}

/// Nomo Desktop beside the running engine `engine`: the published name (the bootstrap's cache, a release
/// checkout's `plugin/bin`), else the build's own (`nomo-desktop.exe` in a developer's `target\release`).
pub fn companion_beside(engine: &Path) -> Option<PathBuf> {
    let dir = engine.parent()?;
    let built = format!("{}{}", ids::BINARY_NAME, std::env::consts::EXE_SUFFIX);
    [COMPANION_PUBLISHED, built.as_str()]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
}

/// The install folder (NOM-328's `desktop::install`): `%LOCALAPPDATA%\Programs\Nomo Desktop`, or why there is
/// none (`then`: what that means for this step). Never asked off Windows, where `windows_flow` does not run.
fn install_dir(then: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let dir = crate::desktop::install::windows_install_dir(&crate::base::paths::process_env);
    #[cfg(not(windows))]
    let dir = None;
    dir.ok_or_else(|| {
        match crate::base::paths::process_env("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            None => format!("LOCALAPPDATA is not set, so {then}."),
            Some(v) => format!("LOCALAPPDATA is not a full path ({v}), so {then}."),
        }
    })
}

/// What `uninstall` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Taken out; the reason, when the sign-in entry was left alone ([`SIGN_IN_LEFT`]).
    Removed(Option<&'static str>),
    /// No install folder (a sign-in entry left behind is still removed).
    NothingThere,
}

/// Why a test run's `uninstall` left the sign-in entry alone: its `--json` reason.
pub const SIGN_IN_LEFT: &str = "sign-in entry left alone: NOMO_SKIP_WATCHDOG=1";

/// The refusals when a stop did not take. Windows has no tray icon to quit from: Task Manager is the way out.
#[cfg(any(windows, test))]
const COMPANION_RUNNING: &str =
    "Nomo Desktop is still running; end nomo-desktop.exe in Task Manager (Details) and try again.";
#[cfg(any(windows, test))]
const HELPER_RUNNING: &str = "the helper is still running; end it in Task Manager and try again.";

/// The install's line once Nomo Desktop runs. "Starts again when you sign in" only while that is true. Off after
/// Nomo added it (the user's Task Manager switch, a value something else deleted, a write that was refused): it
/// never says who turned it off, only where to switch it on.
fn started_message(start_at_sign_in: crate::desktop::login_item::Report) -> &'static str {
    use crate::desktop::login_item::Report;
    match start_at_sign_in {
        Report::TurnedOffInOs => {
            "  Nomo Desktop started: it keeps Nomo running while this computer is paired. Starting at sign-in is\n  \
             off. To turn it on, switch Nomo Desktop on in Task Manager > Startup apps."
        }
        Report::OptedOut => {
            "  Nomo Desktop started: it keeps Nomo running while this computer is paired. Starting at sign-in is\n  \
             off, because you turned it off in Nomo Desktop."
        }
        Report::On | Report::NeedsApproval | Report::Unknown => {
            "  Nomo Desktop started: it keeps Nomo running while this computer is paired, and starts\n  \
             again when you sign in to Windows."
        }
    }
}

/// What follows "Nomo — not installed: " in an Administrator terminal: the way out first, the override for an
/// account that is always elevated on its own line.
pub fn elevated_refusal(runner: &str) -> String {
    format!(
        "this terminal runs as Administrator. Open a terminal the normal way (not \"Run as administrator\") and run \
         `{runner}` again.\n  If this account always runs as administrator, set {}=1 and run it again.",
        crate::desktop::install::ALLOW_ELEVATED_VAR
    )
}

/// The installed engine, which runs `nomo setup pair|status|reset|unpair` on Windows; `None` before setup.
pub fn installed_engine() -> Option<PathBuf> {
    #[cfg(windows)]
    return crate::desktop::install::installed(&crate::base::paths::process_env).map(|i| i.engine);
    #[cfg(not(windows))]
    None
}

/// The variable the npx bootstrap passes the two hashes in: `<engine sha256> <Nomo Desktop sha256>`.
pub const HASHES_VAR: &str = "NOMO_AI_SHA256";

/// What the npx bootstrap checked its two downloads against: `Ok(None)` when it said nothing (an older bootstrap,
/// a developer running the engine by hand).
///
/// # Errors
///
/// A value that is not two SHA-256s: refused, never read as "unchecked".
pub fn expected_hashes(value: Option<&str>) -> Result<Option<[String; 2]>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let sha256 = |w: &str| w.len() == 64 && w.bytes().all(|b| b.is_ascii_hexdigit());
    match value.split_whitespace().collect::<Vec<_>>().as_slice() {
        [engine, companion] if sha256(engine) && sha256(companion) => {
            Ok(Some([(*engine).to_owned(), (*companion).to_owned()]))
        }
        _ => Err(format!(
            "{HASHES_VAR} is not two SHA-256s, so the files cannot be checked. Run the bootstrap again."
        )),
    }
}

impl Ctx {
    /// Setup's refusal in an Administrator terminal, when it applies: Nomo Desktop and the helper would run
    /// elevated, where a normal `uninstall` can neither see nor stop them. A choice, not a failure, so it is said
    /// calmly ([`elevated_refusal`]). A test run starts nothing (`NOMO_SKIP_WATCHDOG=1`), so nothing would run
    /// elevated.
    pub fn refuses_elevated_install(&self) -> Option<String> {
        let seams = crate::base::seams::Seams::from_env(&crate::base::paths::process_env);
        (!seams.skip_helper && install::starts_elevated(&crate::base::paths::process_env))
            .then(|| elevated_refusal(self.runner))
    }

    /// This engine and Nomo Desktop beside it into the install folder, each checked there against the hash the
    /// bootstrap verified, then Nomo Desktop started from there. The caller has asked
    /// [`refuses_elevated_install`](Self::refuses_elevated_install) first.
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn install_nomo_windows(&self) -> Result<(), String> {
        let seams = crate::base::seams::Seams::from_env(&crate::base::paths::process_env);
        let hashes = expected_hashes(crate::base::paths::process_env(HASHES_VAR).as_deref())?;
        if hashes.is_none() && !crate::hook::shim_upkeep::DEV_BUILD {
            return Err(format!(
                "Nomo installs only through `{}`, which checks the files it downloads.",
                self.runner
            ));
        }
        let engine = std::env::current_exe()
            .map_err(|e| format!("could not find this program's own file: {e}"))?;
        let companion = companion_beside(&engine).ok_or_else(|| {
            format!(
                "Nomo Desktop ({COMPANION_PUBLISHED}) is missing beside {}. Run `{}` again.",
                engine.display(),
                self.runner
            )
        })?;
        let dir = install_dir("there is no folder to install Nomo into")?;
        let shown = format!(
            "{} and {} into {}",
            engine.display(),
            companion.display(),
            dir.display()
        );
        if self.dry {
            self.say(&format!("  {} copy {shown}", self.dim("would")));
            self.say(&format!("  {} start Nomo Desktop", self.dim("would")));
            return Ok(());
        }
        // Two `npx nomo-ai` at once would race on the same `nomo.exe.new`: one install folder changer at a time.
        let _lock = self
            .setup_lock(super::checkout::LOCK_WAIT)
            .map_err(|f| format!("{} {}", f.error, f.hint))?;
        self.say(&format!("  {} copy {shown}", self.dim("$")));
        let [engine_sha, companion_sha] = hashes
            .as_ref()
            .map_or([None, None], |[e, c]| [Some(e.as_str()), Some(c.as_str())]);
        let installed = install::install_checked(
            &dir,
            install::Source {
                path: &engine,
                sha256: engine_sha,
            },
            install::Source {
                path: &companion,
                sha256: companion_sha,
            },
        )
        .map_err(|e| format!("could not install Nomo into {}: {e}", dir.display()))?;
        if seams.skip_helper {
            self.say(&self.dim("  not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)"));
            return Ok(());
        }
        // By its absolute path, no shell; a running older one hands over to it (`claim_companion`).
        let paths = crate::base::paths::StatePaths::from_env(&crate::base::paths::process_env);
        // An item an older `uninstall` took off Startup apps while switched off is listed there again, off.
        crate::desktop::login_item::on_setup(&paths);
        let up = install::start_companion_checked(&installed.companion, &paths)
            .map_err(|e| format!("could not start {}: {e}", installed.companion.display()))?;
        if up {
            self.say(started_message(crate::desktop::login_item::report(&paths)));
        } else {
            self.say("  Nomo Desktop was started but is not running after 5 s (an antivirus may still be");
            self.say(&format!(
                "  checking it). `{} status` shows whether it runs now; `{}` again starts it.",
                self.runner, self.runner
            ));
        }
        Ok(())
    }

    /// `uninstall` on Windows ([`take_out`]): Nomo Desktop stopped first (it would start the helper again), then
    /// the helper, both asked to stop before a hard stop (NOM-328's stop requests); the sign-in entry removed
    /// in-process (no `reg.exe`), then Nomo's own files and, when nothing else is in it, the install folder. The
    /// pairing stays (`unpair` ends it).
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn remove_nomo_windows(&self) -> Result<Removal, String> {
        let dir = install_dir("there is no Nomo folder to remove")?;
        // The same lock as the install: an uninstall never races a `npx nomo-ai` filling the folder.
        let _lock = self
            .setup_lock(super::checkout::LOCK_WAIT)
            .map_err(|f| format!("{} {}", f.error, f.hint))?;
        // The spec sandbox's seam: a test run never touches this computer's real sign-in entry.
        let test_run =
            crate::base::seams::Seams::from_env(&crate::base::paths::process_env).skip_helper;
        let paths = crate::base::paths::StatePaths::from_env(&crate::base::paths::process_env);
        if !dir.exists() {
            self.say(&format!(
                "  nothing to remove: {} is not there",
                dir.display()
            ));
            // The folder deleted by hand, or a test run's uninstall: its sign-in entry may still be there, and
            // removing one that is not is fine.
            if !self.dry {
                self.say(&format!(
                    "  {} {}",
                    self.dim("$"),
                    unregister(test_run, &paths)?
                ));
            }
            return Ok(Removal::NothingThere);
        }
        // The installed engine cannot delete its own running file: it would stop half way, with the stamp gone.
        if let Ok(exe) = std::env::current_exe()
            && runs_from(&dir, &exe)
        {
            return Err(format!(
                "this is the installed copy of Nomo ({}), which cannot remove itself. Run `{} uninstall` instead.",
                exe.display(),
                self.runner
            ));
        }
        let reason = test_run.then_some(SIGN_IN_LEFT);
        if self.dry {
            self.say(&format!(
                "  {} stop Nomo Desktop and the helper, remove the sign-in entry and Nomo's files in {}",
                self.dim("would"),
                dir.display()
            ));
            return Ok(Removal::Removed(reason));
        }
        for line in take_out(&dir, stop_running, || unregister(test_run, &paths))? {
            self.say(&format!("  {} {line}", self.dim("$")));
        }
        Ok(Removal::Removed(reason))
    }
}

/// Take Nomo out of `dir`, in an order that never strands a running program: stop what runs (`stop`), and
/// refuse right there when that failed, before the sign-in entry or a file is touched (a Nomo Desktop or helper
/// left running with its files half gone could neither be stopped by the next `uninstall` nor be found), then
/// the sign-in entry (`unregister`), then the files. The lines say what was done.
fn take_out(
    dir: &Path,
    stop: impl FnOnce() -> Result<(), String>,
    unregister: impl FnOnce() -> Result<&'static str, String>,
) -> Result<Vec<String>, String> {
    stop()?;
    let mut done = vec!["stopped Nomo Desktop and the helper".to_owned()];
    done.push(unregister()?.to_owned());
    let emptied = remove_our_files(dir).map_err(|e| {
        // ERROR_SHARING_VIOLATION: an Explorer window (or a terminal) has the folder open.
        let hint = if cfg!(windows) && e.raw_os_error() == Some(32) {
            " (close any window open in that folder)"
        } else {
            ""
        };
        format!("could not remove {}: {e}{hint}", dir.display())
    })?;
    done.push(if emptied {
        format!("removed {}", dir.display())
    } else {
        format!(
            "removed Nomo's files; {} stays, it holds files that are not Nomo's",
            dir.display()
        )
    });
    Ok(done)
}

/// Delete Nomo's own files in `dir` (`install::is_ours`; the stamp and `update-tried` first, so a folder left
/// half way reads as another build that no hook installs over: `desktop::update::decide`), then `dir` itself.
/// `Ok(false)`: other files are in it, so it stays. Never a recursive delete: the folder is the user's to put
/// things in, and nothing of ours is in a subfolder.
fn remove_our_files(dir: &Path) -> std::io::Result<bool> {
    // Each delete tried again while a scanner (or an Explorer window) holds it for a moment.
    let remove = |file: &Path| retry_while_in_use(|| std::fs::remove_file(file));
    for first in ["build-stamp", crate::desktop::update::TRIED_FILE] {
        match remove(&dir.join(first)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    let mut foreign = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(install::is_ours) && entry.file_type()?.is_file()
        {
            remove(&entry.path())?;
        } else {
            foreign = true;
        }
    }
    if foreign {
        return Ok(false);
    }
    retry_while_in_use(|| std::fs::remove_dir(dir))?;
    Ok(true)
}

/// Is `exe` in `dir` (this engine is the installed copy)? By folder identity, so another spelling of the same
/// path (case, a short 8.3 name) still counts.
fn runs_from(dir: &Path, exe: &Path) -> bool {
    use crate::base::fsx::dir_id;
    exe.parent()
        .and_then(dir_id)
        .is_some_and(|id| dir_id(dir) == Some(id))
}

/// Stop Nomo Desktop, then the helper; an error when either still runs. Whatever the stops reported (a
/// pidfile that could not be read, a hard stop still finishing), the answer is [`both_gone`].
#[cfg(windows)]
fn stop_running() -> Result<(), String> {
    use crate::commands::reset::{Stopped, stop_helper};
    let paths = crate::base::paths::StatePaths::from_env(&crate::base::paths::process_env);
    if !stop_companion(&paths) {
        return Err(COMPANION_RUNNING.to_owned());
    }
    if stop_helper(&paths) == Stopped::StillRunning {
        return Err(HELPER_RUNNING.to_owned());
    }
    both_gone(&paths, SETTLE_TRIES)
}

/// How many times [`both_gone`] looks, [`crate::desktop::SETTLE_POLL`] apart: ~2 s for a stopped process to
/// finish exiting.
#[cfg(windows)]
const SETTLE_TRIES: u32 = 40;

/// The postcondition of the stops: neither Nomo Desktop's lock nor the helper's is held, the one sign that
/// holds until the process is really gone (a crash included), unlike its pidfile. `Err` with the refusal
/// when one is still held after `tries` looks ([`crate::desktop::within`]).
#[cfg(any(windows, test))]
fn both_gone(paths: &crate::base::paths::StatePaths, tries: u32) -> Result<(), String> {
    use crate::desktop::{companion_alive, helper_alive, within};
    if within(tries, || !companion_alive(paths) && !helper_alive(paths)) {
        return Ok(());
    }
    if companion_alive(paths) {
        Err(COMPANION_RUNNING.to_owned())
    } else if helper_alive(paths) {
        Err(HELPER_RUNNING.to_owned())
    } else {
        Ok(())
    }
}

/// Never runs off Windows (`windows_flow` is Windows' alone); nothing to stop there.
#[cfg(not(windows))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the Windows twin's signature, so `remove_nomo_windows` builds everywhere"
)]
fn stop_running() -> Result<(), String> {
    Ok(())
}

/// Remove the sign-in entry, unless this is a test run (`test_run`), which never touches the real one, and
/// forget that Nomo added it ([`on_uninstall`](crate::desktop::login_item::on_uninstall)): with the value gone,
/// a reinstall would otherwise read Nomo's own `on` as the user's "off" and never add it again. The user's own
/// "off" (a `turned-off` record, or Task Manager's switch read before it goes) is kept as `turned-off`.
#[cfg_attr(
    not(windows),
    expect(
        clippy::unnecessary_wraps,
        reason = "the registry step is Windows' alone"
    )
)]
fn unregister(
    test_run: bool,
    paths: &crate::base::paths::StatePaths,
) -> Result<&'static str, String> {
    if test_run {
        return Ok("left the sign-in entry alone (NOMO_SKIP_WATCHDOG=1, a test run)");
    }
    // The user's Task Manager switch, read before it goes with the value: an "off" no sync recorded yet.
    #[cfg(windows)]
    let switch = startup_switch(STARTUP_APPROVED_KEY, ids::WINDOWS_RUN_VALUE);
    #[cfg(not(windows))]
    let switch: Option<Vec<u8>> = None;
    #[cfg(windows)]
    remove_values(RUN_KEY, STARTUP_APPROVED_KEY, ids::WINDOWS_RUN_VALUE)
        .map_err(|e| format!("could not remove the sign-in entry: {e}"))?;
    crate::desktop::login_item::on_uninstall(paths, switch.as_deref());
    Ok("removed the sign-in entry")
}

/// The sign-in entry's keys under HKCU, as NOM-328's `bin/nomo-desktop/run_key.rs` writes them.
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// The bytes of `value` under HKCU's `approved` key (Task Manager's switch), when there are any.
#[cfg(windows)]
fn startup_switch(approved: &str, value: &str) -> Option<Vec<u8>> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(approved)
        .and_then(|k| k.get_raw_value(value))
        .ok()
        .map(|v| v.bytes.into_owned())
}

/// Remove `value` under HKCU's `run` and `approved` keys (the user's switch for it). One already gone is fine.
#[cfg(windows)]
fn remove_values(run: &str, approved: &str, value: &str) -> std::io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    for key in [run, approved] {
        let removed = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(key, KEY_SET_VALUE)
            .and_then(|k| k.delete_value(value));
        match removed {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Ask the running Nomo Desktop to quit and wait for it (a hard stop after the grace, only of that very
/// process). Its pidfile, stop request and lock follow the helper's naming (`companion.pid`, `.stop`, `.lock`),
/// so the helper's stop does it. `false`: it still runs.
#[cfg(windows)]
fn stop_companion(paths: &crate::base::paths::StatePaths) -> bool {
    use crate::helper::ownership::{HelperStop, stop_helper_and_wait};
    let pidfile = match crate::desktop::running(paths) {
        None => return true,
        // Its lock is held but its pidfile cannot be read: nothing to ask, so it still runs.
        Some(None) => return false,
        Some(Some(pidfile)) => pidfile,
    };
    let pid = pidfile.pid;
    !crate::desktop::is_live_companion(pid)
        || stop_helper_and_wait(&paths.companion_pid(), pid) != HelperStop::NotStopped
        // NotStopped is also a pid that went away or was reused meanwhile: only Nomo Desktop still there counts.
        || !crate::desktop::is_live_companion(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// The Windows legs never start a shell (see the module comment): no `powershell` or `cmd.exe` in their
    /// sources.
    #[test]
    fn the_windows_legs_never_name_a_shell() {
        // Spelled so this test's own source does not match them.
        let quote = '"';
        let shells = [
            "power".to_owned() + "shell",
            "cm".to_owned() + "d.exe",
            format!("{quote}c{}{quote}", "md"),
        ];
        for (file, src) in [
            ("setup/windows.rs", include_str!("windows.rs")),
            ("setup/flow.rs", include_str!("flow.rs")),
            ("setup/commands.rs", include_str!("commands.rs")),
            // Claude Code's and OpenCode's legs (NOM-333, NOM-334) and what they run through.
            ("setup/agents.rs", include_str!("agents.rs")),
            ("setup/opencode.rs", include_str!("opencode.rs")),
            ("setup/checkout.rs", include_str!("checkout.rs")),
            ("setup/ctx.rs", include_str!("ctx.rs")),
            (
                "commands/opencode_update.rs",
                include_str!("../commands/opencode_update.rs"),
            ),
            ("setup/installed.rs", include_str!("installed.rs")),
            ("commands/pair.rs", include_str!("../commands/pair.rs")),
            ("desktop/install.rs", include_str!("../desktop/install.rs")),
            ("desktop/update.rs", include_str!("../desktop/update.rs")),
            (
                "desktop/self_update.rs",
                include_str!("../desktop/self_update.rs"),
            ),
            (
                "helper/ownership.rs",
                include_str!("../helper/ownership.rs"),
            ),
            (
                "bin/nomo-desktop/main.rs",
                include_str!("../bin/nomo-desktop/main.rs"),
            ),
            (
                "bin/nomo-desktop/run_key.rs",
                include_str!("../bin/nomo-desktop/run_key.rs"),
            ),
            (
                "bin/nomo-desktop/tray.rs",
                include_str!("../bin/nomo-desktop/tray.rs"),
            ),
        ] {
            let code = src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            for shell in &shells {
                assert!(
                    !code.to_lowercase().contains(shell.as_str()),
                    "{file} names {shell}"
                );
            }
        }
    }

    /// The bootstrap's two hashes: both, each 64 hex digits, or a refusal (never read as "unchecked").
    #[test]
    fn the_bootstrap_hashes_are_two_sha256s_or_refused() {
        let (e, c) = ("a".repeat(64), "B".repeat(64));
        assert_eq!(expected_hashes(None), Ok(None));
        assert_eq!(
            expected_hashes(Some(&format!("{e} {c}"))),
            Ok(Some([e.clone(), c.clone()]))
        );
        for bad in [
            String::new(),
            e.clone(),
            format!("{e} {c} {e}"),
            format!("{e} {}", "g".repeat(64)),
            format!("{e} {}", "b".repeat(63)),
        ] {
            assert!(expected_hashes(Some(&bad)).is_err(), "{bad:?}");
        }
    }

    /// Nomo Desktop's stop request and lock sit where the helper's stop looks for them beside its pidfile, so
    /// `uninstall` stops it with the same code (`stop_companion`).
    #[test]
    fn the_companion_stops_like_the_helper() {
        use crate::helper::ownership::{instance_lock_path, stop_request_path};
        let paths = crate::base::paths::StatePaths::at(Path::new("state"));
        assert_eq!(
            stop_request_path(&paths.companion_pid()),
            paths.companion_stop()
        );
        assert_eq!(
            instance_lock_path(&paths.companion_pid()),
            paths.companion_lock()
        );
    }

    /// The sign-in entry and its switch are removed, and removing them again is fine. Under a test key of
    /// this run's own, never the real `Run` key.
    #[cfg(windows)]
    #[test]
    fn uninstall_removes_the_sign_in_entry() {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        let root = format!(r"Software\NomoTest-uninstall-{}", std::process::id());
        let (run, approved) = (format!(r"{root}\Run"), format!(r"{root}\Approved"));
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        for key in [&run, &approved] {
            let (k, _) = hkcu.create_subkey(key).unwrap();
            k.set_value("Nomo Desktop", &"x").unwrap();
            k.set_value("Other", &"kept").unwrap();
        }
        assert!(remove_values(&run, &approved, "Nomo Desktop").is_ok());
        assert!(
            remove_values(&run, &approved, "Nomo Desktop").is_ok(),
            "already gone"
        );
        for key in [&run, &approved] {
            let k = hkcu.open_subkey(key).unwrap();
            assert!(k.get_raw_value("Nomo Desktop").is_err());
            assert_eq!(k.get_value::<String, _>("Other").unwrap(), "kept");
        }
        hkcu.delete_subkey_all(&root).unwrap();
    }

    /// Task Manager's switch is read before uninstall deletes it: off (an odd first byte) is what keeps the
    /// user's "off" across a reinstall (`login_item::on_uninstall`). Under a test key, never the real one.
    #[cfg(windows)]
    #[test]
    fn uninstall_reads_task_managers_switch_first() {
        use winreg::enums::{HKEY_CURRENT_USER, RegType};
        use winreg::{RegKey, RegValue};
        let approved = format!(r"Software\NomoTest-switch-{}", std::process::id());
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        assert_eq!(startup_switch(&approved, "Nomo Desktop"), None, "no key");
        let (k, _) = hkcu.create_subkey(&approved).unwrap();
        let off = [3_u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        k.set_raw_value(
            "Nomo Desktop",
            &RegValue {
                bytes: off.as_slice().into(),
                vtype: RegType::REG_BINARY,
            },
        )
        .unwrap();
        let switch = startup_switch(&approved, "Nomo Desktop");
        assert_eq!(switch.as_deref(), Some(off.as_slice()));
        assert!(!crate::desktop::login_item::startup_approved(
            switch.as_deref()
        ));
        hkcu.delete_subkey_all(&approved).unwrap();
    }

    fn install_folder(tmp: &TestDir) -> PathBuf {
        let dir = tmp.path().join("Nomo Desktop");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = std::env::consts::EXE_SUFFIX;
        for name in [
            format!("nomo{exe}"),
            format!("nomo-desktop{exe}"),
            "build-stamp".to_owned(),
            format!("nomo{exe}.old-12-345"),
            format!("nomo-desktop{exe}.new"),
            "build-stamp.77.0.tmp".to_owned(),
        ] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        dir
    }

    /// A stop that failed refuses `uninstall` before anything is removed: the sign-in entry is not asked for,
    /// every file stays.
    #[test]
    fn uninstall_refuses_before_touching_anything_when_a_stop_failed() {
        let tmp = TestDir::new("win-takeout-refused");
        let dir = install_folder(&tmp);
        let before = std::fs::read_dir(&dir).unwrap().count();
        let mut unregistered = false;
        let out = take_out(
            &dir,
            || Err(COMPANION_RUNNING.to_owned()),
            || {
                unregistered = true;
                Ok("removed the sign-in entry")
            },
        );
        assert_eq!(out, Err(COMPANION_RUNNING.to_owned()));
        assert!(!unregistered);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before);
        // Windows has no tray icon to quit from: the refusal names Task Manager.
        assert!(COMPANION_RUNNING.contains("nomo-desktop.exe in Task Manager (Details)"));
    }

    /// Setup refuses an elevated terminal only where a normal one was possible: UAC on (or unset: on by
    /// default), not over SSH (an administrator always gets an elevated token there), and no override.
    #[test]
    fn setup_refuses_an_elevated_terminal_only_where_a_normal_one_was_possible() {
        use install::refuses_elevated;
        assert!(refuses_elevated(true, Some(1), false, false));
        assert!(
            refuses_elevated(true, None, false, false),
            "EnableLUA unset: UAC on"
        );
        assert!(
            !refuses_elevated(false, Some(1), false, false),
            "a normal terminal"
        );
        assert!(
            !refuses_elevated(true, Some(0), false, false),
            "UAC off: always elevated"
        );
        assert!(
            !refuses_elevated(true, Some(1), true, false),
            "over SSH: always elevated"
        );
        assert!(
            !refuses_elevated(true, Some(1), false, true),
            "NOMO_ALLOW_ELEVATED=1: the built-in Administrator, WinRM"
        );
        // `reset` and `pair` name both ways out when they do not start Nomo Desktop.
        assert!(install::NOT_STARTED_ELEVATED.contains("set NOMO_ALLOW_ELEVATED=1"));
        assert!(
            install::NOT_STARTED_ELEVATED.contains("Run reset (or pair) from a normal terminal")
        );
    }

    /// The Administrator refusal is calm and short: the way out first, the override on its own line (NOM-332).
    /// The install's line says "starts again when you sign in" only while that is true.
    #[test]
    fn the_refusal_and_the_started_line_say_what_is_true() {
        use crate::desktop::login_item::Report;
        let why = elevated_refusal("npx nomo-ai");
        let mut lines = why.lines();
        assert_eq!(
            lines.next(),
            Some(
                "this terminal runs as Administrator. Open a terminal the normal way (not \"Run as administrator\") \
                 and run `npx nomo-ai` again."
            )
        );
        assert_eq!(
            lines.next(),
            Some(
                "  If this account always runs as administrator, set NOMO_ALLOW_ELEVATED=1 and run it again."
            )
        );
        assert!(!why.contains("FAILED"));
        let off = started_message(Report::TurnedOffInOs);
        assert!(off.contains("switch Nomo Desktop on in Task Manager > Startup apps."));
        assert!(
            !off.contains("you turned"),
            "it may not be the user who turned it off"
        );
        assert!(!off.contains("sign in to Windows"));
        assert!(!started_message(Report::OptedOut).contains("sign in to Windows"));
        for on in [Report::On, Report::Unknown, Report::NeedsApproval] {
            assert!(started_message(on).contains("again when you sign in to Windows."));
        }
    }

    /// The installed engine refuses to uninstall itself (it cannot delete its own running file); a copy
    /// anywhere else may.
    #[test]
    fn the_installed_engine_is_seen_as_running_from_the_install_folder() {
        let tmp = TestDir::new("win-runs-from");
        let dir = install_folder(&tmp);
        let exe = std::env::consts::EXE_SUFFIX;
        assert!(runs_from(&dir, &dir.join(format!("nomo{exe}"))));
        let cache = tmp.path().join("nomo-ai").join("abc");
        std::fs::create_dir_all(&cache).unwrap();
        assert!(!runs_from(
            &dir,
            &cache.join(format!("nomo-windows-x86_64{exe}"))
        ));
        assert!(!runs_from(&tmp.path().join("gone"), &dir.join("nomo")));
    }

    /// A test run's uninstall leaves Nomo's login-item record alone, as it leaves the sign-in entry.
    #[test]
    fn a_test_runs_uninstall_keeps_the_login_item_record() {
        let tmp = TestDir::new("win-unregister-test-run");
        let paths = crate::base::paths::StatePaths::at(tmp.path());
        std::fs::write(paths.login_item(), "on").unwrap();
        assert!(unregister(true, &paths).is_ok());
        assert!(paths.login_item().exists());
    }

    /// Off Windows (no registry to touch) the real `unregister` runs: Nomo's `on` is forgotten with the sign-in
    /// entry, the user's `turned-off` stays. On Windows the same `forget_added` is pinned by
    /// `desktop::tests::uninstall_then_reinstall_adds_the_item_again_and_keeps_the_users_off`.
    #[cfg(not(windows))]
    #[test]
    fn uninstall_forgets_nomos_record_and_keeps_the_users_off() {
        let tmp = TestDir::new("win-unregister");
        let paths = crate::base::paths::StatePaths::at(tmp.path());
        for (word, kept) in [
            ("on", false),
            ("needs-approval", false),
            ("turned-off", true),
        ] {
            std::fs::write(paths.login_item(), word).unwrap();
            assert!(unregister(false, &paths).is_ok());
            assert_eq!(paths.login_item().exists(), kept, "{word}");
        }
    }

    /// Only Nomo's files go (the programs, the stamp, old, cut-off and temp copies); a folder that then holds
    /// the user's own files stays, with them, and an empty one goes.
    #[test]
    fn uninstall_removes_only_nomos_files() {
        let tmp = TestDir::new("win-takeout");
        let dir = install_folder(&tmp);
        for theirs in ["notes.txt", "nomo.exe.bak", "nomo-other.exe"] {
            std::fs::write(dir.join(theirs), "mine").unwrap();
        }
        std::fs::create_dir(dir.join("sub")).unwrap();
        let done = take_out(&dir, || Ok(()), || Ok("removed the sign-in entry")).unwrap();
        assert!(
            done[2].contains("holds files that are not Nomo's"),
            "{done:?}"
        );
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["nomo-other.exe", "nomo.exe.bak", "notes.txt", "sub"]);

        let tmp = TestDir::new("win-takeout-empty");
        let dir = install_folder(&tmp);
        let done = take_out(&dir, || Ok(()), || Ok("removed the sign-in entry")).unwrap();
        assert_eq!(done[2], format!("removed {}", dir.display()));
        assert!(!dir.exists());
    }

    /// The stops' postcondition: refused while Nomo Desktop's or the helper's lock is held (whatever their
    /// pidfiles said), fine once both are free.
    #[test]
    fn uninstall_refuses_while_a_lock_is_still_held() {
        use crate::helper::ownership::{instance_lock_path, open_lock_file};
        let tmp = TestDir::new("win-both-gone");
        let paths = crate::base::paths::StatePaths::at(tmp.path());
        assert_eq!(both_gone(&paths, 2), Ok(()), "no lock files at all");
        for (lock, refusal) in [
            (paths.companion_lock(), COMPANION_RUNNING),
            (instance_lock_path(&paths.watchdog_pid()), HELPER_RUNNING),
        ] {
            std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
            let held = open_lock_file(&lock, true).unwrap();
            held.lock().unwrap();
            assert_eq!(both_gone(&paths, 2), Err(refusal.to_owned()));
            drop(held);
            assert_eq!(both_gone(&paths, 2), Ok(()), "{refusal}: let go");
        }
    }

    /// Claude Code and OpenCode are set up on Windows; every other agent gets one plain line, and
    /// Antigravity's says what does work (its usage limits).
    #[test]
    fn every_agent_not_on_windows_gets_one_windows_line() {
        use super::super::agents::ALL;
        let set_up: Vec<AgentId> = ALL.into_iter().filter(|a| a.on_windows()).collect();
        assert_eq!(set_up, [AgentId::Claude, AgentId::OpenCode]);
        for agent in ALL.into_iter().filter(|a| !a.on_windows()) {
            let line = agent_line(agent);
            assert!(line.contains("not on Windows yet"), "{agent:?}: {line}");
        }
        assert!(agent_line(AgentId::Antigravity).starts_with("usage limits only"));
        assert_eq!(agent_line(AgentId::Codex), "not on Windows yet");
    }

    /// The published name wins over the build's own; neither beside the engine is `None`. In a folder whose
    /// name has a space and Korean letters (a profile like `C:\Users\김 철수`).
    #[test]
    fn the_companion_is_found_beside_the_engine() {
        let dir = TestDir::new("companion-beside");
        let folder = dir.path().join("김 철수");
        assert!(std::fs::create_dir_all(&folder).is_ok());
        let engine = folder.join("nomo-windows-x86_64.exe");
        assert_eq!(companion_beside(&engine), None);
        let built = folder.join(format!("nomo-desktop{}", std::env::consts::EXE_SUFFIX));
        assert!(std::fs::write(&built, "built").is_ok());
        assert_eq!(companion_beside(&engine).as_deref(), Some(built.as_path()));
        let published = folder.join(COMPANION_PUBLISHED);
        assert!(std::fs::write(&published, "published").is_ok());
        assert_eq!(
            companion_beside(&engine).as_deref(),
            Some(published.as_path())
        );
    }
}
