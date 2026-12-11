//! Start at login for Nomo Desktop: the ONE rule both operating systems follow (NOM-338). The OS calls are
//! not here: `SMAppService` inside the Mac app (NOM-341) and the `Run` key on Windows (NOM-328) each implement
//! [`LoginItemOs`] in the companion's binary, which is the only program that registers or removes the item.
//!
//! The rule:
//! - while paired and not opted out, the item is on: Nomo adds it once;
//! - the opt-out (`no-login-item`) is the user's choice, kept in the state folder, so it survives updates;
//! - an item the OS or the user turned off after Nomo added it is never added again (Ollama and Docker were
//!   rightly criticised for that); only the user clears that: turning it back on in Nomo, or on Windows
//!   running `reset` ([`forget_turned_off`]);
//! - on Windows such an item that NOMO took off the list (its `uninstall`, an unpair) is put back switched
//!   off ([`Action::RestoreOff`]), so the user still finds it in Task Manager and can switch it on there; it
//!   is never turned on. Only then: a value an antivirus, a cleaner or the user deleted stays deleted (putting
//!   back what an antivirus removed is the persistence pattern behaviour engines score);
//! - unpaired, the companion removes the item at its next start;
//! - Windows' `uninstall` removes the item itself and forgets that Nomo added it ([`forget_added`]), so a
//!   reinstall adds it again (a `turned-off` record stays, with Task Manager's switch saved for the restore).
//!
//! What Nomo remembers is `login-item`: present = Nomo added the item, and its word is what the OS said at
//! the companion's last look, which `status` reports (the `nomo` binary never asks the OS itself: that would
//! link the OS framework into every hook start).
//!
//! macOS reports an item the user switched off in System Settings with the same word as one still waiting for
//! a first approval (`requiresApproval`); `login-item` tells them apart ([`app_service_state`]): once Nomo saw it
//! allowed, that word is the user's "off", shown and kept as off, never as "waiting for approval".

use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::paths::StatePaths;

/// What the OS says about Nomo Desktop's login item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsState {
    /// Registered and allowed to start.
    On,
    /// Not registered, or registered and switched off (System Settings > Login Items, Task Manager's
    /// Startup tab: `StartupApproved\Run`).
    Off,
    /// Registered, waiting for the user to allow it (macOS "Requires approval").
    NeedsApproval,
    /// No login item on this system or in this build (Linux; a companion outside the app bundle).
    Unsupported,
}

/// The OS side, one implementation per OS in the companion's binary, plus the tests' fake.
pub trait LoginItemOs {
    fn state(&self) -> OsState;
    /// Off by the OS's own switch for a listed item (Windows: Task Manager's, `StartupApproved\Run`), as
    /// against simply gone. Default: every "off" is the user's switch.
    fn switched_off(&self) -> bool {
        self.state() == OsState::Off
    }
    /// # Errors
    ///
    /// The OS refused.
    fn register(&mut self) -> std::io::Result<()>;
    /// # Errors
    ///
    /// The OS refused.
    fn unregister(&mut self) -> std::io::Result<()>;
    /// Put back an item the user turned off that is no longer listed at all, still switched off: Windows writes
    /// the Run value with its `StartupApproved` switch off (`saved_switch` when it reads off, else
    /// [`off_switch`]). An item still listed is left as it is. Never turns anything on. Default: nothing (the
    /// Mac cannot register an item switched off).
    ///
    /// # Errors
    ///
    /// The OS refused.
    fn restore_off(&mut self, saved_switch: Option<&[u8]>) -> std::io::Result<()> {
        let _ = saved_switch;
        Ok(())
    }
}

/// No login item here: a companion outside the Mac app bundle or the Windows install folder, macOS 12, Linux.
/// Never registers anything.
#[derive(Debug, Clone, Copy)]
pub struct Unsupported;

