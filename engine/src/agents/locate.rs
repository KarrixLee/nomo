//! "Which live process is this session's interactive TUI?" (`AgentAdapter.locateTuiPid`:
//! `claudeLocateTuiPid`, `codexLocateTuiPid`, `opencodeLocateTuiPid` in `adapter.ts:1517-1720`, plus
//! `terminal-focus.ts` `ancestryContainsHerdr` and the tty-less half of `owningTerminalApp`), for Open on
//! Mac (the `focus-terminal` command) and the helper's Codex ownership checks. HOW to raise the window is
//! the focus service's half; only WHICH process belongs here.

use crate::base::jsstr::is_js_whitespace;
use crate::base::procs::{self, Pid};
use crate::base::seams::Seams;
use crate::session::SessionId;
use crate::session::record::Record;

/// `LocateTuiReason`: why a pid was (or was not) picked; the trace vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocateReason {
    /// The record's own pid is a live TUI.
    RecordPid,
    /// The `codex-pid-<n>` provisional sentinel names a live TUI.
    SentinelPid,
    /// Exactly one live TUI runs in the record's origin cwd.
    CwdUnique,
    /// The strictly closest process start to the session's start.
    StartTime,
    /// The session's front-end is the Codex desktop app; its GUI process was found.
    DesktopApp,
    /// Nothing correlated, but the machine has exactly one TUI.
    OnlyCandidate,
    /// Two or more equally plausible TUIs: deliberately no guess.
    Ambiguous,
    /// No live TUI at all (or no usable pid).
    NoCandidate,
    /// The process scan itself failed.
    Error,
}

impl LocateReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            LocateReason::RecordPid => "record-pid",
            LocateReason::SentinelPid => "sentinel-pid",
            LocateReason::CwdUnique => "cwd-unique",
            LocateReason::StartTime => "start-time",
            LocateReason::DesktopApp => "desktop-app",
            LocateReason::OnlyCandidate => "only-candidate",
            LocateReason::Ambiguous => "ambiguous",
            LocateReason::NoCandidate => "no-candidate",
            LocateReason::Error => "error",
        }
    }
}

/// What a locate found: the pid (when one was picked) and the reason noted on the way (`deps.note`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Located {
    pub pid: Option<Pid>,
    pub reason: Option<LocateReason>,
}

/// Does this agent (record `agent` literal) have a TUI locator? (`adapter.locateTuiPid` present: Claude,
/// Codex, OpenCode.)
pub fn has_locator(agent: &str) -> bool {
    matches!(agent, "claude" | "codex" | "opencode")
}

/// `adapterFor(agent).locateTuiPid({sessionId, record}, {note})`: the pid and the reason noted. An agent
/// with no locator (see [`has_locator`]) finds nothing and notes nothing.
pub fn locate_tui_pid(agent: &str, id: &SessionId, record: &Record, seams: &Seams) -> Located {
    let tag = seams.proc_tag.as_deref();
    match agent {
        "claude" => claude_locate(record, tag),
        "codex" => crate::agents::codex::locate::locate_tui_pid(id, record, tag),
        "opencode" => opencode_locate(record, tag),
        _ => Located {
            pid: None,
            reason: None,
        },
    }
}

/// `pidCommand`: one process's command line, without the suite's `NOMO_TEST_PROC_TAG` prefix.
pub fn untagged_command(pid: Pid, proc_tag: Option<&str>) -> Option<String> {
    let command = procs::command_line(pid)?;
    let untagged = match proc_tag
        .and_then(|tag| command.strip_prefix(tag))
        .and_then(|rest| rest.strip_prefix(' '))
    {
        Some(rest) => rest.to_owned(),
        None => command,
    };
    (!untagged.is_empty()).then_some(untagged)
}

/// The record's pid as the locators require it: a finite number above 0 that names a possible process.
fn record_pid(record: &Record) -> Option<Pid> {
    record
        .number_field("pid")
        .filter(|p| *p > 0.0)
        .and_then(Pid::from_f64)
}

/// `pid` then its ancestors (`[pid, ...pidAncestors(pid)]`), each with its untagged command line.
fn chain_commands(pid: Pid, proc_tag: Option<&str>) -> impl Iterator<Item = (Pid, Option<String>)> {
    std::iter::once(pid)
        .chain(procs::ancestors(pid, procs::ANCESTOR_DEPTH))
        .map(move |p| (p, untagged_command(p, proc_tag)))
}

