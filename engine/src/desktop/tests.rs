//! The companion lock across processes, the login-item rule, and the companion's names.

use super::login_item::{self, Action, LoginItemOs, OsState, Report, decide};
use super::*;
use crate::base::fsx::testdir::TestDir;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};

// ---- the companion lock ---------------------------------------------------------------------------------

const HOLDER: &str = "NOMO_TEST_COMPANION_HOLDER";
const HELD: &str = "nomo-test-companion-held";
const HOLDER_TEST: &str = "desktop::tests::companion_alive_follows_the_holding_process";

/// Another process (this test binary run again) that claims the companion slot, says so, and holds it until
/// its stdin closes or it is killed.
fn start_holder(root: &Path) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HOLDER_TEST, "--nocapture", "--test-threads=1"])
        .env(HOLDER, root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        lines.any(|l| l.is_ok_and(|l| l == HELD)),
        "the holder never claimed"
    );
    // Keep reading what it prints after (the test harness's lines): a closed pipe would fail its writes.
    std::thread::spawn(move || lines.for_each(drop));
    child
}

/// Companion alive, companion gone (quit), companion killed hard: `companion_alive` answers from the OS lock
/// alone, and a second companion is refused while one runs.
#[test]
fn companion_alive_follows_the_holding_process() {
    if let Some(root) = crate::base::paths::process_env(HOLDER) {
        let paths = StatePaths::at(PathBuf::from(root));
        let claim = claim_companion(&paths);
        assert!(claim.is_ok(), "the holder's claim");
        let mut out = std::io::stdout();
        out.write_all(format!("\n{HELD}\n").as_bytes()).unwrap();
        out.flush().unwrap();
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        return;
    }
    let dir = TestDir::new("companion-lock");
    let paths = StatePaths::at(dir.path());
    assert!(!companion_alive(&paths), "no lock file: none runs");
    assert!(
        !paths.companion_lock().exists(),
        "asking never creates the file"
    );
    assert_eq!(running(&paths), None);

    // Alive: another process holds it. It wrote its pidfile; a second companion (this build) is refused.
    let mut holder = start_holder(dir.path());
    assert!(companion_alive(&paths));
    let pid = running(&paths).flatten().map(|p| p.pid.0);
    assert_eq!(pid, Some(holder.id()));
    // This holder is the test binary, so not a live `nomo-desktop` by its name: the lock is waited for, at the
    // bound (the real companion's "kept" and takeover cases run the built binaries, tests/companion.rs).
    assert_eq!(
        claim_companion(&paths).err(),
        Some(NoClaim::StillHeld),
        "the lock stays held: no second companion"
    );
    // Gone: it quit.
    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
    assert!(!companion_alive(&paths), "quit: the OS let go of the lock");
    assert_eq!(running(&paths), None, "a stale pidfile is not a companion");

    // Killed hard (SIGKILL / TerminateProcess): no code of its own ran, the OS still lets go.
    let mut holder = start_holder(dir.path());
    assert!(companion_alive(&paths));
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(
        !companion_alive(&paths),
        "killed hard: the lock went with it"
    );

    // And now the slot is free for us.
    let claim = claim_companion(&paths);
    assert!(claim.is_ok());
    assert_eq!(
        running(&paths).flatten().map(|p| p.pid),
        Some(Pid::current())
    );
}

/// A live companion whose pidfile names an OLDER version is not ours to keep out: the takeover asks it to stop
/// only when its command line names Nomo Desktop, so a stranger's pid is never signalled.
#[cfg(unix)]
#[test]
fn a_takeover_never_signals_a_process_that_is_not_nomo_desktop() {
    let dir = TestDir::new("companion-takeover");
    let paths = StatePaths::at(dir.path());
    let mut holder = start_holder(dir.path());
    // The holder is this test binary, not `nomo-desktop`, but claims to be an older companion.
    std::fs::write(paths.companion_pid(), format!("{} 0.0.1", holder.id())).unwrap();
    assert_eq!(claim_companion(&paths).err(), Some(NoClaim::StillHeld));
    assert!(
        holder.try_wait().unwrap().is_none(),
        "not signalled: its argv does not name nomo-desktop"
    );
    drop(holder.stdin.take());
    assert!(holder.wait().unwrap().success());
}

/// Only an executable named exactly `nomo-desktop` is a companion; a process that merely mentions the name
/// (an editor with the file open, `grep nomo-desktop`) never is.
#[test]
fn a_companion_is_known_by_its_executable_name() {
    let exe = format!("nomo-desktop{}", std::env::consts::EXE_SUFFIX);
    assert!(names_nomo_desktop(&format!(
        "/Applications/Nomo.app/Contents/MacOS/{exe}"
    )));
    assert!(names_nomo_desktop(&format!("/tmp/x/{exe}")));
    assert!(!names_nomo_desktop("/usr/bin/vim /src/bin/nomo-desktop.rs"));
    assert!(!names_nomo_desktop("grep nomo-desktop"));
    assert!(!names_nomo_desktop("/tmp/nomo-desktop-old"));
}

