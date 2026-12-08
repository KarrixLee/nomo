//! `nomo setup` on Windows (NOM-331), the usage-only 2.5.8 release: no agent's hooks are installed there yet
//! (Claude Code and OpenCode come in their own slices). Setup puts Nomo (the engine and Nomo Desktop) into the
//! install folder, starts Nomo Desktop, which keeps the helper running while paired and adds the sign-in entry
//! (NOM-328), and pairs. The helper then sends usage limits (Antigravity's through `agy`) and the activity
//! summary. The flow itself is `flow.rs`'s `install_windows`; this file holds its Windows facts.
//!
//! NO SHELL, EVER: nothing here or in the bootstrap starts `powershell.exe` or `cmd.exe` (downloads, copies,
//! the companion's start, the pairing page). Field finding on the owner's PC: Bitdefender's behaviour engine
//! flagged `nomo.exe` as malware when it ran at the end of `powershell -EncodedCommand → cmd.exe`, while the
//! same file started directly ran fine. Programs are started by their absolute path, work is done in-process.
//!
//! Compiled on every system so the flow and its tests build everywhere; only the process flags are Windows'.

use std::path::{Path, PathBuf};

use super::agents::AgentId;
use super::ctx::Ctx;
use crate::desktop::ids;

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

/// Start the installed Nomo Desktop for good: a GUI program, so no console window; outside the job object a
/// terminal or Node may put its children in (closing that job would end it with us), when the job allows a
/// breakaway, else as a plain child. Started in its own folder, never the user's (it moves into the state
/// folder at once, RUST-STYLE 6).
///
/// # Errors
///
/// The spawn's I/O error.
pub fn start_companion(exe: &Path) -> std::io::Result<()> {
    let mut command = std::process::Command::new(exe);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const ERROR_ACCESS_DENIED: i32 = 5;
        match command
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
        {
            Ok(child) => {
                drop(child);
                return Ok(());
            }
            // The job forbids leaving it: the companion's sign-in start takes over once this session ends.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {}
            Err(e) => return Err(e),
        }
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    command.spawn().map(drop)
}

// TODO(NOM-328): replace with NOM-328's install-folder function and install call before the PR.
fn install_dir() -> Option<PathBuf> {
    crate::base::paths::process_env("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(ids::WINDOWS_INSTALL_DIR))
}

// TODO(NOM-328): see above.
fn install_files(_engine: &Path, _companion: &Path) -> std::io::Result<PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The installed engine, which runs `nomo setup pair|status|reset|unpair` on Windows; `None` before setup.
pub fn installed_engine() -> Option<PathBuf> {
    install_dir()
        .map(|d| {
            d.join(format!(
                "{}{}",
                ids::ENGINE_BINARY,
                std::env::consts::EXE_SUFFIX
            ))
        })
        .filter(|p| p.is_file())
}

impl Ctx {
    /// This engine and Nomo Desktop beside it into the install folder, then Nomo Desktop started from there.
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn install_nomo_windows(&self) -> Result<(), String> {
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
        let installed = install_files(&engine, &companion)
            .map_err(|e| format!("could not install Nomo into {}: {e}", dir.display()))?;
        if crate::base::seams::Seams::from_env(&crate::base::paths::process_env).skip_helper {
            self.say(&self.dim("  not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)"));
            return Ok(());
        }
        start_companion(&installed)
            .map_err(|e| format!("could not start {}: {e}", installed.display()))?;
        self.say("  Nomo Desktop started: it keeps Nomo running while this computer is paired, and starts");
        self.say("  again when you sign in to Windows.");
        Ok(())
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
        ] {
            let code: String = src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect();
            for shell in &shells {
                assert!(
                    !code.to_lowercase().contains(shell.as_str()),
                    "{file} names {shell}"
                );
            }
        }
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