fn found(pid: Pid, reason: LocateReason) -> Located {
    Located {
        pid: Some(pid),
        reason: Some(reason),
    }
}

fn no_candidate() -> Located {
    Located {
        pid: None,
        reason: Some(LocateReason::NoCandidate),
    }
}

/// `claudeLocateTuiPid`: the record's own pid IS the `claude` TUI; the check is that it still owns a
/// window. Under herdr (the pid or an ancestor IS a herdr process) its own tty is meaningless — focus
/// correlates the herdr PANE — so it is accepted as is; under a tty-less desktop owner (the Claude app) a
/// conversation window is a GUI window raised by bundle id; otherwise it must hold a REAL controlling tty.
/// A Claude BACKGROUND/forked session records a daemon-hosted ppid that always reads "??" while its herdr
/// tab is open — the tty-only rule silently no-opped "Open on Mac" for every one of them (field report
/// 2026-08-02); the desktop clause is the same bug in its second shape. Both are safe on a dead pid: it
/// has no ancestry and no argv, so a stale record is never resurrected onto a live window.
fn claude_locate(record: &Record, proc_tag: Option<&str>) -> Located {
    let Some(pid) = record_pid(record) else {
        return no_candidate();
    };
    if chain_commands(pid, proc_tag).any(|(_, c)| c.as_deref().is_some_and(is_herdr_command)) {
        return found(pid, LocateReason::RecordPid);
    }
    // WHY the focus module's own owner rule and not the hook's desktop classifier: the question here is
    // "will terminal focus be able to raise a window for this pid?", and only its own rule answers that.
    if owning_app_is_ttyless(pid, proc_tag) {
        return found(pid, LocateReason::RecordPid);
    }
    let real_tty = procs::process(pid)
        .and_then(|p| p.tty)
        .and_then(procs::tty_name)
        .is_some_and(|name| procs::is_real_tty(crate::base::jsstr::js_trim(&name)));
    if real_tty {
        found(pid, LocateReason::RecordPid)
    } else {
        no_candidate()
    }
}

/// `opencodeLocateTuiPid`: the DESKTOP app's Electron main, or nothing. The record's pid is whatever hosts
/// the OpenCode server; its ANCESTRY tells desktop (the plugin is resident in the app's node utility
/// process, under `…/OpenCode.app/Contents/MacOS/OpenCode`) from CLI / `opencode serve`, which is
/// unsupported on purpose: that session belongs to the server, not to any terminal window, and raising
/// whoever launched it would be a button that lies. Deliberately NOT a table scan: the ancestry IS the
/// evidence, and a dead pid has none.
fn opencode_locate(record: &Record, proc_tag: Option<&str>) -> Located {
    let Some(pid) = record_pid(record) else {
        return no_candidate();
    };
    chain_commands(pid, proc_tag)
        .find(|(_, c)| {
            c.as_deref()
                .is_some_and(|c| c.contains("/OpenCode.app/Contents/MacOS/"))
        })
        .map_or_else(no_candidate, |(p, _)| found(p, LocateReason::DesktopApp))
}

/// `isHerdrCommand`: the executable (first token, one surrounding quote stripped) is `herdr` or ends in
/// `/herdr`.
fn is_herdr_command(command: &str) -> bool {
    let Some(first) = command.split(is_js_whitespace).find(|t| !t.is_empty()) else {
        return false;
    };
    let first = first.strip_prefix(['\'', '"']).unwrap_or(first);
    let exe = first.strip_suffix(['\'', '"']).unwrap_or(first);
    exe == "herdr" || exe.ends_with("/herdr")
}

/// `/(?:^|\/)<name>(?:\s|$)/`: `name` as an executable token (start or after `/`, then the end or
/// whitespace).
fn exe_token(command: &str, name: &str) -> bool {
    command.match_indices(name).any(|(at, _)| {
        let before_ok = command
            .get(..at)
            .and_then(|h| h.chars().next_back())
            .is_none_or(|c| c == '/');
        let after_ok = command
            .get(at + name.len()..)
            .and_then(|t| t.chars().next())
            .is_none_or(is_js_whitespace);
        before_ok && after_ok
    })
}