#[test]
fn the_engine_is_found_beside_the_companion() {
    let exe = Path::new("/Applications/Nomo.app/Contents/MacOS/nomo-desktop");
    assert_eq!(
        engine_beside(exe),
        Some(PathBuf::from(format!(
            "/Applications/Nomo.app/Contents/MacOS/nomo{}",
            std::env::consts::EXE_SUFFIX
        )))
    );
}

#[test]
fn the_companion_names() {
    assert_eq!(ids::APP_NAME, "Nomo");
    assert_eq!(ids::BINARY_NAME, "nomo-desktop");
    assert!(!ids::BINARY_NAME.contains(' '));
    assert_eq!(ids::MACOS_APP_BUNDLE, format!("{}.app", ids::APP_NAME));
    assert_eq!(
        ids::WINDOWS_INSTALL_DIR,
        format!(r"Programs\{}", ids::APP_NAME)
    );
    assert_eq!(ids::WINDOWS_RUN_VALUE, ids::APP_NAME);
    // Its own identity: not the iOS app's, not the engine's signing identifier.
    assert_eq!(ids::BUNDLE_ID, "gg.nomo.desktop");
    let signing = include_str!("../../../tools/sign-macos.sh");
    assert!(signing.contains("BUNDLE_ID=\"gg.nomo.engine\""));
    // The release's Nomo.app (NOM-341) carries these same names.
    assert!(signing.contains(&format!("APP_NAME=\"{}\"", ids::APP_NAME)));
    assert!(signing.contains(&format!("APP_ID=\"{}\"", ids::BUNDLE_ID)));
    // The dmg (NOM-398): its volume (sign-macos.sh's `-volname "$APP_NAME"`, and the layout's, which the
    // background alias names) and the icon it places.
    assert!(signing.contains("-volname \"$APP_NAME\""));
    assert!(
        include_str!("../../../installer/macos/layout.sh")
            .contains(&format!(" {} \"$WORK/layout.dmg\"", ids::APP_NAME))
    );
    assert!(
        include_str!("../../../installer/macos/check-layout.py")
            .contains(&format!("alias.volume.name, \"{}\"", ids::APP_NAME))
    );
    assert!(
        include_str!("../../../installer/macos/settings.py")
            .contains(&format!("APP = \"{}\"", ids::MACOS_APP_BUNDLE))
    );
    // The Windows installer (NOM-341): the name in Settings > Apps and Start, and the engine's own folder.
    let iss = include_str!("../../../installer/windows/nomo-desktop.iss");
    for line in [
        format!("AppName={}", ids::APP_NAME),
        format!("UninstallDisplayName={}", ids::APP_NAME),
        format!(
            r"DefaultDirName={{localappdata}}\{}",
            ids::WINDOWS_INSTALL_DIR
        ),
        format!(r#"Name: "{{autoprograms}}\{}""#, ids::APP_NAME),
    ] {
        assert!(iss.lines().any(|l| l.starts_with(&line)), "{line}");
    }
    assert!(signing.contains(&format!(
        "<key>CFBundleExecutable</key>\n\t<string>{}</string>",
        ids::BINARY_NAME
    )));
    assert_ne!(ids::BUNDLE_ID, "gg.nomo.engine");
    assert_ne!(ids::BUNDLE_ID, "karrix.api-status");
}

// ---- the login-item rule ------------------------------------------------------------------------------

#[test]
fn the_login_item_rule() {
    use Action::{Nothing, Register, RestoreOff, Unregister};
    use OsState::{NeedsApproval, Off, On, Unsupported};
    // (paired, opted_out, added, os) → action
    let cases = [
        // Paired, wanted: added once.
        ((true, false, false, Off), Register),
        ((true, false, false, On), Nothing),
        ((true, false, true, On), Nothing),
        ((true, false, true, NeedsApproval), Nothing),
        // Nomo added it, the OS or the user turned it off: never turned on; listed again switched off only when
        // Nomo itself removed it (`sync` checks the marker; Windows; a no-op elsewhere).
        ((true, false, true, Off), RestoreOff),
        // Opted out: removed, never added.
        ((true, true, false, On), Unregister),
        ((true, true, true, NeedsApproval), Unregister),
        ((true, true, false, Off), Nothing),
        // Unpaired: removed at the next start, even when the user switched it off (it is still Nomo's).
        ((false, false, true, On), Unregister),
        ((false, false, true, Off), Unregister),
        ((true, true, true, Off), Unregister),
        ((false, false, false, Off), Nothing),
        // No login item on this system: nothing, ever.
        ((true, false, false, Unsupported), Nothing),
        ((false, false, true, Unsupported), Nothing),
    ];
    for ((paired, opted_out, added, os), want) in cases {
        assert_eq!(
            decide(paired, opted_out, added, os),
            want,
            "{paired} {opted_out} {added} {os:?}"
        );
    }
}

/// The OS, faked: `allow` decides what a registered item reports.
#[derive(Debug)]
struct FakeOs {
    state: OsState,
    allow: OsState,
    calls: Vec<&'static str>,
}

impl LoginItemOs for FakeOs {
    fn state(&self) -> OsState {
        self.state
    }
    fn register(&mut self) -> std::io::Result<()> {
        self.calls.push("register");
        self.state = self.allow;
        Ok(())
    }
    fn unregister(&mut self) -> std::io::Result<()> {
        self.calls.push("unregister");
        self.state = OsState::Off;
        Ok(())
    }
}

#[test]
fn sync_follows_the_rule_and_survives_what_the_user_did() {
    let dir = TestDir::new("login-item");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::On,
        calls: Vec::new(),
    };
    assert_eq!(login_item::report(&paths), Report::Unknown);
    // Paired: added once, and remembered.
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(login_item::report(&paths), Report::On);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"], "already on: nothing");
    // The user turns it off in System Settings: never re-added, and status says where it was turned off.
    os.state = OsState::Off;
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    // ... until they turn it on in Nomo.
    login_item::set_wanted(&paths, true).unwrap();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register", "register"]);
    assert_eq!(login_item::report(&paths), Report::On);
    // The opt-out: removed, and it sticks (the file lives in the state folder, not in the app).
    login_item::set_wanted(&paths, false).unwrap();
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register", "register", "unregister"]);
    assert_eq!(login_item::report(&paths), Report::OptedOut);
    // Unpaired: the next start removes it, and a new pairing adds it again.
    login_item::set_wanted(&paths, true).unwrap();
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, false, &mut os);
    assert_eq!(
        os.calls,
        [
            "register",
            "register",
            "unregister",
            "register",
            "unregister"
        ]
    );
    assert_eq!(login_item::report(&paths), Report::Unknown);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls.last(), Some(&"register"));
    // Switched off in the OS, then unpaired: removed all the same, but the user's "off" is remembered, so the
    // next pairing never turns it on (Windows lists it again switched off, `restore_off`, a no-op here).
    os.state = OsState::Off;
    login_item::sync(&paths, true, &mut os);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    let before = os.calls.len();
    login_item::sync(&paths, false, &mut os);
    assert_eq!(os.calls.get(before), Some(&"unregister"));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    let before = os.calls.len();
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(
        os.calls.len(),
        before,
        "re-added after the user turned it off"
    );
    // Turned back ON in Task Manager / System Settings: on again (nothing registered), and an unpair then
    // forgets it.
    os.state = OsState::On;
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls.len(), before);
    assert_eq!(login_item::report(&paths), Report::On);
    login_item::sync(&paths, false, &mut os);
    assert_eq!(login_item::report(&paths), Report::Unknown);
    // "Requires approval" is remembered as such.
    let mut waiting = FakeOs {
        state: OsState::Off,
        allow: OsState::NeedsApproval,
        calls: Vec::new(),
    };
    let dir = TestDir::new("login-item-approval");
    let paths = StatePaths::at(dir.path());
    login_item::sync(&paths, true, &mut waiting);
    assert_eq!(login_item::report(&paths), Report::NeedsApproval);
}