impl LoginItemOs for Unsupported {
    fn state(&self) -> OsState {
        OsState::Unsupported
    }
    fn register(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn unregister(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Windows: is a Run-key item allowed to start, by its value under `…\Explorer\StartupApproved\Run`? Task
/// Manager's Startup tab and Settings > Apps > Startup record the user's switch there as a `REG_BINARY` whose
/// first byte is even when on (`02`, `06`) and odd when off (`03`, `07`). No value, or an empty one (the user
/// never touched the switch): allowed. Platform-neutral, so every OS tests it.
pub fn startup_approved(switch: Option<&[u8]>) -> bool {
    switch
        .and_then(<[u8]>::first)
        .is_none_or(|first| first & 1 == 0)
}

/// macOS: what `SMAppService.mainApp.status` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppServiceStatus {
    NotRegistered,
    Enabled,
    RequiresApproval,
    /// The framework has never seen this service: what a fresh install reads before its first register (Apple
    /// DTS, developer forums thread 719862), so it counts as not registered. A build that cannot register at all
    /// (unsigned) then fails its register, traced once per start.
    NotFound,
}

/// macOS: `SMAppService`'s status as the rule sees it. `RequiresApproval` is also what macOS reports once the user
/// switches the item off in System Settings > General > Login Items: when Nomo's record says it saw the item
/// allowed (`on`, or `turned-off` since), that is the user's "off"; otherwise it is still waiting for a first
/// approval. `NotRegistered` (or `NotFound`) after Nomo added it (removed with "-" there, or by a reset of the
/// login items) is off too, but gone rather than switched off ([`app_service_switched_off`]), so the menu's switch
/// can add it back. Only a companion inside the installed bundle asks ([`macos_bundled_companion`]). Platform-neutral,
/// so every OS tests it.
pub fn app_service_state(status: AppServiceStatus, paths: &StatePaths) -> OsState {
    match status {
        AppServiceStatus::Enabled => OsState::On,
        AppServiceStatus::NotRegistered | AppServiceStatus::NotFound => OsState::Off,
        AppServiceStatus::RequiresApproval if seen_allowed(paths) => OsState::Off,
        AppServiceStatus::RequiresApproval => OsState::NeedsApproval,
    }
}

/// macOS: switched off by the user in System Settings (listed there, switch off), as against gone.
pub fn app_service_switched_off(status: AppServiceStatus, paths: &StatePaths) -> bool {
    status == AppServiceStatus::RequiresApproval && seen_allowed(paths)
}

/// Nomo saw the item allowed at some sync: `on`, or `turned-off` since.
fn seen_allowed(paths: &StatePaths) -> bool {
    fsx::read_limited(&paths.login_item(), 64).is_ok_and(|w| matches!(w.trim(), ON | TURNED_OFF))
}

/// macOS: is `exe` the companion inside an installed app bundle (`<…>.app/Contents/MacOS/nomo-desktop`)? Never
/// a copy run from a mounted disk image (`/Volumes/…`) or from App Translocation's read-only copy of a
/// quarantined app (`/private/var/folders/…/AppTranslocation/…`): both go away, and a login item would then
/// name nothing. Never a development build outside a bundle. Platform-neutral, so every OS tests it.
// ponytail: anything under /Volumes counts as a disk image, an app kept on an external disk included; a statfs
// read-only check if anyone runs it from there.
pub fn macos_bundled_companion(exe: &std::path::Path) -> bool {
    let named = |p: Option<&std::path::Path>, name: &str| {
        p.and_then(std::path::Path::file_name)
            .is_some_and(|n| n == name)
    };
    let macos = exe.parent();
    let contents = macos.and_then(std::path::Path::parent);
    let bundle = contents.and_then(std::path::Path::parent);
    let in_bundle = named(Some(exe), super::ids::BINARY_NAME)
        && named(macos, "MacOS")
        && named(contents, "Contents")
        && bundle
            .and_then(std::path::Path::extension)
            .is_some_and(|e| e == "app");
    in_bundle
        && exe.has_root()
        && !exe.starts_with("/Volumes")
        && !exe
            .components()
            .any(|c| c.as_os_str() == "AppTranslocation")
}

/// FILETIME of the Unix epoch: 100 ns ticks since 1601-01-01.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

/// The `StartupApproved` bytes that list a restored item switched off: the user's own when they are Task
/// Manager's 12 bytes and read off (their first byte and the time they switched it off), else `03`, three zero
/// bytes and `now` as a FILETIME, what Task Manager itself writes when switching an item off.
pub fn off_switch(saved: Option<&[u8]>, now: UnixMillis) -> Vec<u8> {
    match saved {
        Some(switch) if switch.len() == 12 && !startup_approved(Some(switch)) => switch.to_vec(),
        _ => {
            let ms = u64::try_from(now.0).unwrap_or(0);
            let ticks = ms
                .saturating_mul(10_000)
                .saturating_add(FILETIME_UNIX_EPOCH);
            let mut switch = vec![3, 0, 0, 0];
            switch.extend_from_slice(&ticks.to_le_bytes());
            switch
        }
    }
}

/// What the companion does about the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Register,
    Unregister,
    /// Nomo added it, the user turned it off, and it reads off: when Nomo itself took it off the list since (the
    /// `login-item-switch` marker), [`LoginItemOs::restore_off`] lists it again, switched off (a no-op when it
    /// is still listed); otherwise nothing.
    RestoreOff,
    Nothing,
}

/// THE RULE. `added` = Nomo added the item and has not removed it since (`login-item` exists). A
/// [`Action::RestoreOff`] is only a candidate: [`sync`] acts on it only when Nomo itself removed the value.
pub fn decide(paired: bool, opted_out: bool, added: bool, os: OsState) -> Action {
    let wanted = paired && !opted_out;
    match os {
        OsState::On | OsState::NeedsApproval if !wanted => Action::Unregister,
        // Nomo added it and the user turned it off in the OS: still Nomo's item, removed once unwanted
        // (Windows keeps a switched-off Run value; unpair promises it is gone).
        OsState::Off if !wanted && added => Action::Unregister,
        OsState::Off if wanted && !added => Action::Register,
        OsState::Off if wanted => Action::RestoreOff,
        OsState::On | OsState::NeedsApproval | OsState::Off | OsState::Unsupported => {
            Action::Nothing
        }
    }
}

/// What `status` says about start at login (from Nomo's state; the companion keeps it current).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// The user turned it off in Nomo.
    OptedOut,
    On,
    NeedsApproval,
    /// Nomo added it; the OS or the user turned it off since.
    TurnedOffInOs,
    /// Nothing known: no companion has added an item (not installed, unpaired, or an OS without one).
    Unknown,
}

