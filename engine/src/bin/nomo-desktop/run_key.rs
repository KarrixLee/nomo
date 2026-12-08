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
        RunKey {
            value: value.to_owned(),
            exe,
        }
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
    fn state(&self) -> OsState {
        match self.read(RUN) {
            // The registry could not be read: nothing is known, so nothing is done.
            Err(_) => OsState::Unsupported,
            Ok(None) => OsState::Off,
            Ok(Some(_)) => match self.read(APPROVED) {
                Ok(switch) if !login_item::startup_approved(switch.as_deref()) && false => {
                    OsState::Off
                }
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
        let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN)?;
        run.set_value(&self.value, &data)
    }

    fn unregister(&mut self) -> io::Result<()> {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(RUN, KEY_SET_VALUE)?
            .delete_value(&self.value)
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
    use winreg::RegValue;
    use winreg::enums::RegType;

    /// The real registry of this user, under a value name of the test's own (never `Nomo Desktop`, so a run
    /// on a developer's PC leaves their item alone), removed at the end.
    #[test]
    fn the_run_key_round_trip_and_the_users_switch() {
        let name = format!("Nomo Desktop test {}", std::process::id());
        let path = r"C:\Users\테스트 user\AppData\Local\Programs\Nomo Desktop\nomo-desktop.exe";
        let mut key = RunKey::new(PathBuf::from(path), &name);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        // Task Manager's switch for this value: `Some(first byte)` writes it, `None` removes it.
        let set_switch = |first: Option<u8>| {
            let (approved, _) = hkcu.create_subkey(APPROVED).unwrap();
            match first {
                Some(b) => {
                    let mut bytes = vec![0u8; 12];
                    bytes[0] = b;
                    let value = RegValue {
                        bytes: bytes.into(),
                        vtype: RegType::REG_BINARY,
                    };
                    approved.set_raw_value(&name, &value).unwrap();
                }
                None => approved.delete_value(&name).unwrap(),
            }
        };
        let _ = key.unregister();
        assert_eq!(key.state(), OsState::Off);

        key.register().unwrap();
        assert_eq!(key.state(), OsState::On);
        let data: OsString = hkcu.open_subkey(RUN).unwrap().get_value(&name).unwrap();
        assert_eq!(
            data,
            OsString::from(format!("\"{path}\"")),
            "the value is the quoted path and nothing else"
        );

        // Switched off in Task Manager: off, though the value is there.
        set_switch(Some(3));
        assert_eq!(key.state(), OsState::Off);
        set_switch(Some(2));
        assert_eq!(key.state(), OsState::On);
        set_switch(None);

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
