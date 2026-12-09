//! `nomo setup` on Windows (NOM-331), the usage-only 2.5.8 release: no agent's hooks are installed there yet
//! (Claude Code and OpenCode come in their own slices). Setup puts Nomo (the engine and Nomo Desktop) into the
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
use crate::desktop::{ids, install};

/// Nomo Desktop as the release publishes it (`plugin/bin/`, SHA256SUMS) and the npx bootstrap saves it,
/// beside the engine.
pub const COMPANION_PUBLISHED: &str = "nomo-desktop-windows-x86_64.exe";

/// What an agent's row says on Windows.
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

/// The install folder (NOM-328's `desktop::install`): `%LOCALAPPDATA%\Programs\Nomo Desktop`. Never asked off
/// Windows, where `windows_flow` does not run.
fn install_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    return crate::desktop::install::windows_install_dir(&crate::base::paths::process_env);
    #[cfg(not(windows))]
    None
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
    /// This engine and Nomo Desktop beside it into the install folder, each checked there against the hash the
    /// bootstrap verified, then Nomo Desktop started from there.
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn install_nomo_windows(&self) -> Result<(), String> {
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
        let dir = install_dir()
            .ok_or("LOCALAPPDATA is not set, so there is no folder to install Nomo into.")?;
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
        if crate::base::seams::Seams::from_env(&crate::base::paths::process_env).skip_helper {
            self.say(&self.dim("  not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)"));
            return Ok(());
        }
        // By its absolute path, no shell; a running older one hands over to it (`claim_companion`).
        install::start_companion(&installed.companion)
            .map_err(|e| format!("could not start {}: {e}", installed.companion.display()))?;
        self.say("  Nomo Desktop started: it keeps Nomo running while this computer is paired, and starts");
        self.say("  again when you sign in to Windows.");
        Ok(())
    }

    /// `uninstall` on Windows: Nomo Desktop stopped first (it would start the helper again), then the helper,
    /// both asked to stop before a hard stop (NOM-328's stop requests); the sign-in entry removed in-process (no
    /// `reg.exe`), then the install folder. The pairing stays (`unpair` ends it).
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn remove_nomo_windows(&self) -> Result<(), String> {
        let dir = install_dir()
            .ok_or("LOCALAPPDATA is not set, so there is no Nomo folder to remove.")?;
        if self.dry {
            self.say(&format!(
                "  {} stop Nomo Desktop and the helper, remove the sign-in entry and {}",
                self.dim("would"),
                dir.display()
            ));
            return Ok(());
        }
        #[cfg(windows)]
        {
            let paths = crate::base::paths::StatePaths::from_env(&crate::base::paths::process_env);
            stop_companion(&paths);
            crate::commands::reset::stop_helper(&paths);
            self.say(&format!(
                "  {} stopped Nomo Desktop and the helper",
                self.dim("$")
            ));
            remove_values(RUN_KEY, STARTUP_APPROVED_KEY, ids::WINDOWS_RUN_VALUE)
                .map_err(|e| format!("could not remove the sign-in entry: {e}"))?;
            self.say(&format!("  {} removed the sign-in entry", self.dim("$")));
        }
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("could not remove {}: {e}", dir.display()));
            }
            _ => {}
        }
        self.say(&format!("  {} removed {}", self.dim("$"), dir.display()));
        Ok(())
    }
}

/// The sign-in entry's keys under HKCU, as NOM-328's `bin/nomo-desktop/run_key.rs` writes them.
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const STARTUP_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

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
/// so the helper's stop does it.
#[cfg(windows)]
fn stop_companion(paths: &crate::base::paths::StatePaths) {
    if let Some(Some(pidfile)) = crate::desktop::running(paths)
        && crate::desktop::is_live_companion(pidfile.pid)
    {
        let _ = crate::helper::ownership::stop_helper_and_wait(&paths.companion_pid(), pidfile.pid);
    }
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
            ("commands/pair.rs", include_str!("../commands/pair.rs")),
            ("desktop/install.rs", include_str!("../desktop/install.rs")),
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

    /// Every agent gets one plain line; Antigravity's says what does work (its usage limits).
    #[test]
    fn every_agent_gets_one_windows_line() {
        for agent in super::super::agents::ALL {
            let line = agent_line(agent);
            assert!(line.contains("not on Windows yet"), "{agent:?}: {line}");
        }
        assert!(agent_line(AgentId::Antigravity).starts_with("usage limits only"));
        assert_eq!(agent_line(AgentId::Claude), "not on Windows yet");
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