/// The state words of `login-item`.
const ON: &str = "on";
const NEEDS_APPROVAL: &str = "needs-approval";
const TURNED_OFF: &str = "turned-off";

/// Read what Nomo knows, for `status`.
pub fn report(paths: &StatePaths) -> Report {
    if fsx::flag_exists(&paths.no_login_item()) {
        return Report::OptedOut;
    }
    match fsx::read_limited(&paths.login_item(), 64)
        .as_deref()
        .map(str::trim)
    {
        Ok(ON) => Report::On,
        Ok(NEEDS_APPROVAL) => Report::NeedsApproval,
        Ok(TURNED_OFF) => Report::TurnedOffInOs,
        _ => Report::Unknown,
    }
}

/// Apply the rule once: ask the OS, act, and record what the OS says now. The companion calls it through
/// [`SyncOnChange`]. Best-effort: a refused OS call changes nothing Nomo remembers.
pub fn sync(paths: &StatePaths, paired: bool, os: &mut dyn LoginItemOs) {
    let opted_out = fsx::flag_exists(&paths.no_login_item());
    let added = paths.login_item().exists();
    let before = os.state();
    let removed_by_nomo = paths.login_item_switch().exists();
    let action = match decide(paired, opted_out, added, before) {
        // Off and gone because Nomo removed it: listed again, off. Anything else off (the user's switch, or a
        // value an antivirus, a cleaner or the user deleted) is left exactly as it is.
        Action::RestoreOff if !removed_by_nomo => Action::Nothing,
        action => action,
    };
    match action {
        Action::Nothing => {}
        Action::Register => {
            if let Err(e) = os.register() {
                // Once per start at most ([`SyncOnChange`]): why it was refused (macOS: a bad signature, a
                // policy) is what the next look needs.
                note(paths, "register-failed", &e.to_string());
                return;
            }
        }
        Action::RestoreOff => {
            if let Err(e) = os.restore_off(saved_switch(paths).as_deref()) {
                // The marker stays, so the next start tries again (once per start: [`SyncOnChange`]).
                note(paths, "restore-failed", &e.kind().to_string());
                return;
            }
            // The OS holds the switch again (put back, or never gone).
            fsx::remove_if_present(&paths.login_item_switch());
        }
        Action::Unregister => {
            // Already gone (the user deleted it themselves) counts as done.
            let deleted = match os.unregister() {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(e) => {
                    note(paths, "unregister-failed", &e.to_string());
                    return;
                }
            };
            // An item the user had turned off (or deleted) stays the user's "off": the record is kept, so a
            // new pairing never turns it on. Only an item that was on is forgotten. One still waiting for approval
            // is kept too: macOS reports an item the user allowed and then switched off with the same word, and
            // no sync may have seen the allowed moment in between (the companion syncs only on a change). Never
            // re-adding is the safe side; the menu's switch adds it back. (While unpaired this
            // Unregister comes back at each sync; harmless: an item already gone counts as done, no OS key is
            // written, and only the `login-item` file is rewritten with the same word.)
            if before == OsState::On {
                fsx::remove_if_present(&paths.login_item());
                return;
            }
            // Switched off and deleted by Nomo just now: the next pairing lists it again, off (Windows keeps
            // the user's switch apart from the value). Never over a switch `uninstall` saved.
            if deleted && before == OsState::Off && !removed_by_nomo {
                mark_removed_by_nomo(paths, &[]);
            }
        }
    }
    let word = match os.state() {
        OsState::On => ON,
        OsState::NeedsApproval => NEEDS_APPROVAL,
        // Off after Nomo added it (now, earlier, or just now with the OS refusing to turn it on): the OS or the
        // user turned it off, and it is never added again. Never added = no record.
        OsState::Off if added || before != OsState::Off || action == Action::Register => TURNED_OFF,
        OsState::Off | OsState::Unsupported => return,
    };
    let _ = fsx::atomic_write(
        &paths.login_item(),
        word.as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    );
}