/// `TERMINAL_APPS` in table order, reduced to what the locate asks: does this command name an owning app,
/// and is that app one that owns no tty (the desktop apps)? The first matching entry wins.
fn terminal_app_ttyless(command: &str) -> Option<bool> {
    let any = |needles: &[&str]| needles.iter().any(|n| command.contains(n));
    let table: [(bool, bool); 12] = [
        (any(&["/Terminal.app/"]), false),
        (any(&["/iTerm.app/", "/iTerm2.app/"]), false),
        (
            any(&["/Ghostty.app/"]) || exe_token(command, "ghostty"),
            false,
        ),
        (
            any(&["/WezTerm.app/"])
                || exe_token(command, "wezterm")
                || exe_token(command, "wezterm-gui"),
            false,
        ),
        (
            any(&["/Alacritty.app/"]) || exe_token(command, "alacritty"),
            false,
        ),
        (any(&["/kitty.app/"]) || exe_token(command, "kitty"), false),
        (any(&["/Hyper.app/"]), false),
        (any(&["/Warp.app/"]), false),
        // `Code Helper` is PATH-ANCHORED: unanchored, the OpenCode desktop app's own Electron helper
        // matched it and resolved to VS Code (observed live 2026-08-19).
        (
            any(&["/Visual Studio Code.app/", "/Code.app/", "/Code Helper"]),
            false,
        ),
        // CASE MATTERS: the bundled `…/claude-code/<version>/claude.app/…` binary does not match, so the
        // owner resolves to the app rather than to the session's own process.
        (any(&["/Claude.app/Contents/"]), true),
        (any(&["/ChatGPT.app/Contents/"]), true),
        (any(&["/OpenCode.app/Contents/"]), true),
    ];
    table
        .into_iter()
        .find_map(|(matches, ttyless)| matches.then_some(ttyless))
}

/// `owningTerminalApp(pid)?.ttyless === true`: walking `pid` then its ancestors, the NEAREST command that
/// names any terminal app decides.
///
/// ponytail: a second copy of the focus module's `TERMINAL_APPS` table (only the tty-less bit); the M7
/// terminal-focus port should own the table and this should call it.
fn owning_app_is_ttyless(pid: Pid, proc_tag: Option<&str>) -> bool {
    chain_commands(pid, proc_tag)
        .find_map(|(_, c)| {
            c.as_deref()
                .filter(|c| !c.is_empty())
                .and_then(terminal_app_ttyless)
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_matchers() {
        assert!(is_herdr_command("/opt/homebrew/bin/herdr server"));
        assert!(is_herdr_command("\"herdr\" x"));
        assert!(!is_herdr_command("/bin/herdrx"));
        assert_eq!(terminal_app_ttyless("/usr/bin/kitty --x"), Some(false));
        assert_eq!(terminal_app_ttyless("/x/notkitty"), None);
        assert_eq!(
            terminal_app_ttyless("/Applications/Claude.app/Contents/MacOS/Claude"),
            Some(true)
        );
        assert_eq!(
            terminal_app_ttyless("/x/claude-code/2.1/claude.app/Contents/MacOS/claude"),
            None
        );
        assert_eq!(
            terminal_app_ttyless(
                "/Applications/OpenCode.app/Contents/Frameworks/OpenCode Helper.app/Contents/MacOS/OpenCode Helper"
            ),
            Some(true),
            "the OpenCode helper is not VS Code's `Code Helper`"
        );
        assert_eq!(terminal_app_ttyless("wezterm-gui start"), Some(false));
    }

    #[test]
    fn no_locator_and_bad_pids_find_nothing() {
        let rec = Record::parse(r#"{"pid":-1}"#).unwrap();
        let id = SessionId::parse("s").unwrap();
        let seams = Seams::from_env(&|_: &str| None);
        assert_eq!(
            locate_tui_pid("cursor", &id, &rec, &seams),
            Located {
                pid: None,
                reason: None
            }
        );
        for agent in ["claude", "opencode"] {
            assert_eq!(
                locate_tui_pid(agent, &id, &rec, &seams).reason,
                Some(LocateReason::NoCandidate)
            );
        }
    }
}