/// An item the user already deleted is the user's "off" too: unpairing finds nothing to remove and keeps the
/// record, so a new pairing never turns it on.
#[test]
fn an_item_the_user_deleted_stays_off_after_unpair() {
    #[derive(Debug)]
    struct Gone;
    impl LoginItemOs for Gone {
        fn state(&self) -> OsState {
            OsState::Off
        }
        fn register(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn unregister(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }
    let dir = TestDir::new("login-item-gone");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "on").unwrap();
    login_item::sync(&paths, false, &mut Gone);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
}

/// Windows' way back (`reset`): only the user's turned-off record is forgotten, so the next sync adds the item
/// again; Nomo's own opt-out and an item that is on are left as they are.
#[test]
fn the_way_back_forgets_only_the_turned_off_record() {
    let dir = TestDir::new("login-item-way-back");
    let paths = StatePaths::at(dir.path());
    assert!(!login_item::forget_turned_off(&paths), "nothing recorded");
    std::fs::write(paths.login_item(), "on").unwrap();
    assert!(!login_item::forget_turned_off(&paths));
    assert_eq!(login_item::report(&paths), Report::On);
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    assert!(login_item::forget_turned_off(&paths));
    assert_eq!(login_item::report(&paths), Report::Unknown);
    // ... and the next sync adds it again, once, with the user's switch as they left it (off here).
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::Off,
        calls: Vec::new(),
    };
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert!(paths.login_item().exists());
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    // Nomo's own opt-out is not the OS's "off": it stays, while the record still goes.
    std::fs::write(paths.no_login_item(), "").unwrap();
    assert!(login_item::forget_turned_off(&paths));
    assert!(!paths.login_item().exists());
    assert_eq!(login_item::report(&paths), Report::OptedOut);
}

