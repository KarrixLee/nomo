//! The user commands (`entries/pair.ts`, `unpair.ts`, `reset.ts`, `status-cmd.ts`, `opencode-update.ts`).
//!
//! M2 brings the one shared leaf the commands print with (`terminal-command.ts`); the commands themselves
//! arrive in M9.

pub mod opencode_update;
pub mod pair;
pub mod pair_code;
pub mod pair_page;
pub mod qr;
pub mod reset;
pub mod status;
pub mod unpair;
pub mod wordlist;

use crate::base::fsx;
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;

/// A terminal command as the user should type it, from what the installer recorded in `short-command`
/// (never by probing `PATH`): `nomo <cmd>` for "1", `bunx nomo-ai <cmd>` for "0", both otherwise. Never
/// `bunx nomo …`: that npm package is not ours.
pub fn terminal_command(paths: &StatePaths, cmd: &str) -> String {
    let record = fsx::read_limited(&paths.short_command(), 64).unwrap_or_default();
    match js_trim(&record) {
        "1" => format!("nomo {cmd}"),
        "0" => format!("bunx nomo-ai {cmd}"),
        _ => format!("nomo {cmd} (or bunx nomo-ai {cmd})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn the_recorded_short_command_decides() {
        let dir = TestDir::new("shortcmd");
        let paths = StatePaths::at(dir.path());
        assert_eq!(
            terminal_command(&paths, "pair"),
            "nomo pair (or bunx nomo-ai pair)"
        );
        std::fs::write(paths.short_command(), "1\n").unwrap();
        assert_eq!(terminal_command(&paths, "pair"), "nomo pair");
        std::fs::write(paths.short_command(), "0").unwrap();
        assert_eq!(terminal_command(&paths, "reset"), "bunx nomo-ai reset");
    }
}