/// `{event:"login-item",result,why}`: a step of the rule that could not be done.
fn note(paths: &StatePaths, result: &str, why: &str) {
    #[derive(serde::Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'a str,
        why: &'a str,
    }
    crate::base::trace::TraceFile::new(paths.session_trace()).write(
        crate::base::clock::Clock::real().now(),
        &Line {
            event: "login-item",
            result,
            why,
        },
    );
}

/// Write `login-item-switch`: Nomo removed the Run value of an item the user turned off, so the next sync lists
/// it again switched off, with `switch` (hex; empty = none saved, `03` + now).
fn mark_removed_by_nomo(paths: &StatePaths, switch: &[u8]) {
    if let Err(e) = fsx::atomic_write(
        &paths.login_item_switch(),
        crate::crypto::hex(switch).as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    ) {
        note(paths, "mark-failed", &e.kind().to_string());
    }
}

/// When the companion syncs: at its start, and whenever pairing or Nomo's record (`login-item`) changed since
/// the last sync (a pairing, an unpair, a `reset` that forgot the user's "off"). Not at every helper start: a
/// helper crashing in a loop would then retry an OS call that was refused (an antivirus, a policy) many
/// times a day.
#[derive(Debug, Default)]
pub struct SyncOnChange {
    last: Option<(bool, bool)>,
}

impl SyncOnChange {
    /// [`sync`] when pairing or the record changed since the last call. True when it ran.
    pub fn sync(&mut self, paths: &StatePaths, paired: bool, os: &mut dyn LoginItemOs) -> bool {
        let now = (paired, paths.login_item().exists());
        if self.last == Some(now) {
            return false;
        }
        sync(paths, paired, os);
        // What the sync left, so its own write is not a change.
        self.last = Some((paired, paths.login_item().exists()));
        true
    }
}

/// Windows' way back (NOM-328, from `reset`): forget that the user turned the item off, so the companion's
/// next [`sync`] adds the Run value again (a gone item is normally put back switched off by
/// [`Action::RestoreOff`]; this is the way back when that could not be done). An item still listed is
/// rewritten unchanged and recorded off again. Only the turned-off record (and a saved switch) goes: Nomo's
/// own opt-out and an item that is on stay. True when there was one to forget.
pub fn forget_turned_off(paths: &StatePaths) -> bool {
    // The record itself, not `report` (which says "opted out" first): the opt-out stays either way.
    let off = is_turned_off(paths);
    if off {
        fsx::remove_if_present(&paths.login_item());
        fsx::remove_if_present(&paths.login_item_switch());
    }
    off
}