/// Windows: install, uninstall (it deletes the Run value and forgets Nomo's `on`), reinstall: the item is added
/// again. Without the forget, the reinstall's sync read "Nomo added it, the OS says off" as the user's own
/// "off": recorded `turned-off`, never re-added, and `status` blamed Task Manager. A `turned-off` the user set
/// survives the same round trip.
#[test]
fn uninstall_then_reinstall_adds_the_item_again_and_keeps_the_users_off() {
    for allow in [OsState::On, OsState::NeedsApproval] {
        let dir = TestDir::new("login-item-reinstall");
        let paths = StatePaths::at(dir.path());
        let mut os = FakeOs {
            state: OsState::Off,
            allow,
            calls: Vec::new(),
        };
        login_item::sync(&paths, true, &mut os);
        assert_eq!(os.calls, ["register"]);
        // `uninstall`: Nomo Desktop stopped, the Run value deleted in-process, Nomo's record forgotten.
        os.state = OsState::Off;
        assert!(login_item::forget_added(&paths), "{allow:?}");
        assert_eq!(login_item::report(&paths), Report::Unknown);
        // Reinstalled, still paired: the companion's first sync adds it again.
        login_item::sync(&paths, true, &mut os);
        assert_eq!(os.calls, ["register", "register"], "{allow:?}");
        assert_ne!(login_item::report(&paths), Report::TurnedOffInOs);
    }

    let dir = TestDir::new("login-item-reinstall-off");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    assert!(!login_item::forget_added(&paths));
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::On,
        calls: Vec::new(),
    };
    login_item::sync(&paths, true, &mut os);
    assert!(os.calls.is_empty(), "the user's off survives a reinstall");
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    std::fs::remove_file(paths.login_item()).unwrap();
    assert!(!login_item::forget_added(&paths), "nothing recorded at all");
}

/// The user switched the item off in Task Manager while Nomo Desktop ran, and no sync recorded it (the record
/// still says `on`): uninstall reads the switch before deleting it and records `turned-off`, so the reinstall
/// never turns it back on. A switch that is on (or never touched) is Nomo's `on`, forgotten.
#[test]
fn an_off_switch_no_sync_recorded_survives_uninstall_and_reinstall() {
    let dir = TestDir::new("login-item-uninstall-switch");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "on").unwrap();
    login_item::on_uninstall(&paths, Some(&[3, 0, 0, 0]));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::On,
        calls: Vec::new(),
    };
    login_item::sync(&paths, true, &mut os);
    assert!(
        os.calls.is_empty(),
        "re-added after the user switched it off"
    );

    for switch in [Some([2_u8, 0, 0, 0].as_slice()), Some(&[]), None] {
        std::fs::write(paths.login_item(), "on").unwrap();
        login_item::on_uninstall(&paths, switch);
        assert_eq!(login_item::report(&paths), Report::Unknown, "{switch:?}");
    }
    // Recorded off, then switched back on in Task Manager before any sync saw it: the latest choice, on, wins,
    // so the reinstall adds it on. With no switch at all, the recorded "off" stays.
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    login_item::on_uninstall(&paths, Some(&[2, 0, 0, 0]));
    assert_eq!(login_item::report(&paths), Report::Unknown);
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    login_item::on_uninstall(&paths, None);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    // The way back and Nomo's own switch drop a saved switch with the record.
    std::fs::write(paths.login_item_switch(), "03").unwrap();
    assert!(login_item::forget_turned_off(&paths));
    assert!(!paths.login_item_switch().exists());
    std::fs::write(paths.login_item_switch(), "03").unwrap();
    login_item::set_wanted(&paths, true).unwrap();
    assert!(!paths.login_item_switch().exists());
}

