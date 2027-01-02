//! `usage on|off|status` (NOM-337): the per-computer switch for usage from this computer, which is the
//! `no-usage` file the usage collector checks before every read (`usage/mod.rs`). Nomo Desktop's "Usage from
//! this computer" checkbox runs [`apply`] too, so there is one copy of the rule. A running helper notices a
//! flip within one loop and asks the collector for a pass at once, as the phone's refresh does
//! (`helper/run.rs` step 9): a read when it went on, the one empty list when it went off. Always exits 0
//! but for an `off` that could not write its flag.

use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::paths::{StatePaths, process_env};
use crate::hold::approvals::{Switch, typed_command};

use super::print;

const USAGE: &str = "usage: usage [on|off|status]  — turn usage from this computer on or off (the no-usage file), or show which";
const OFF: &str = "Usage from this computer is OFF — Nomo reads no usage limits here. A running helper sees this at its next check (within seconds) and sends your phone one empty list, then nothing.";
const ON: &str = "Usage from this computer is ON — Nomo reads your usage limits here and sends them to your phone, sealed. A running helper reads them at its next check (within seconds).";
const STATUS_OFF: &str = concat!(
    "Usage from this computer: OFF — no usage limits are read or sent. Run `",
    typed_command!("usage on"),
    "` to turn it back on."
);
const STATUS_ON: &str = concat!(
    "Usage from this computer: ON — your usage limits are read here and sent to your phone, sealed. Run `",
    typed_command!("usage off"),
    "` to stop."
);

/// Whether usage from this computer is on (no `no-usage` flag).
pub fn is_on(paths: &StatePaths) -> bool {
    !fsx::flag_exists(&paths.no_usage())
}

/// Run one sub-command and return its line.
///
/// # Errors
///
/// `off` when the flag cannot be written (an unwritable state folder): nothing is claimed then.
pub fn apply(paths: &StatePaths, switch: Switch) -> std::io::Result<&'static str> {
    let flag = paths.no_usage();
    Ok(match switch {
        Switch::Off => {
            fsx::atomic_write(&flag, b"", Some(MODE_OWNER_ONLY))?;
            OFF
        }
        Switch::On => {
            fsx::remove_if_present(&flag);
            ON
        }
        Switch::Status if is_on(paths) => STATUS_ON,
        Switch::Status => STATUS_OFF,
    })
}

/// The entry: no argument is `status`; anything else that is not a sub-command prints the usage line.
pub fn main(args: &[String]) -> i32 {
    let Some(switch) = args
        .first()
        .map_or(Some(Switch::Status), |arg| Switch::parse(Some(arg)))
    else {
        print(USAGE);
        return 0;
    };
    match apply(&StatePaths::from_env(&process_env), switch) {
        Ok(line) => {
            print(line);
            0
        }
        Err(_) => 1,
    }
}

#[cfg(test)]
// Unix only for now: the test asserts a Unix file mode.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn off_on_status() {
        let dir = TestDir::new("usage-switch");
        let paths = StatePaths::at(dir.path().join("cc"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let apply = |s| apply(&paths, s).unwrap();
        assert_eq!(apply(Switch::Status), STATUS_ON);
        assert!(is_on(&paths));
        assert_eq!(apply(Switch::Off), OFF);
        let meta = std::fs::metadata(paths.no_usage()).unwrap();
        assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (0, 0o600));
        assert!(!is_on(&paths));
        assert_eq!(apply(Switch::Status), STATUS_OFF);
        assert_eq!(apply(Switch::On), ON);
        assert_eq!(apply(Switch::On), ON);
        assert!(!paths.no_usage().exists());
        assert_eq!(apply(Switch::Status), STATUS_ON);
    }
}
