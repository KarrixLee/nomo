//! `cc-permission off|on|status` (and the same on `codex-permission`): the one per-computer switch that
//! pauses remote approvals by creating `<CC_DIR>/no-hold` (`permission.ts` `approvalsCommand`). Both agents
//! share the flag, and `nomo approvals` in a terminal is the same switch. Always exits 0.

use std::io::Write;

use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::paths::StatePaths;

/// The three sub-commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    Off,
    On,
    Status,
}

impl Switch {
    /// `argv[2]` when it names a sub-command; anything else runs the hook.
    pub fn parse(arg: Option<&str>) -> Option<Self> {
        match arg? {
            "off" => Some(Switch::Off),
            "on" => Some(Switch::On),
            "status" => Some(Switch::Status),
            _ => None,
        }
    }

    /// `nomo approvals [on|off|status]`: what a person typed, `status` when nothing. `None`: not one of them. The
    /// answer runs as `cc-permission <word>`, which every installed copy knows.
    pub fn typed(args: &[String]) -> Option<&'static str> {
        match args {
            [] => Some("status"),
            [one] => ["on", "off", "status"].into_iter().find(|w| w == one),
            _ => None,
        }
    }
}

/// The reply to anything else after `approvals`.
pub const TYPED_USAGE: &str = "usage: nomo approvals [on|off|status]  — send permission prompts to your phone, or keep them on this computer";

/// A Nomo command as a person types it in a terminal: Windows has no short `nomo`.
#[cfg(windows)]
macro_rules! typed_command {
    ($rest:literal) => {
        concat!("npx nomo-ai ", $rest)
    };
}
#[cfg(not(windows))]
macro_rules! typed_command {
    ($rest:literal) => {
        concat!("nomo ", $rest)
    };
}
pub(crate) use typed_command;

/// The helper tells the relay of a flip at once while a session works (`helper/sweep.rs`).
macro_rules! phone_follows {
    () => {
        " The Nomo app shows the change within seconds while a session is working, otherwise with the next activity."
    };
}

const OFF: &str = concat!(
    "Remote approvals are OFF for this computer — permission prompts will appear in the terminal as usual (your phone is not asked).",
    phone_follows!()
);
const ON: &str = concat!(
    "Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny.",
    phone_follows!()
);
const STATUS_OFF: &str = concat!(
    "Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run `",
    typed_command!("approvals on"),
    "` to resume."
);
const STATUS_ON: &str = concat!(
    "Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run `",
    typed_command!("approvals off"),
    "` to pause them here."
);

/// Run one sub-command and return its line (without the newline).
///
/// # Errors
///
/// `off` when the flag cannot be written (an unwritable state dir): nothing is claimed then.
pub fn apply(paths: &StatePaths, switch: Switch) -> std::io::Result<&'static str> {
    let flag = paths.no_hold();
    Ok(match switch {
        Switch::Off => {
            fsx::atomic_write(&flag, b"", Some(MODE_OWNER_ONLY))?;
            OFF
        }
        Switch::On => {
            fsx::remove_if_present(&flag); // already on / never set: fine
            ON
        }
        Switch::Status => {
            if fsx::flag_exists(&flag) {
                STATUS_OFF
            } else {
                STATUS_ON
            }
        }
    })
}

/// The entry's `off|on|status` path: print the line and exit 0 (a closed stdout is not an error). An
/// `off` that could not write its flag prints nothing and exits 1, as TypeScript's rejected write did.
pub fn run(paths: &StatePaths, switch: Switch) -> i32 {
    let Ok(line) = apply(paths, switch) else {
        return 1;
    };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    0
}

#[cfg(test)]
// Unix only for now: these tests assert Unix file modes.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn off_on_status() {
        let dir = TestDir::new("approvals");
        let paths = StatePaths::at(dir.path().join("cc"));
        let apply = |s| apply(&paths, s).unwrap();
        assert_eq!(apply(Switch::Status), STATUS_ON);
        assert_eq!(apply(Switch::Off), OFF);
        let meta = std::fs::metadata(paths.no_hold()).unwrap();
        assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (0, 0o600));
        assert_eq!(apply(Switch::Status), STATUS_OFF);
        assert_eq!(apply(Switch::On), ON);
        assert_eq!(apply(Switch::On), ON);
        assert!(!paths.no_hold().exists());
        assert_eq!(Switch::parse(Some("status")), Some(Switch::Status));
        assert_eq!(Switch::parse(Some("--check")), None);
    }
}