/// The companion syncs at start and on a change of pairing or of Nomo's record, never at every helper start:
/// a refused register (an antivirus, a policy) is not retried by a helper crashing in a loop, and `reset`'s
/// forgetting the user's "off" still brings a sync.
#[test]
fn the_companion_syncs_only_on_a_change() {
    #[derive(Debug, Default)]
    struct Refusing {
        registers: usize,
    }
    impl LoginItemOs for Refusing {
        fn state(&self) -> OsState {
            OsState::Off
        }
        fn register(&mut self) -> std::io::Result<()> {
            self.registers += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
        fn unregister(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let dir = TestDir::new("login-item-gate");
    let paths = StatePaths::at(dir.path());
    let mut os = Refusing::default();
    let mut gate = login_item::SyncOnChange::default();
    assert!(
        gate.sync(&paths, true, &mut os),
        "the first look always syncs"
    );
    for _ in 0..5 {
        assert!(!gate.sync(&paths, true, &mut os), "nothing changed");
    }
    assert_eq!(os.registers, 1, "a refused register was retried");
    // A change of pairing syncs again.
    assert!(gate.sync(&paths, false, &mut os));
    assert!(gate.sync(&paths, true, &mut os));
    assert_eq!(os.registers, 2);
    // `reset` forgetting the user's "off" syncs again (and its own write is not a change).
    let mut fake = FakeOs {
        state: OsState::Off,
        allow: OsState::Off,
        calls: Vec::new(),
    };
    assert!(gate.sync(&paths, false, &mut fake));
    assert!(gate.sync(&paths, true, &mut fake));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert!(!gate.sync(&paths, true, &mut fake));
    assert!(login_item::forget_turned_off(&paths));
    assert!(gate.sync(&paths, true, &mut fake));
    assert!(!gate.sync(&paths, true, &mut fake));
    assert_eq!(fake.calls, ["register", "register"]);
}

/// An OS that leaves a just-added item off (Windows with the user's `StartupApproved` switch still off) is
/// recorded as off at once, so the item is added once and never again at each start.
#[test]
fn an_item_the_os_keeps_off_is_added_once() {
    let dir = TestDir::new("login-item-kept-off");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::Off,
        calls: Vec::new(),
    };
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
}

#[test]
fn an_os_without_login_items_records_nothing() {
    let dir = TestDir::new("login-item-none");
    let paths = StatePaths::at(dir.path());
    login_item::sync(&paths, true, &mut login_item::Unsupported);
    assert!(!paths.login_item().exists());
    assert_eq!(login_item::report(&paths), Report::Unknown);
}

/// Task Manager's Startup switch (NOM-328): first byte even = on, odd = off; no value = never touched = on.
#[test]
fn the_startup_approved_switch() {
    let on = |bytes: &[u8]| login_item::startup_approved(Some(bytes));
    assert!(on(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(on(&[6, 0, 0, 0]));
    assert!(!on(&[
        3, 0, 0, 0, 0x66, 0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 1
    ]));
    assert!(!on(&[7, 0, 0, 0]));
    assert!(on(&[]), "an empty value: allowed");
    assert!(login_item::startup_approved(None), "no value: allowed");
}

/// The OS side of a restore, faked: what `restore_off` was handed, and what it leaves.
#[derive(Debug, Default)]
struct Restoring {
    on: bool,
    registered: usize,
    restored: Vec<Option<Vec<u8>>>,
}

impl LoginItemOs for Restoring {
    fn state(&self) -> OsState {
        if self.on { OsState::On } else { OsState::Off }
    }
    fn register(&mut self) -> std::io::Result<()> {
        self.registered += 1;
        self.on = true;
        Ok(())
    }
    fn unregister(&mut self) -> std::io::Result<()> {
        self.on = false;
        Ok(())
    }
    fn restore_off(&mut self, saved_switch: Option<&[u8]>) -> std::io::Result<()> {
        self.restored.push(saved_switch.map(<[u8]>::to_vec));
        Ok(())
    }
}

/// NOM-332, the owner's PC: switched off in Task Manager, uninstalled, reinstalled. Uninstall saves the switch's
/// exact bytes (the marker that Nomo removed it); the reinstall's sync hands them to `restore_off` (the Run value
/// back, switched off), never registers it on, and drops the marker. Turned on in Task Manager afterwards, the
/// record follows.
#[test]
fn uninstall_while_off_then_reinstall_restores_the_same_switch() {
    let dir = TestDir::new("login-item-restore");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "on").unwrap();
    let switch = [
        7_u8, 0, 0, 0, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0x01,
    ];
    login_item::on_uninstall(&paths, Some(&switch));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert!(paths.login_item_switch().exists());
    let mut os = Restoring::default();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.restored, [Some(switch.to_vec())]);
    assert_eq!(os.registered, 0, "turned on against the user's switch");
    assert!(!paths.login_item_switch().exists(), "the OS holds it again");
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    // Restored once: later starts leave the OS alone.
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.restored.len(), 1);
    // Switched on in Task Manager: on, and Nomo's record follows.
    os.on = true;
    login_item::sync(&paths, true, &mut os);
    assert_eq!(login_item::report(&paths), Report::On);
    assert_eq!(os.registered, 0);

    // An uninstall from before the fix saved nothing: nothing happens on its own, but setup (the user
    // reinstalling) marks it once, and the restore gets an empty marker (`03` + now).
    let dir = TestDir::new("login-item-restore-old");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    let mut os = Restoring::default();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(
        os.restored.len(),
        0,
        "restored with no sign Nomo removed it"
    );
    login_item::on_setup(&paths);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.restored, [Some(Vec::new())]);
    login_item::on_setup(&paths);
    assert!(paths.login_item_switch().exists(), "setup marks again");
    // A marker that does not parse is a marker with nothing saved.
    std::fs::write(paths.login_item_switch(), "not hex").unwrap();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.restored, [Some(Vec::new()), None]);
    // Setup keeps a marker that holds the user's bytes; it marks only a turned-off record.
    let bytes = "070000000000000000000000";
    std::fs::write(paths.login_item_switch(), bytes).unwrap();
    login_item::on_setup(&paths);
    assert_eq!(
        std::fs::read_to_string(paths.login_item_switch()).unwrap(),
        bytes
    );
    std::fs::remove_file(paths.login_item_switch()).unwrap();
    std::fs::write(paths.login_item(), "on").unwrap();
    login_item::on_setup(&paths);
    assert!(!paths.login_item_switch().exists());

    // Enabled, uninstalled, reinstalled: added again, on, nothing saved or restored.
    let dir = TestDir::new("login-item-restore-on");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "on").unwrap();
    std::fs::write(paths.login_item_switch(), "03").unwrap();
    login_item::on_uninstall(&paths, Some(&[2, 0, 0, 0]));
    assert!(
        !paths.login_item_switch().exists(),
        "a stale saved switch goes"
    );
    let mut os = Restoring::default();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.registered, 1);
    assert_eq!(os.restored.len(), 0, "restored an item that was on");
    assert_eq!(login_item::report(&paths), Report::On);

    // A turned-off record with no switch left at uninstall: still Nomo's removal, marked empty.
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    login_item::on_uninstall(&paths, None);
    assert_eq!(
        std::fs::read_to_string(paths.login_item_switch()).unwrap(),
        ""
    );
}

