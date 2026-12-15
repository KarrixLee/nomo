//! The user commands (`entries/pair.ts`, `unpair.ts`, `reset.ts`, `status-cmd.ts`, `opencode-update.ts`, and
//! `usage`, which has no TypeScript twin)
//! and the one shared leaf they print with (`terminal-command.ts`).
//!
//! Unlike a hook (silent, exit 0 always), these are interactive: pure sequential stdout lines (no ANSI
//! tricks, so they render inside a slash-command transcript), and the skills and agents match on the exact
//! strings, so every sentence is frozen.

pub mod opencode_update;
pub mod pair;
pub mod pair_code;
pub mod pair_page;
pub mod qr;
pub mod reset;
pub mod status;
pub mod unpair;
pub mod usage;
pub mod wordlist;

use std::path::Path;

use crate::base::fsx::{self, DirProblem, FileProblem};
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;

/// The plain sentence for a state folder the guard refused (plan D93), ending with what to do and `again`
/// (`run status again`, `run pair again`). The rule itself never bends; the user is told why. `root` is the
/// state folder, which the remedy for a folder another user owns names.
pub fn refused_folder_line(root: &Path, folder: &Path, problem: DirProblem, again: &str) -> String {
    let folder = folder.display();
    match problem {
        DirProblem::Link => format!(
            "{folder} is a link. For your security, Nomo only uses a real folder here. Replace the link with the folder itself, then {again}."
        ),
        DirProblem::NotDir => format!(
            "{folder} is not a folder. For your security, Nomo only uses a real folder here. Move it out of the way, then {again}."
        ),
        DirProblem::Owner if running_as_root() => format!(
            "{folder} belongs to another user, and Nomo is running as root (under sudo?). For your security, Nomo only uses a folder you own. Run it as yourself, then {again}."
        ),
        // NOM-266: the usual cause is the past, not the present. An agent once run under `sudo` that kept HOME
        // left the folder (or `sessions/`) owned by root; running as yourself is exactly what fails now.
        DirProblem::Owner => format!(
            "{folder} belongs to another user, most likely root from an earlier run under sudo. For your security, Nomo only uses a folder you own. Give it back to yourself with {} (or remove the folder), then {again}.",
            give_back(root)
        ),
        DirProblem::Relative => format!(
            "{folder} is not an absolute path. For your security, Nomo only uses a state folder named from the root (NOMO_CC_DIR must start with /). Fix it, then {again}."
        ),
        DirProblem::Unreadable => {
            format!("{folder} cannot be opened. Check that it is yours and readable, then {again}.")
        }
        // The Windows privacy rule: the profile folder's access list is what keeps the state folder private.
        #[cfg(windows)]
        DirProblem::OutsideProfile => format!(
            "{folder} is not inside your user folder (%USERPROFILE%). For your security, Nomo on Windows only uses a state folder inside your user folder, which only you can open. Unset NOMO_CC_DIR or point it inside your user folder, then {again}."
        ),
    }
}

/// The plain sentence for a state file Nomo will not read (plan D16), in the same words. `root` as in
/// [`refused_folder_line`].
pub fn refused_file_line(root: &Path, name: &str, problem: FileProblem, again: &str) -> String {
    match problem {
        FileProblem::Link => format!(
            "{name} is a link. For your security, Nomo only reads a real file here. Replace the link with the file itself (cp -L), then {again}."
        ),
        FileProblem::Owner => format!(
            "{name} belongs to another user: it was put there while the folder was open to other users. For your security, Nomo only reads a file you own. Remove it, then pair this computer again."
        ),
        // NOM-266: root's file is a leftover of a run under sudo (another user cannot plant one as root).
        FileProblem::RootOwned => format!(
            "{name} belongs to root, most likely from an earlier run under sudo. For your security, Nomo only reads a file you own. Give the folder back to yourself with {} (or remove {name}), then {again}.",
            give_back(root)
        ),
        FileProblem::NotRegular => format!(
            "{name} is not a regular file. For your security, Nomo only reads a real file here. Remove it, then {again}."
        ),
    }
}

/// `sudo chown -R "$USER" '<root>'`: the command as the user can paste it, the path single-quoted for the
/// shell.
fn give_back(root: &Path) -> String {
    let quoted = root.to_string_lossy().replace('\'', "'\\''");
    format!("sudo chown -R \"$USER\" '{quoted}'")
}

#[cfg(unix)]
fn running_as_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Windows has no root user; an elevated (administrator) run is NOM-328's to detect.
#[cfg(windows)]
fn running_as_root() -> bool {
    false
}

