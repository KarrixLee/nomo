//! Start at sign-in on Windows (NOM-328): the `Nomo Desktop` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, per user, no admin. Its data is the quoted absolute
//! path of the companion in the install folder (`nomo::desktop::install`) and nothing else: no script, no
//! shell, no launcher. The rule of when to add or remove it is `login_item`'s; this is only the OS side.
//!
//! In-process through `winreg` (a safe API; the FFI stays in the crate), never a `reg.exe` child: a console
//! program writing a Run key is what behaviour engines score as persistence (Bitdefender blocked a
//! shell → cmd → nomo.exe chain on the owner's PC). The user's own switch (Task Manager's Startup tab,
//! Settings > Apps > Startup) lives in `…\Explorer\StartupApproved\Run`; an item switched off there reads as
//! off, so it is never turned on again. One that an uninstall or an unpair took off the list is listed again,
//! still switched off (`restore_off`), so the user can switch it on there.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, RegType};
use winreg::{RegKey, RegValue};

use nomo::base::clock::Clock;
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
        let mut key = Self::installed()?;
        key.repair_stale_path();
        Some(key)
    }

    /// [`Self::for_installed_companion`] without the repair, for the tray icon (NOM-339): it reads the item and
    /// acts only on the user's click; the keeper, which runs the rule, did the repair at start.
    pub fn installed() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let dir = install::windows_install_dir(&process_env)?;
        if !same_path(exe.parent()?, &dir) {
            return None;
        }
        Some(Self::new(exe, ids::WINDOWS_RUN_VALUE, RUN, APPROVED))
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

    /// Listed, and Task Manager's switch reads off; a value deleted in regedit or by a cleaner is not.
    fn switched_off(&self) -> bool {
        matches!(self.read(self.run), Ok(Some(_))) && !self.user_switch_on()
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

    /// Gone from `Run` (an uninstall or an unpair deleted it): the switch first, so the value never lands
    /// switched on, then the value. A `Run` value already there, ours or not, keeps the switch it has.
    fn restore_off(&mut self, saved_switch: Option<&[u8]>) -> io::Result<()> {
        if self.read(self.run)?.is_some() {
            return Ok(());
        }
        // An unpair leaves the user's switch (only `Run` goes): kept exactly as it is.
        let switch = self.read(self.approved)?;
        if login_item::startup_approved(switch.as_deref()) {
            let bytes = login_item::off_switch(saved_switch, Clock::real().now());
            let (approved, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(self.approved)?;
            approved.set_raw_value(
                &self.value,
                &RegValue {
                    bytes: bytes.into(),
                    vtype: RegType::REG_BINARY,
                },
            )?;
        }
        self.register()
    }

    fn unregister(&mut self) -> io::Result<()> {
        // Already gone: `NotFound`, without opening `Run` for writing. The rule counts it as done, and as
        // nothing Nomo deleted (no restore at the next pairing).
        if matches!(self.read(self.run), Ok(None)) {
            return Err(io::ErrorKind::NotFound.into());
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

    /// The tests' keys, one root per test (they run in parallel): never the real `Run` (a write there is what
    /// behaviour engines watch for), removed with everything under them when the test ends, panic or not.
    const TEST_PARENT: &str = r"Software\Nomo";
    const TEST_ROOT: &str = r"Software\Nomo\test";
    const TEST_RUN: &str = r"Software\Nomo\test\Run";
    const TEST_APPROVED: &str = r"Software\Nomo\test\StartupApproved\Run";
    const RESTORE_ROOT: &str = r"Software\Nomo\test-restore";
    const RESTORE_RUN: &str = r"Software\Nomo\test-restore\Run";
    const RESTORE_APPROVED: &str = r"Software\Nomo\test-restore\StartupApproved\Run";
    const MENU_ROOT: &str = r"Software\Nomo\test-menu";
    const MENU_RUN: &str = r"Software\Nomo\test-menu\Run";
    const MENU_APPROVED: &str = r"Software\Nomo\test-menu\StartupApproved\Run";

    struct RemoveTestKeys(&'static str);

    impl Drop for RemoveTestKeys {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let _ = hkcu.delete_subkey_all(self.0);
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
        let _cleanup = RemoveTestKeys(TEST_ROOT);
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
        assert!(
            matches!(key.unregister(), Err(e) if e.kind() == io::ErrorKind::NotFound),
            "nothing left to delete"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// NOM-332, the owner's PC: switched off in Task Manager, `uninstall`, reinstall. The reinstall lists the item
    /// again, switched off with the user's exact bytes (Task Manager shows it Disabled, and Enabling it there is
    /// respected); an old uninstall that saved nothing gets `03` + now; an unpair's leftover switch is kept as it
    /// is; a value already listed keeps its own switch; it never lands switched on; and a value an antivirus
    /// deleted is never put back.
    #[test]
    fn a_turned_off_item_is_listed_again_switched_off() {
        let _cleanup = RemoveTestKeys(RESTORE_ROOT);
        let dir = std::env::temp_dir().join(format!("nomo-runkey-restore {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("nomo-desktop.exe");
        std::fs::write(&exe, b"").unwrap();
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let paths = nomo::base::paths::StatePaths::at(&state);
        let name = "Nomo Desktop";
        let mut key = RunKey::new(exe, name, RESTORE_RUN, RESTORE_APPROVED);
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (approved, _) = hkcu.create_subkey(RESTORE_APPROVED).unwrap();
        let set = |bytes: &[u8]| {
            let value = RegValue {
                bytes: bytes.into(),
                vtype: RegType::REG_BINARY,
            };
            approved.set_raw_value(name, &value).unwrap();
        };
        let switch = |key: &RunKey| key.read(RESTORE_APPROVED).unwrap();
        let users = [
            3_u8, 0, 0, 0, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0x01,
        ];

        // Installed, paired, on; the user switches it off in Task Manager.
        login_item::sync(&paths, true, &mut key);
        assert_eq!(key.state(), OsState::On);
        set(&users);
        // `uninstall` (setup/windows.rs): the switch read first, both values deleted, the "off" recorded.
        let read = key.read(RESTORE_APPROVED).unwrap();
        key.unregister().unwrap();
        approved.delete_value(name).unwrap();
        login_item::on_uninstall(&paths, read.as_deref());
        // Reinstalled: listed again, switched off, with the same bytes.
        login_item::sync(&paths, true, &mut key);
        assert!(key.names_this_exe());
        assert_eq!(switch(&key).as_deref(), Some(users.as_slice()));
        assert_eq!(key.state(), OsState::Off);
        assert_eq!(
            login_item::report(&paths),
            login_item::Report::TurnedOffInOs
        );
        // An upgrade over it touches nothing.
        login_item::sync(&paths, true, &mut key);
        assert_eq!(switch(&key).as_deref(), Some(users.as_slice()));
        // Enabled in Task Manager: on, and the record follows.
        set(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        login_item::sync(&paths, true, &mut key);
        assert_eq!(key.state(), OsState::On);
        assert_eq!(login_item::report(&paths), login_item::Report::On);

        // An uninstall from before the fix saved nothing: `03` + now (a FILETIME within a minute).
        key.unregister().unwrap();
        approved.delete_value(name).unwrap();
        key.restore_off(None).unwrap();
        let written = switch(&key).unwrap();
        assert_eq!(written.len(), 12);
        assert_eq!(written.get(..4), Some([3_u8, 0, 0, 0].as_slice()));
        let ticks = u64::from_le_bytes(written.get(4..).unwrap().try_into().unwrap());
        let now = login_item::off_switch(None, Clock::real().now());
        let now = u64::from_le_bytes(now.get(4..).unwrap().try_into().unwrap());
        assert!(now.abs_diff(ticks) < 600_000_000, "{ticks} vs {now}");
        assert_eq!(key.state(), OsState::Off);

        // An unpair deletes only `Run`: the user's switch is kept exactly, whatever was saved.
        key.unregister().unwrap();
        set(&users);
        key.restore_off(Some(&[7, 0, 0, 0])).unwrap();
        assert_eq!(switch(&key).as_deref(), Some(users.as_slice()));
        // `restore_off` itself never leaves a gone item switched on, whatever it is handed (the rule calls it
        // only after Nomo removed the value).
        key.unregister().unwrap();
        set(&[2, 0, 0, 0]);
        key.restore_off(Some(&[2, 0, 0, 0])).unwrap();
        assert!(!login_item::startup_approved(switch(&key).as_deref()));
        assert_eq!(key.state(), OsState::Off);
        // An antivirus (or the user) deletes the value of an item recorded on: the next start records it off and
        // writes nothing back, again and again.
        std::fs::write(paths.login_item(), "on").unwrap();
        key.unregister().unwrap();
        approved.delete_value(name).unwrap();
        for _ in 0..3 {
            login_item::sync(&paths, true, &mut key);
        }
        assert_eq!(key.read(RESTORE_RUN).unwrap(), None);
        assert_eq!(switch(&key), None);
        assert_eq!(
            login_item::report(&paths),
            login_item::Report::TurnedOffInOs
        );
        // Setup after an older uninstall (turned off, nothing saved): one restore, `03` + now.
        login_item::on_setup(&paths);
        login_item::sync(&paths, true, &mut key);
        assert!(key.names_this_exe());
        assert_eq!(switch(&key).and_then(|s| s.first().copied()), Some(3));
        assert!(!paths.login_item_switch().exists());
        // Listed already, even naming another path: left as it is.
        let elsewhere = r#""C:\Nowhere\nomo-desktop.exe""#;
        hkcu.open_subkey_with_flags(RESTORE_RUN, KEY_SET_VALUE)
            .unwrap()
            .set_value(name, &elsewhere)
            .unwrap();
        approved.delete_value(name).unwrap();
        key.restore_off(Some(&users)).unwrap();
        assert_eq!(switch(&key), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// NOM-339, the tray menu on the real registry API: Task Manager's switch shows at once (before a sync
    /// records it), nothing Nomo does switches it back on, and the menu's "off" removes the Run value now.
    #[test]
    fn the_menu_shows_task_managers_switch_and_its_off_removes_the_run_value() {
        use nomo::desktop::menu::{Login, login_shown, set_login};
        let _cleanup = RemoveTestKeys(MENU_ROOT);
        let dir = std::env::temp_dir().join(format!("nomo-runkey-menu {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("nomo-desktop.exe");
        std::fs::write(&exe, b"").unwrap();
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let paths = nomo::base::paths::StatePaths::at(&state);
        let name = "Nomo Desktop";
        let mut key = RunKey::new(exe, name, MENU_RUN, MENU_APPROVED);
        let (approved, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(MENU_APPROVED)
            .unwrap();
        let switch = |first: u8| {
            let mut bytes = vec![0_u8; 12];
            bytes[0] = first;
            let value = RegValue {
                bytes: bytes.into(),
                vtype: RegType::REG_BINARY,
            };
            approved.set_raw_value(name, &value).unwrap();
        };
        let shown =
            |key: &RunKey| login_shown(login_item::report(&paths), key.state(), key.switched_off());

        login_item::sync(&paths, true, &mut key);
        assert_eq!(shown(&key), Login::On);
        switch(3);
        assert_eq!(
            login_item::report(&paths),
            login_item::Report::On,
            "the record is behind"
        );
        assert_eq!(shown(&key), Login::TurnedOffInOs, "shown at once");
        login_item::sync(&paths, true, &mut key);
        assert_eq!(
            key.read(MENU_APPROVED)
                .unwrap()
                .and_then(|s| s.first().copied()),
            Some(3),
            "never switched back on"
        );
        assert_eq!(shown(&key), Login::TurnedOffInOs);

        // Switched on again in Task Manager; then off from the menu: the value goes, and the companion quits.
        switch(2);
        assert_eq!(shown(&key), Login::On);
        assert!(set_login(&paths, false, true, &mut key).unwrap());
        assert_eq!(key.read(MENU_RUN).unwrap(), None);
        assert_eq!(shown(&key), Login::Off);

        // On again from the menu; then the value is deleted in regedit (Task Manager's switch on): plain off,
        // never "turned off in Windows Settings", never added back by a sync, and back on a click.
        assert!(!set_login(&paths, true, true, &mut key).unwrap());
        assert_eq!(shown(&key), Login::On);
        let delete_run_value = || {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey_with_flags(MENU_RUN, KEY_SET_VALUE)
                .and_then(|run| run.delete_value(name))
                .unwrap();
        };
        delete_run_value();
        assert_eq!(shown(&key), Login::Off, "gone, not switched off");
        login_item::sync(&paths, true, &mut key);
        assert_eq!(
            key.read(MENU_RUN).unwrap(),
            None,
            "a sync never adds it back"
        );
        assert_eq!(shown(&key), Login::Off);
        assert!(!set_login(&paths, true, true, &mut key).unwrap());
        assert!(
            key.read(MENU_RUN).unwrap().is_some(),
            "the click adds it back"
        );
        assert_eq!(shown(&key), Login::On);

        // Switched off in Task Manager, then the value deleted: Task Manager's "off" outlives the value, so
        // the click adds it back still switched off.
        switch(3);
        delete_run_value();
        assert_eq!(shown(&key), Login::Off);
        assert!(!set_login(&paths, true, true, &mut key).unwrap());
        assert_eq!(shown(&key), Login::TurnedOffInOs);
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