/// An antivirus, a cleaner or the user deletes the Run value Nomo added: Nomo Desktop's next start reads off
/// and records it, and writes nothing (putting back what an antivirus removed is the persistence pattern a
/// behaviour engine scores). An unpair that deletes a switched-off value is Nomo's own removal: the next
/// pairing lists it again, off; one that found nothing to delete is not.
#[test]
fn only_what_nomo_removed_is_listed_again() {
    let dir = TestDir::new("login-item-av");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "on").unwrap();
    let mut os = Restoring::default();
    for _ in 0..3 {
        login_item::sync(&paths, true, &mut os);
    }
    assert_eq!((os.registered, os.restored.len()), (0, 0));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert!(!paths.login_item_switch().exists());
    // Unpaired: a switched-off value Nomo deletes is marked, and the next pairing lists it again, off.
    let dir = TestDir::new("login-item-unpair");
    let paths = StatePaths::at(dir.path());
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    let mut os = Restoring::default();
    login_item::sync(&paths, false, &mut os);
    assert_eq!(
        std::fs::read_to_string(paths.login_item_switch()).unwrap(),
        ""
    );
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.restored, [Some(Vec::new())]);
    assert!(!paths.login_item_switch().exists());
    // Unpaired again with the value already gone (deleted by someone else): nothing to delete, no mark.
    let mut gone = GoneOff;
    login_item::sync(&paths, false, &mut gone);
    assert!(!paths.login_item_switch().exists());
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
}

/// Off, and nothing there to delete.
#[derive(Debug)]
struct GoneOff;

impl LoginItemOs for GoneOff {
    fn state(&self) -> OsState {
        OsState::Off
    }
    fn register(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn unregister(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::NotFound.into())
    }
}

/// The switch a restore writes: the user's own when it is Task Manager's 12 bytes reading off, else
/// `03 00 00 00` and now as a FILETIME (little-endian 100 ns ticks since 1601), what Task Manager writes. Never
/// one that reads on.
#[test]
fn the_restored_switch_always_reads_off() {
    use crate::base::clock::UnixMillis;
    let mine = [3_u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(login_item::off_switch(Some(&mine), UnixMillis(0)), mine);
    // 2026-12-10T00:00:00Z.
    let now = UnixMillis(1_796_860_800_000);
    let ticks = 1_796_860_800_000_u64 * 10_000 + 116_444_736_000_000_000;
    let mut want = vec![3_u8, 0, 0, 0];
    want.extend_from_slice(&ticks.to_le_bytes());
    for saved in [
        None,
        Some([2_u8, 0, 0, 0].as_slice()),
        Some(&[6]),
        Some(&[3, 0, 0, 0]),
        Some(&[]),
    ] {
        let switch = login_item::off_switch(saved, now);
        assert_eq!(switch, want, "{saved:?}");
        assert!(!login_item::startup_approved(Some(&switch)));
    }
}

/// The menu's "Start at login" (NOM-339): off removes the OS item at once and, on Windows, asks the companion
/// to quit; on again adds it back. Nothing here ever writes the user's own switch.
#[test]
fn the_menus_login_switch_removes_the_item_and_stops_the_companion_on_windows() {
    let dir = TestDir::new("menu-login");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeOs {
        state: OsState::Off,
        allow: OsState::On,
        calls: Vec::new(),
    };
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.state, OsState::On);

    let quit = super::menu::set_login(&paths, false, true, &mut os).unwrap();
    assert_eq!(os.calls, ["register", "unregister"]);
    assert_eq!(
        os.state,
        OsState::Off,
        "the item is gone now, not at the next start"
    );
    assert_eq!(login_item::report(&paths), Report::OptedOut);
    assert_eq!(quit, cfg!(windows), "Windows quits; macOS stays until Quit");
    assert_eq!(
        super::menu::login_shown(login_item::report(&paths), os.state(), os.switched_off()),
        super::menu::Login::Off
    );

    assert!(!super::menu::set_login(&paths, true, true, &mut os).unwrap());
    assert_eq!(os.calls, ["register", "unregister", "register"]);
    assert_eq!(login_item::report(&paths), Report::On);
}

// ---- macOS: SMAppService.mainApp (NOM-341) ----------------------------------------------------------------

/// `SMAppService.mainApp`, faked as macOS behaves: register lists the app (allowed, or waiting for the user's OK
/// when `asks`), an item the user switches off in System Settings reads `RequiresApproval`, and unregister of an
/// item no longer listed is `JobNotFound` (the real side maps it to `NotFound`). The state goes through the same
/// mapping as the real one.
struct FakeAppService<'a> {
    status: login_item::AppServiceStatus,
    asks: bool,
    paths: &'a StatePaths,
    calls: Vec<&'static str>,
}

impl<'a> FakeAppService<'a> {
    fn new(paths: &'a StatePaths, asks: bool) -> Self {
        FakeAppService {
            status: login_item::AppServiceStatus::NotRegistered,
            asks,
            paths,
            calls: Vec::new(),
        }
    }
}

