//! "Which live process is this session's interactive TUI?" (`AgentAdapter.locateTuiPid`:
//! `claudeLocateTuiPid`, `codexLocateTuiPid`, `opencodeLocateTuiPid` in `adapter.ts:1517-1720`), for Open on
//! Mac (the `focus-terminal` command) and the helper's Codex ownership checks.
#![allow(
    clippy::unused_async,
    reason = "M6 in progress: the body is not ported yet"
)]

use crate::base::procs::Pid;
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

/// `adapterFor(agent).locateTuiPid({sessionId, record}, {note})`. M6 IN PROGRESS: not ported yet.
pub async fn locate_tui_pid(
    _agent: &str,
    _id: &SessionId,
    _record: &Record,
    _seams: &Seams,
) -> Located {
    Located {
        pid: None,
        reason: Some(LocateReason::NoCandidate),
    }
}
