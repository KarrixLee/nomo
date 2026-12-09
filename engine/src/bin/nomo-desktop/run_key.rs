//! Start at sign-in on Windows (NOM-328): the `Nomo Desktop` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, per user, no admin. Its data is the quoted absolute
//! path of the companion in the install folder (`nomo::desktop::install`) and nothing else: no script, no
//! shell, no launcher. The rule of when to add or remove it is `login_item`'s; this is only the OS side.
//!
//! In-process through `winreg` (a safe API; the FFI stays in the crate), never a `reg.exe` child: a console
//! program writing a Run key is what behaviour engines score as persistence (Bitdefender blocked a
//! shell → cmd → nomo.exe chain on the owner's PC). The user's own switch (Task Manager's Startup tab,
//! Settings > Apps > Startup) lives in `…\Explorer\StartupApproved\Run`; an item switched off there reads as
//! off, so it is never added again.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};

use nomo::base::paths::process_env;
use nomo::desktop::login_item::{self, LoginItemOs, OsState};
use nomo::desktop::{ids, install};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

#[derive(Debug)]
pub struct RunKey {
    /// The keys under HKCU: [`RUN`] and [`APPROVED`]; the tests' own keys elsewhere.
    run: &'static str,
    approved: &'static str,
    value: String,
    exe: PathBuf,
}