impl LoginItemOs for FakeAppService<'_> {
    fn state(&self) -> OsState {
        login_item::app_service_state(self.status, self.paths)
    }
    fn switched_off(&self) -> bool {
        login_item::app_service_switched_off(self.status, self.paths)
    }
    fn register(&mut self) -> std::io::Result<()> {
        use login_item::AppServiceStatus::{Enabled, NotFound, NotRegistered, RequiresApproval};
        self.calls.push("register");
        if matches!(self.status, NotRegistered | NotFound) {
            self.status = if self.asks { RequiresApproval } else { Enabled };
        }
        Ok(())
    }
    fn unregister(&mut self) -> std::io::Result<()> {
        use login_item::AppServiceStatus::{NotFound, NotRegistered};
        self.calls.push("unregister");
        if matches!(self.status, NotRegistered | NotFound) {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        self.status = login_item::AppServiceStatus::NotRegistered;
        Ok(())
    }
}

fn mac_shown(paths: &StatePaths, os: &FakeAppService<'_>) -> menu::Login {
    menu::login_shown(login_item::report(paths), os.state(), os.switched_off())
}

/// The rule on macOS: on while paired; the user's "off" in System Settings (which macOS reports as "requires
/// approval") shows as off at once, survives every later start (an update is a new companion process on the
/// same state folder) and an unpair, and is never re-added; the menu's switch works both ways.
#[test]
fn macos_start_at_login_follows_the_rule() {
    use login_item::AppServiceStatus::{Enabled, NotRegistered, RequiresApproval};
    use menu::Login;
    let dir = TestDir::new("login-item-mac");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeAppService::new(&paths, false);
    assert_eq!(mac_shown(&paths, &os), Login::On, "wanted, not added yet");

    // Paired: added once.
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(login_item::report(&paths), Report::On);
    assert_eq!(mac_shown(&paths, &os), Login::On);

    // Switched off in System Settings: off at once (before any sync), never "waiting for approval".
    os.status = RequiresApproval;
    assert_eq!(os.state(), OsState::Off);
    assert_eq!(mac_shown(&paths, &os), Login::TurnedOffInOs);
    for _ in 0..3 {
        // Each a new companion start, an update included.
        login_item::SyncOnChange::default().sync(&paths, true, &mut os);
    }
    assert_eq!(
        os.calls,
        ["register"],
        "re-added after the user turned it off"
    );
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert_eq!(mac_shown(&paths, &os), Login::TurnedOffInOs);

    // Switched back on there: on, nothing registered.
    os.status = Enabled;
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(login_item::report(&paths), Report::On);

    // Off from the menu: removed now, it sticks, and the menu bar app stays.
    let quit = menu::set_login(&paths, false, true, &mut os).unwrap();
    assert_eq!(quit, cfg!(windows));
    assert_eq!(os.calls, ["register", "unregister"]);
    assert_eq!(os.status, NotRegistered);
    login_item::SyncOnChange::default().sync(&paths, true, &mut os);
    assert_eq!(os.calls.len(), 2);
    assert_eq!(login_item::report(&paths), Report::OptedOut);
    assert_eq!(mac_shown(&paths, &os), Login::Off);
    // On from the menu: added again.
    menu::set_login(&paths, true, true, &mut os).unwrap();
    assert_eq!(os.calls, ["register", "unregister", "register"]);
    assert_eq!(mac_shown(&paths, &os), Login::On);

    // Switched off in System Settings, then unpaired: removed all the same, the "off" remembered, and the next
    // pairing never turns it on. No longer listed in System Settings, so the menu shows plain off.
    os.status = RequiresApproval;
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, false, &mut os);
    assert_eq!(os.calls.last(), Some(&"unregister"));
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    let before = os.calls.len();
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(
        os.calls.len(),
        before,
        "re-added after the user turned it off"
    );
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert_eq!(mac_shown(&paths, &os), Login::Off);

    // Removed from the list with "-" (gone, not switched off): plain off, never re-added by a sync, and the
    // menu's switch adds it back.
    menu::set_login(&paths, true, true, &mut os).unwrap();
    assert_eq!(os.status, Enabled);
    os.status = NotRegistered;
    assert!(!os.switched_off());
    assert_eq!(mac_shown(&paths, &os), Login::Off);
    let before = os.calls.len();
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls.len(), before);
    menu::set_login(&paths, true, true, &mut os).unwrap();
    assert_eq!(os.calls.last(), Some(&"register"));
    assert_eq!(mac_shown(&paths, &os), Login::On);
}

/// "Requires approval" right after Nomo added it (never allowed yet): shown as waiting for the user's OK, with
/// where to give it, and registered once. Once allowed, the same word from macOS is the user's "off".
#[test]
fn macos_requires_approval_waits_until_allowed() {
    use login_item::AppServiceStatus::{Enabled, RequiresApproval};
    use menu::Login;
    let dir = TestDir::new("login-item-mac-approval");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeAppService::new(&paths, true);
    login_item::sync(&paths, true, &mut os);
    login_item::SyncOnChange::default().sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(os.state(), OsState::NeedsApproval);
    assert_eq!(login_item::report(&paths), Report::NeedsApproval);
    assert_eq!(mac_shown(&paths, &os), Login::NeedsApproval);
    // Allowed in System Settings.
    os.status = Enabled;
    login_item::sync(&paths, true, &mut os);
    assert_eq!(login_item::report(&paths), Report::On);
    // Then switched off there: the user's "off", not approval again.
    os.status = RequiresApproval;
    assert_eq!(mac_shown(&paths, &os), Login::TurnedOffInOs);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    assert_eq!(os.calls, ["register"]);

    // Waiting for approval, then unpaired: removed, and its record kept, so the next pairing never adds it back
    // (macOS says the same word for an item the user allowed and then switched off).
    let dir = TestDir::new("login-item-mac-approval-unpair");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeAppService::new(&paths, true);
    login_item::sync(&paths, true, &mut os);
    login_item::sync(&paths, false, &mut os);
    assert_eq!(os.calls, ["register", "unregister"]);
    assert_eq!(login_item::report(&paths), Report::TurnedOffInOs);
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register", "unregister"]);
    assert_eq!(
        mac_shown(&paths, &os),
        Login::Off,
        "the menu's switch adds it back"
    );
}

