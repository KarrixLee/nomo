//! Telling which ancestor process OWNS a Cursor, Devin or Antigravity session, from its command line
//! (the matchers inside `cursorOwnerPid`, `devinOwnerPid`, `antigravityOwnerPid`). Every test looks at the
//! process's EXECUTABLE, never at an argument: `vim ~/.local/bin/devin` is not Devin.
//!
//! The ancestor walk itself is `base::procs`; the per-agent rules are in each agent's module.

use crate::base::jsstr::{is_js_line_terminator, is_js_whitespace};
use crate::base::procs::{self, Pid};

/// One ancestor: its pid and its command line (`None` when unreadable).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ancestor {
    pub pid: Pid,
    pub command: Option<String>,
}

/// `command.trimStart().split(/\s/, 1)[0]`: argv[0] of a command line. Cut at the first whitespace, so an
/// executable under a path with a space is not recognised (known ceiling: an unknown owner, never a wrong
/// one; the app bundle test below is the space-tolerant exception).
pub fn argv0(command: &str) -> &str {
    let rest = command.trim_start_matches(is_js_whitespace);
    rest.split(is_js_whitespace).next().unwrap_or("")
}

/// `path.slice(path.lastIndexOf("/") + 1)`.
pub fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `^\/(?:(?! \/).)*<bundle>(?:\s|$)`: the command's own executable is a macOS app's MAIN binary
/// (`bundle` = `/Cursor.app/Contents/MacOS/Cursor`). The path may contain spaces ("/Users/John Doe/…"), so
/// it cannot be cut at the first one; what it may not contain before the bundle is ` /` (the start of a
/// second, absolute-path ARGUMENT: `vim /Applications/Cursor.app/…`) or a line break. Helpers ("Cursor
/// Helper (Plugin)") do not match. Written by hand: the look-ahead has no `regex` equivalent.
pub fn is_app_main_binary(command: &str, bundle: &str) -> bool {
    if !command.starts_with('/') {
        return false;
    }
    for (p, _) in command.match_indices(bundle) {
        if p < 1 {
            continue;
        }
        // The look-ahead runs at every consumed position 1..p, and the one at p-1 sees into the bundle.
        let Some(scanned) = command.get(1..=p) else {
            continue;
        };
        if scanned.contains(" /")
            || command
                .get(1..p)
                .is_some_and(|prefix| prefix.chars().any(is_js_line_terminator))
        {
            // A longer prefix contains the same text: no later occurrence can match either.
            return false;
        }
        let after = command.get(p + bundle.len()..).unwrap_or("");
        if after.chars().next().is_none_or(is_js_whitespace) {
            return true;
        }
    }
    false
}

/// The hook's ancestor chain, nearest first: our parent, then up to [`procs::ANCESTOR_DEPTH`] of its
/// ancestors, each with its command line (`[process.ppid, ...pidAncestors(process.ppid)]`).
pub fn ancestor_chain() -> Vec<Ancestor> {
    let parent = Pid(std::os::unix::process::parent_id());
    std::iter::once(parent)
        .chain(procs::ancestors(parent, procs::ANCESTOR_DEPTH))
        .map(|pid| Ancestor {
            pid,
            command: procs::command_line(pid),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv0_and_basename() {
        assert_eq!(argv0("  /a/b c d"), "/a/b");
        assert_eq!(argv0("\u{a0}x\ty"), "x");
        assert_eq!(argv0(""), "");
        assert_eq!(basename("/a/b"), "b");
        assert_eq!(basename("b"), "b");
        assert_eq!(basename("/a/"), "");
    }

    #[test]
    fn app_main_binary() {
        const B: &str = "/Cursor.app/Contents/MacOS/Cursor";
        assert!(is_app_main_binary(
            "/Applications/Cursor.app/Contents/MacOS/Cursor",
            B
        ));
        assert!(is_app_main_binary(
            "/Users/John Doe/Cursor.app/Contents/MacOS/Cursor --x",
            B
        ));
        assert!(is_app_main_binary(
            "/A/Cursor.app/Contents/MacOS/Cursor\u{3000}",
            B
        ));
        assert!(!is_app_main_binary(
            "/A/Cursor.app/Contents/MacOS/CursorX",
            B
        ));
        assert!(!is_app_main_binary(
            "vim /Applications/Cursor.app/Contents/MacOS/Cursor",
            B
        ));
        assert!(!is_app_main_binary(
            "/usr/bin/x /Applications/Cursor.app/Contents/MacOS/Cursor",
            B
        ));
        assert!(!is_app_main_binary(
            "/a\n/Cursor.app/Contents/MacOS/Cursor",
            B
        ));
        assert!(
            !is_app_main_binary("/Cursor.app/Contents/MacOS/Cursor", B),
            "needs a dir before the bundle"
        );
        assert!(is_app_main_binary(
            "/x/Cursor.app/Contents/MacOS/CursorY /x/Cursor.app/Contents/MacOS/Cursor",
            "/Contents/MacOS/CursorY"
        ));
    }
}