impl RunKey {
    /// The Run key for THIS companion, only when it runs from the install folder: a copy anywhere else (the
    /// plugin's folder, a build folder) is deleted or moved by the next update, and the item would point at
    /// nothing.
    ///
    /// Our value pointing at another path (an install folder that moved) is pointed at this one, unless the
    /// user switched the item off: it is still the item Nomo added, and left alone it starts nothing.
    pub fn for_installed_companion() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let dir = install::windows_install_dir(&process_env)?;
        if !same_path(exe.parent()?, &dir) {
            return None;
        }
        let mut key = Self::new(exe, ids::WINDOWS_RUN_VALUE, RUN, APPROVED);
        key.repair_stale_path();
        Some(key)
    }

    fn new(exe: PathBuf, value: &str, run: &'static str, approved: &'static str) -> Self {
        RunKey {
            run,
            approved,
            value: value.to_owned(),
            exe,
        }
    }

    /// Our value exists, the user's switch is on, and it names another path: write ours.
    fn repair_stale_path(&mut self) {
        let stale = matches!(self.read(self.run), Ok(Some(_)))
            && !self.names_this_exe()
            && self.user_switch_on();
        if stale {
            // Best-effort: the rule then sees it as off and leaves it.
            let _ = self.register();
        }
    }

    /// The Run value names this companion (its data is the quoted path, however spelled).
    fn names_this_exe(&self) -> bool {
        let data: io::Result<OsString> = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(self.run, KEY_QUERY_VALUE)
            .and_then(|k| k.get_value(&self.value));
        data.is_ok_and(|d| {
            let text = d.to_string_lossy();
            same_path(Path::new(text.trim().trim_matches('"')), &self.exe)
        })
    }

    /// Task Manager's switch for our value is on (or was never touched).
    fn user_switch_on(&self) -> bool {
        !matches!(self.read(self.approved), Ok(Some(switch)) if !login_item::startup_approved(Some(&switch)))
    }

    /// Our value's raw bytes under `key`: `Ok(None)` when the key or the value does not exist.
    fn read(&self, key: &str) -> io::Result<Option<Vec<u8>>> {
        let found = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(key, KEY_QUERY_VALUE)
            .and_then(|k| k.get_raw_value(&self.value));
        match found {
            Ok(v) => Ok(Some(v.bytes.into_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl LoginItemOs for RunKey {
    /// On only when our value names THIS companion and the user's switch is on: a value naming another path
    /// starts something else (or nothing).
    fn state(&self) -> OsState {
        match self.read(self.run) {
            // The registry could not be read: nothing is known, so nothing is done.
            Err(_) => OsState::Unsupported,
            // `names_this_exe` reads the value: a missing one names nothing.
            Ok(_) if self.names_this_exe() && self.user_switch_on() => OsState::On,
            Ok(_) => OsState::Off,
        }
    }

    fn register(&mut self) -> io::Result<()> {
        // Already ours, exactly: nothing is written (a `reset` re-sync of a listed item touches no key).
        if self.names_this_exe() {
            return Ok(());
        }
        // Quoted: the folder has a space (`Programs\Nomo Desktop`), and an unquoted path with spaces is the
        // classic way to start the wrong program.
        let mut data = OsString::from("\"");
        data.push(&self.exe);
        data.push("\"");
        let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(self.run)?;
        run.set_value(&self.value, &data)
    }

    fn unregister(&mut self) -> io::Result<()> {
        // Already gone: done, without opening `Run` for writing.
        if matches!(self.read(self.run), Ok(None)) {
            return Ok(());
        }
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(self.run, KEY_SET_VALUE)?
            .delete_value(&self.value)
    }
}

/// The same file or folder on disk, however each path is spelled (case, short names, `\\?\`). A path that
/// does not exist is never the same.
fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::RegValue;
    use winreg::enums::RegType;

    /// The tests' keys: never the real `Run` (a write there is what behaviour engines watch for), removed
    /// with everything under them when the test ends, panic or not.
    const TEST_PARENT: &str = r"Software\Nomo";
    const TEST_ROOT: &str = r"Software\Nomo\test";
    const TEST_RUN: &str = r"Software\Nomo\test\Run";
    const TEST_APPROVED: &str = r"Software\Nomo\test\StartupApproved\Run";

    struct RemoveTestKeys;

    impl Drop for RemoveTestKeys {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let _ = hkcu.delete_subkey_all(TEST_ROOT);
            // `Software\Nomo` too, when the test made it (nothing else of ours lives there).
            let empty = hkcu.open_subkey(TEST_PARENT).is_ok_and(|nomo| {
                nomo.enum_keys().next().is_none() && nomo.enum_values().next().is_none()
            });
            if empty {
                let _ = hkcu.delete_subkey(TEST_PARENT);
            }
        }
    }

    #[test]
    fn the_run_key_round_trip_and_the_users_switch() {
        let _cleanup = RemoveTestKeys;
        // A real file, so "names this companion" can be checked on disk; a Korean name with spaces.
        let dir = std::env::temp_dir().join(format!("nomo-runkey 테스트 {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("nomo-desktop.exe");
        std::fs::write(&exe, b"").unwrap();
        let name = "Nomo Desktop";
        let mut key = RunKey::new(exe.clone(), name, TEST_RUN, TEST_APPROVED);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let set_switch = |first: Option<u8>| {
            let (approved, _) = hkcu.create_subkey(TEST_APPROVED).unwrap();
            match first {
                Some(b) => {
                    let mut bytes = vec![0u8; 12];
                    bytes[0] = b;
                    let value = RegValue {
                        bytes: bytes.into(),
                        vtype: RegType::REG_BINARY,
                    };
                    approved.set_raw_value(name, &value).unwrap();
                }
                None => approved.delete_value(name).unwrap(),
            }
        };
        assert_eq!(key.state(), OsState::Off);

        key.register().unwrap();
        assert_eq!(key.state(), OsState::On);
        let data: OsString = hkcu.open_subkey(TEST_RUN).unwrap().get_value(name).unwrap();
        let mut want = OsString::from("\"");
        want.push(&exe);
        want.push("\"");
        assert_eq!(data, want, "the value is the quoted path and nothing else");

        // Switched off in Task Manager: off, though the value is there.
        set_switch(Some(3));
        assert_eq!(key.state(), OsState::Off);
        set_switch(Some(2));
        assert_eq!(key.state(), OsState::On);
        set_switch(None);

        // Our value naming another path is not on, and is pointed back at us (the switch is on)...
        let elsewhere = r#""C:\Nowhere\nomo-desktop.exe""#;
        let run = hkcu
            .open_subkey_with_flags(TEST_RUN, KEY_SET_VALUE)
            .unwrap();
        run.set_value(name, &elsewhere).unwrap();
        assert_eq!(key.state(), OsState::Off);
        key.repair_stale_path();
        assert_eq!(key.state(), OsState::On);
        // ... but never against the user's switch.
        run.set_value(name, &elsewhere).unwrap();
        set_switch(Some(3));
        key.repair_stale_path();
        let data: String = hkcu.open_subkey(TEST_RUN).unwrap().get_value(name).unwrap();
        assert_eq!(data, elsewhere);
        set_switch(None);

        key.unregister().unwrap();
        assert_eq!(key.state(), OsState::Off);
        assert!(key.unregister().is_ok(), "nothing left to delete: done");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_same_path_counts() {
        let dir = std::env::temp_dir().join(format!("nomo-runkey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());
        assert!(same_path(&dir, &upper), "case does not matter on Windows");
        assert!(!same_path(&dir, &std::env::temp_dir()));
        assert!(!same_path(&dir.join("missing"), &dir.join("missing")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