/// The review's repro (PR #150): the first sync sees "requires approval"; the user allows it and switches it off
/// again with no sync in between (the companion syncs only on a change); then unpair and pair again. The user's
/// "off" must never be re-added.
#[test]
fn macos_off_after_an_unseen_approval_is_never_re_added() {
    use login_item::AppServiceStatus::{Enabled, RequiresApproval};
    let dir = TestDir::new("login-item-mac-unseen-allow");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeAppService::new(&paths, true);
    let mut gate = login_item::SyncOnChange::default();
    gate.sync(&paths, true, &mut os);
    assert_eq!(login_item::report(&paths), Report::NeedsApproval);
    // Allowed, then switched off, in the same run: no sync sees either.
    os.status = Enabled;
    os.status = RequiresApproval;
    assert!(
        !gate.sync(&paths, true, &mut os),
        "nothing Nomo watches changed"
    );
    // Unpaired, then paired again (the next start included).
    gate.sync(&paths, false, &mut os);
    gate.sync(&paths, true, &mut os);
    login_item::SyncOnChange::default().sync(&paths, true, &mut os);
    assert_eq!(
        os.calls,
        ["register", "unregister"],
        "re-added after the user turned it off"
    );
}

/// A fresh install reads `NotFound` ("never seen this service", Apple DTS) before its first register: that is not
/// registered, so the first sync adds it. A build that cannot register traces why, once per start.
#[test]
fn macos_a_fresh_install_registers_from_not_found() {
    use login_item::AppServiceStatus::{Enabled, NotFound};
    #[derive(Debug)]
    struct Unsigned;
    impl LoginItemOs for Unsigned {
        fn state(&self) -> OsState {
            OsState::Off
        }
        fn register(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other(
                "the app's code signature doesn't meet the requirements",
            ))
        }
        fn unregister(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }
    let dir = TestDir::new("login-item-mac-fresh");
    let paths = StatePaths::at(dir.path());
    let mut os = FakeAppService::new(&paths, false);
    os.status = NotFound;
    assert_eq!(os.state(), OsState::Off);
    assert!(!os.switched_off());
    assert_eq!(
        mac_shown(&paths, &os),
        menu::Login::On,
        "wanted, not added yet"
    );
    login_item::sync(&paths, true, &mut os);
    assert_eq!(os.calls, ["register"]);
    assert_eq!(os.status, Enabled);
    assert_eq!(login_item::report(&paths), Report::On);

    let dir = TestDir::new("login-item-mac-unsigned");
    let paths = StatePaths::at(dir.path());
    let mut gate = login_item::SyncOnChange::default();
    gate.sync(&paths, true, &mut Unsigned);
    gate.sync(&paths, true, &mut Unsigned);
    let trace = std::fs::read_to_string(paths.session_trace()).unwrap();
    assert_eq!(trace.matches("register-failed").count(), 1, "{trace}");
    assert!(trace.contains("code signature"), "{trace}");
    assert_eq!(login_item::report(&paths), Report::Unknown);
}

/// Only the companion inside an installed app bundle registers: never one run from the disk image, from App
/// Translocation's copy, or from a build folder.
#[test]
fn macos_registers_only_from_the_installed_bundle() {
    let cases = [
        ("/Applications/Nomo.app/Contents/MacOS/nomo-desktop", true),
        (
            "/Users/k/Applications/Nomo.app/Contents/MacOS/nomo-desktop",
            true,
        ),
        ("/Volumes/Nomo/Nomo.app/Contents/MacOS/nomo-desktop", false),
        (
            "/private/var/folders/x1/abc/T/AppTranslocation/0F1E2D3C-4B5A/d/Nomo.app/Contents/MacOS/nomo-desktop",
            false,
        ),
        ("/Users/k/nomo/engine/target/release/nomo-desktop", false),
        (
            "/Applications/Nomo.app/Contents/Resources/nomo-desktop",
            false,
        ),
        ("/Applications/Nomo.app/Contents/MacOS/nomo", false),
        ("/Applications/Nomo/Contents/MacOS/nomo-desktop", false),
        ("Nomo.app/Contents/MacOS/nomo-desktop", false),
    ];
    for (exe, want) in cases {
        assert_eq!(
            login_item::macos_bundled_companion(Path::new(exe)),
            want,
            "{exe}"
        );
    }
}