/// One stdout line, flushed at once: a command's lines must interleave correctly with a child process that
/// shares the terminal (`opencode-update` runs the installer with inherited stdio), as `console.log` did.
/// A closed stdout is not an error (the reader is gone).
pub fn print(line: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// The bootstrap as this platform's users are told to run it: `npx nomo-ai` on Windows (what the hook shim's
/// Windows line and the PC setup say, NOM-331), `bunx nomo-ai` elsewhere. Never `bunx nomo …` / `npx nomo …`:
/// that npm package is not ours.
pub const NOMO_AI: &str = if cfg!(windows) {
    "npx nomo-ai"
} else {
    "bunx nomo-ai"
};

/// A terminal command as the user should type it, from what the installer recorded in `short-command`
/// (never by probing `PATH`): `nomo <cmd>` for "1", [`NOMO_AI`] `<cmd>` for "0", both otherwise. Windows has
/// no short command (`nomo setup` installs none there): always [`NOMO_AI`].
pub fn terminal_command(paths: &StatePaths, cmd: &str) -> String {
    if cfg!(windows) {
        return format!("{NOMO_AI} {cmd}");
    }
    let record = fsx::read_limited(&paths.short_command(), 64).unwrap_or_default();
    match js_trim(&record) {
        "1" => format!("nomo {cmd}"),
        "0" => format!("{NOMO_AI} {cmd}"),
        _ => format!("nomo {cmd} (or {NOMO_AI} {cmd})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn a_refused_entry_is_explained_in_plain_words() {
        let root = Path::new("/h/.config/cc-status");
        assert_eq!(
            refused_file_line(root, "config.json", FileProblem::Link, "run status again"),
            "config.json is a link. For your security, Nomo only reads a real file here. Replace the link with the file itself (cp -L), then run status again."
        );
        assert_eq!(
            refused_folder_line(
                root,
                Path::new("/h/.config/cc-status"),
                DirProblem::Link,
                "run pair again"
            ),
            "/h/.config/cc-status is a link. For your security, Nomo only uses a real folder here. Replace the link with the folder itself, then run pair again."
        );
        for problem in [
            DirProblem::NotDir,
            DirProblem::Owner,
            DirProblem::Unreadable,
        ] {
            assert!(
                refused_folder_line(root, Path::new("/x"), problem, "try again")
                    .ends_with("then try again.")
            );
        }
        assert!(
            refused_file_line(
                root,
                "config.json",
                FileProblem::NotRegular,
                "run pair again"
            )
            .starts_with("config.json is not a regular file.")
        );
        // NOM-266: what an old sudo run left behind names that cause and the command that undoes it, with the
        // folder quoted for the shell. Running as yourself, the old advice, is exactly what fails here.
        assert_eq!(
            refused_folder_line(
                Path::new("/h/it's cc"),
                Path::new("/h/it's cc/sessions"),
                DirProblem::Owner,
                "run status again"
            ),
            "/h/it's cc/sessions belongs to another user, most likely root from an earlier run under sudo. For your security, Nomo only uses a folder you own. Give it back to yourself with sudo chown -R \"$USER\" '/h/it'\\''s cc' (or remove the folder), then run status again."
        );
        assert_eq!(
            refused_file_line(
                root,
                "config.json",
                FileProblem::RootOwned,
                "run pair again"
            ),
            "config.json belongs to root, most likely from an earlier run under sudo. For your security, Nomo only reads a file you own. Give the folder back to yourself with sudo chown -R \"$USER\" '/h/.config/cc-status' (or remove config.json), then run pair again."
        );
    }

    #[test]
    fn the_recorded_short_command_decides() {
        let dir = TestDir::new("shortcmd");
        let paths = StatePaths::at(dir.path());
        let expect = |unix: &str, cmd: &str| {
            if cfg!(windows) {
                format!("npx nomo-ai {cmd}")
            } else {
                unix.to_owned()
            }
        };
        assert_eq!(
            terminal_command(&paths, "pair"),
            expect("nomo pair (or bunx nomo-ai pair)", "pair")
        );
        std::fs::write(paths.short_command(), "1\n").unwrap();
        assert_eq!(
            terminal_command(&paths, "pair"),
            expect("nomo pair", "pair")
        );
        std::fs::write(paths.short_command(), "0").unwrap();
        assert_eq!(
            terminal_command(&paths, "reset"),
            expect("bunx nomo-ai reset", "reset")
        );
    }
}
