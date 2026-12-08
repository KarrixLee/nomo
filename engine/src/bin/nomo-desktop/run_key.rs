//! Start at sign-in on Windows (NOM-328): the `Nomo Desktop` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, per user, no admin, pointing at the companion in the
//! install folder (`nomo::desktop::install`). The rule of when to add or remove it is `login_item`'s; this is
//! only the OS side.
//!
//! Through `%SystemRoot%\System32\reg.exe` at its absolute path (RUST-STYLE 6), not a registry crate: no new
//! dependency, and the companion asks only at its start and when pairing changes (a few `reg` runs a day).
//! The user's own switch (Task Manager's Startup tab, Settings > Apps > Startup) lives in
//! `…\Explorer\StartupApproved\Run`; an item switched off there reads as off, so it is never added again.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nomo::base::paths::process_env;
use nomo::desktop::login_item::{self, LoginItemOs, OsState};
use nomo::desktop::{ids, install};

const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// `reg.exe` is a console program and the companion has no console: without this each run opens a window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug)]
pub struct RunKey {
    reg: PathBuf,
    value: String,
    exe: PathBuf,
}

impl RunKey {
    /// The Run key for THIS companion, only when it runs from the install folder: a copy anywhere else (the
    /// plugin's folder, a build folder) is deleted or moved by the next update, and the item would point at
    /// nothing.
    pub fn for_installed_companion() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let dir = install::windows_install_dir(&process_env)?;
        same_folder(exe.parent()?, &dir).then(|| Self::new(exe, ids::WINDOWS_RUN_VALUE))
    }

    fn new(exe: PathBuf, value: &str) -> Self {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        RunKey {
            reg: root.join(r"System32\reg.exe"),
            value: value.to_owned(),
            exe,
        }
    }

    fn reg(&self, args: &[&OsStr]) -> io::Result<Output> {
        Command::new(&self.reg)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }

    /// `reg <args>` that must succeed.
    fn run(&self, args: &[&OsStr]) -> io::Result<()> {
        let out = self.reg(args)?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("reg.exe: {}", out.status)))
        }
    }

    /// `reg query <key> /v <value>`: its output when the value exists, `None` when it does not (exit 1).
    fn query(&self, key: &str) -> io::Result<Option<String>> {
        let out = self.reg(&[
            OsStr::new("query"),
            OsStr::new(key),
            OsStr::new("/v"),
            OsStr::new(&self.value),
        ])?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}

impl LoginItemOs for RunKey {
    fn state(&self) -> OsState {
        match self.query(RUN) {
            // `reg.exe` could not run: nothing is known, so nothing is done.
            Err(_) => OsState::Unsupported,
            Ok(None) => OsState::Off,
            Ok(Some(_)) => match self.query(APPROVED) {
                Ok(Some(switch)) if !login_item::startup_approved(&switch) => OsState::Off,
                _ => OsState::On,
            },
        }
    }

    fn register(&mut self) -> io::Result<()> {
        // Quoted: the folder has a space (`Programs\Nomo Desktop`), and an unquoted path with spaces is the
        // classic way to start the wrong program.
        let mut data = OsString::from("\"");
        data.push(&self.exe);
        data.push("\"");
        self.run(&[
            OsStr::new("add"),
            OsStr::new(RUN),
            OsStr::new("/v"),
            OsStr::new(&self.value),
            OsStr::new("/t"),
            OsStr::new("REG_SZ"),
            OsStr::new("/d"),
            &data,
            OsStr::new("/f"),
        ])
    }

    fn unregister(&mut self) -> io::Result<()> {
        self.run(&[
            OsStr::new("delete"),
            OsStr::new(RUN),
            OsStr::new("/v"),
            OsStr::new(&self.value),
            OsStr::new("/f"),
        ])
    }
}

/// The same folder on disk, however each path is spelled (case, short names, `\\?\`).
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real registry of this user, under a value name of the test's own (never `Nomo Desktop`, so a run
    /// on a developer's PC leaves their item alone), removed at the end.
    #[test]
    fn the_run_key_round_trip_and_the_users_switch() {
        let name = format!("Nomo Desktop test {}", std::process::id());
        let exe = PathBuf::from(
            r"C:\Users\테스트 user\AppData\Local\Programs\Nomo Desktop\nomo-desktop.exe",
        );
        let mut key = RunKey::new(exe, &name);
        // Task Manager's switch for this value: `Some(data)` writes it, `None` removes it.
        let set_switch = |key: &RunKey, data: Option<&str>| {
            let mut args: Vec<&OsStr> = vec![
                OsStr::new(if data.is_some() { "add" } else { "delete" }),
                OsStr::new(APPROVED),
                OsStr::new("/v"),
                OsStr::new(&name),
                OsStr::new("/f"),
            ];
            if let Some(d) = data {
                args.extend([
                    OsStr::new("/t"),
                    OsStr::new("REG_BINARY"),
                    OsStr::new("/d"),
                    OsStr::new(d),
                ]);
            }
            assert!(key.reg(&args).unwrap().status.success());
        };
        let _ = key.unregister();
        assert_eq!(key.state(), OsState::Off);

        key.register().unwrap();
        assert_eq!(key.state(), OsState::On);
        let data = key.query(RUN).unwrap().unwrap();
        assert!(
            data.contains("REG_SZ")
                && data.contains(r#""C:\Users\"#)
                && data.trim_end().ends_with(r#"nomo-desktop.exe""#),
            "the value is the quoted path: {data}"
        );

        // Switched off in Task Manager: off, though the value is there.
        set_switch(&key, Some("030000000000000000000000"));
        assert_eq!(key.state(), OsState::Off);
        set_switch(&key, Some("020000000000000000000000"));
        assert_eq!(key.state(), OsState::On);
        set_switch(&key, None);

        key.unregister().unwrap();
        assert_eq!(key.state(), OsState::Off);
        assert!(key.unregister().is_err(), "nothing left to delete");
    }

    #[test]
    fn only_the_install_folder_counts() {
        let dir = std::env::temp_dir().join(format!("nomo-runkey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
        assert!(same_folder(&dir, &upper), "case does not matter on Windows");
        assert!(!same_folder(&dir, &std::env::temp_dir()));
        assert!(!same_folder(&dir.join("missing"), &dir.join("missing")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
