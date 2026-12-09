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
//! - on Windows such an item that is gone from the list (an uninstall or an unpair deleted the Run value) is
//!   put back switched off ([`Action::RestoreOff`]), so the user still finds it in Task Manager and can switch
//!   it on there; it is never turned on;
//! - unpaired, the companion removes the item at its next start;
//! - Windows' `uninstall` removes the item itself and forgets that Nomo added it ([`forget_added`]), so a
//!   reinstall adds it again (a `turned-off` record stays, with Task Manager's switch saved for the restore).
//!
//! What Nomo remembers is `login-item`: present = Nomo added the item, and its word is what the OS said at
//! the companion's last look, which `status` reports (the `nomo` binary never asks the OS itself: that would
//! link the OS framework into every hook start).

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

/// No login item in this build: the OS calls arrive with NOM-341 (Mac) and NOM-328 (Windows). Never
/// registers anything.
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

/// FILETIME of the Unix epoch: 100 ns ticks since 1601-01-01.
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

/// The `StartupApproved` bytes that list a restored item switched off: the user's own when they read off
/// (their first byte and the time they switched it off, as Task Manager shows), else `03`, three zero bytes and
/// `now` as a FILETIME, what Task Manager itself writes when switching an item off.
pub fn off_switch(saved: Option<&[u8]>, now: UnixMillis) -> Vec<u8> {
    match saved {
        Some(switch) if !startup_approved(Some(switch)) => switch.to_vec(),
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
    /// Nomo added it, the user turned it off, and it reads off: [`LoginItemOs::restore_off`] lists it again,
    /// switched off, when it is gone from the list (a no-op otherwise).
    RestoreOff,
    Nothing,
}

/// THE RULE. `added` = Nomo added the item and has not removed it since (`login-item` exists).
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
    let action = decide(paired, opted_out, added, before);
    match action {
        Action::Nothing => {}
        Action::Register => {
            if os.register().is_err() {
                return;
            }
        }
        Action::RestoreOff => {
            if os.restore_off(saved_switch(paths).as_deref()).is_err() {
                return;
            }
            // The OS holds the switch again (put back, or never gone).
            fsx::remove_if_present(&paths.login_item_switch());
        }
        Action::Unregister => {
            // Already gone (the user deleted it themselves) counts as done.
            let done = os
                .unregister()
                .or_else(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => Ok(()),
                    _ => Err(e),
                })
                .is_ok();
            if !done {
                return;
            }
            // An item the user had turned off (or deleted) stays the user's "off": the record is kept, so a
            // new pairing never turns it on (Windows lists it again, switched off: [`Action::RestoreOff`]). Only an item that was on is forgotten. (While unpaired this
            // Unregister comes back at each sync; harmless: an item already gone counts as done, no OS key is
            // written, and only the `login-item` file is rewritten with the same word.)
            if before != OsState::Off {
                fsx::remove_if_present(&paths.login_item());
                return;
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
    let off = fsx::read_limited(&paths.login_item(), 64).is_ok_and(|w| w.trim() == TURNED_OFF);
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
            let _ = fsx::atomic_write(
                &paths.login_item_switch(),
                crate::crypto::hex(off).as_bytes(),
                Some(fsx::MODE_OWNER_ONLY),
            );
            let _ = fsx::atomic_write(
                &paths.login_item(),
                TURNED_OFF.as_bytes(),
                Some(fsx::MODE_OWNER_ONLY),
            );
        }
        // Switched on there (an item the user switched back on after a sync recorded their "off"): their latest
        // choice is on, so the reinstall adds it again, on.
        Some([_, ..]) => {
            fsx::remove_if_present(&paths.login_item_switch());
            fsx::remove_if_present(&paths.login_item());
        }
        // Never touched (or no value at all): what Nomo recorded decides.
        _ => {
            fsx::remove_if_present(&paths.login_item_switch());
            forget_added(paths);
        }
    }
}

/// The switch `uninstall` saved, when it parses (hostile until then: a state file). Only one that reads off is
/// ever written back ([`off_switch`]).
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