/// Windows' `uninstall` (NOM-331): it deletes the Run value itself, so Nomo's record that it added the item
/// (`on`, `needs-approval`) goes with it; otherwise a reinstall's first sync would read "Nomo added it, the OS
/// says off" as the user's own "off" and never add it again. The user's `turned-off` stays, so their "off"
/// survives a reinstall. True when a record was forgotten.
pub fn forget_added(paths: &StatePaths) -> bool {
    let added = fsx::read_limited(&paths.login_item(), 64)
        .is_ok_and(|w| matches!(w.trim(), ON | NEEDS_APPROVAL));
    added && fsx::remove_if_present(&paths.login_item())
}

/// Windows' `uninstall`, before it deletes the Run value and its switch: `switch` is Nomo's value under
/// `StartupApproved\Run`. Switched off there (the user turned it off in Task Manager while Nomo Desktop ran,
/// and no sync has recorded it since), the user's "off" is recorded as `turned-off`, so a reinstall never turns
/// it back on, and the switch's bytes are saved, so the reinstall lists it switched off exactly as before;
/// otherwise [`forget_added`].
pub fn on_uninstall(paths: &StatePaths, switch: Option<&[u8]>) {
    match switch {
        Some(off) if !startup_approved(switch) => {
            // Its exact bytes (the user's first byte and the time they switched it off), so the reinstall lists
            // the item exactly as they left it ([`Action::RestoreOff`]).
            mark_removed_by_nomo(paths, off);
            if let Err(e) = fsx::atomic_write(
                &paths.login_item(),
                TURNED_OFF.as_bytes(),
                Some(fsx::MODE_OWNER_ONLY),
            ) {
                note(paths, "record-failed", &e.kind().to_string());
            }
        }
        // Switched on there (an item the user switched back on after a sync recorded their "off"): their latest
        // choice is on, so the reinstall adds it again, on.
        Some([_, ..]) => {
            fsx::remove_if_present(&paths.login_item_switch());
            fsx::remove_if_present(&paths.login_item());
        }
        // Never touched (or no value at all): what Nomo recorded decides. A `turned-off` that stays is still
        // Nomo's removal: listed again, off, with `03` + now.
        _ => {
            forget_added(paths);
            if is_turned_off(paths) {
                mark_removed_by_nomo(paths, &[]);
            } else {
                fsx::remove_if_present(&paths.login_item_switch());
            }
        }
    }
}

/// Windows setup, before it starts Nomo Desktop: an `uninstall` from before 2.5.8 left `turned-off` but no
/// marker, so the item is in no list at all (the owner's PC, NOM-332). The user running setup is the one moment
/// that is surely Nomo's reinstall, so the marker is written once, and the companion's first sync lists the item
/// again switched off. A marker already there (with the user's bytes) is kept; an item still listed is left as
/// it is by the restore.
pub fn on_setup(paths: &StatePaths) {
    if is_turned_off(paths) && !paths.login_item_switch().exists() {
        mark_removed_by_nomo(paths, &[]);
    }
}

/// The record says the user turned the item off.
fn is_turned_off(paths: &StatePaths) -> bool {
    fsx::read_limited(&paths.login_item(), 64).is_ok_and(|w| w.trim() == TURNED_OFF)
}

/// The switch `uninstall` saved, when it parses (hostile until then: a state file). Only Task Manager's 12 bytes
/// reading off are ever written back ([`off_switch`]); an empty marker is none.
fn saved_switch(paths: &StatePaths) -> Option<Vec<u8>> {
    // 64 hex digits: Task Manager's are 12 bytes.
    let text = fsx::read_limited(&paths.login_item_switch(), 64).ok()?;
    crate::crypto::from_hex(text.trim())
}

/// The user's switch (the menu's "Start at login", NOM-337/NOM-341): off writes the opt-out; on clears it and
/// forgets that the OS turned the item off, so the next [`sync`] adds it again. The companion runs [`sync`]
/// right after.
///
/// # Errors
///
/// Writing the opt-out failed.
pub fn set_wanted(paths: &StatePaths, on: bool) -> std::io::Result<()> {
    if on {
        fsx::remove_if_present(&paths.no_login_item());
        fsx::remove_if_present(&paths.login_item());
        fsx::remove_if_present(&paths.login_item_switch());
        Ok(())
    } else {
        fsx::atomic_write(&paths.no_login_item(), b"", Some(fsx::MODE_OWNER_ONLY))
    }
}
