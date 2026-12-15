//! The one way a test starts a built binary: [`Sandbox`], a throwaway HOME and state folder with an emptied
//! environment. `CARGO_BIN_EXE_` may appear in this file only; `tests/sandboxed_spawns.rs` fails otherwise.
//!
//! Why: `nomo cc-watchdog` started with the inherited environment on a paired developer's Mac became a real
//! helper on the real `~/.config/cc-status`. It took over the live pairing and sent its outbox for almost
//! four minutes (2026-12-08). Version ranking does not stop this: every build from a branch is labelled
//! newer than the installed plugin, so it always wins the claim. Only a test that never sees the real HOME
//! is safe.

#![allow(
    dead_code,
    reason = "a shared module: each test crate uses its own part of it"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use nomo::base::paths::{StatePaths, process_env};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fresh folder under the system temp folder holding `home/` and `home/.config/cc-status/`, removed on
/// drop. Every binary it starts sees only HOME (USERPROFILE on Windows), `NOMO_CC_DIR` and a fixed PATH.
#[derive(Debug)]
pub struct Sandbox {
    dir: PathBuf,
    home: PathBuf,
    cc: PathBuf,
}

impl Sandbox {
    pub fn new(tag: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("nomo-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let cc = home.join(".config").join("cc-status");
        std::fs::create_dir_all(&cc).unwrap_or_else(|e| panic!("create {}: {e}", cc.display()));
        #[cfg(unix)]
        for p in [&dir, &home, &cc] {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))
                .unwrap_or_else(|e| panic!("chmod {}: {e}", p.display()));
        }
        Sandbox { dir, home, cc }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The state folder (`NOMO_CC_DIR`).
    pub fn cc(&self) -> &Path {
        &self.cc
    }

    /// `nomo`, ready for `.arg(..)`; add variables with `.env(..)` after this.
    pub fn nomo(&self) -> Command {
        self.command(nomo_file())
    }

    /// `nomo <args>` started by `cmd.exe /d /c` (Windows): a parent the test can kill while `nomo` runs on,
    /// as Claude Code dying leaves its hook. Same emptied environment as [`Sandbox::nomo`].
    #[cfg(windows)]
    pub fn nomo_under_cmd(&self, args: &str) -> Command {
        use std::os::windows::process::CommandExt as _;
        let root = process_env("SystemRoot").unwrap_or_else(|| "C:\\Windows".to_owned());
        let mut cmd = self.command(&Path::new(&root).join("System32").join("cmd.exe"));
        // cmd strips the outer quotes of `""<nomo>" <args>"`, leaving the quoted path and its arguments.
        cmd.args(["/d", "/c"])
            .raw_arg(format!("\"\"{}\" {args}\"", nomo_file().display()));
        cmd
    }

    /// Nomo Desktop (NOM-338), the same way.
    pub fn nomo_desktop(&self) -> Command {
        self.command(nomo_desktop_file())
    }

    fn command(&self, program: &Path) -> Command {
        let env = self.env();
        let child = StatePaths::from_env(&|name: &str| {
            env.iter()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v.to_str().map(str::to_owned))
        });
        let real = StatePaths::from_env(&process_env);
        assert!(
            child.root() != real.root() && child.root().starts_with(&self.dir),
            "refusing to start {} on the state folder {} (the real one is {}): a test binary must never \
             see the user's state folder. Version ranking is no defence, every branch build outranks the \
             installed plugin and takes over its pairing (tests/support/mod.rs)",
            program.display(),
            child.root().display(),
            real.root().display(),
        );
        let mut cmd = Command::new(program);
        cmd.env_clear().envs(env);
        cmd
    }

    fn env(&self) -> Vec<(&'static str, OsString)> {
        let mut env = vec![
            ("NOMO_CC_DIR", self.cc.clone().into_os_string()),
            ("HOME", self.home.clone().into_os_string()),
        ];
        #[cfg(unix)]
        env.push(("PATH", OsString::from("/usr/bin:/bin")));
        #[cfg(windows)]
        {
            env.push(("USERPROFILE", self.home.clone().into_os_string()));
            // Windows itself needs these two (Winsock and the loader read SystemRoot).
            for name in ["SystemRoot", "PATH"] {
                if let Some(value) = process_env(name) {
                    env.push((name, value.into()));
                }
            }
        }
        env
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The built `nomo`'s file, to INSPECT (otool, a byte search). Never run it from this path: run it through
/// [`Sandbox::nomo`] (`tests/sandboxed_spawns.rs` fails a `Command::new` given this).
pub fn nomo_file() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_nomo"))
}

/// The built `nomo-desktop`'s file, to inspect only, like [`nomo_file`].
pub fn nomo_desktop_file() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_nomo-desktop"))
}
