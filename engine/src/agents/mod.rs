//! The `Agent` enum and what differs per agent. Adapter logic lives in this module's children, never as
//! `if agent == codex` branches in `hook/` or `helper/` (`adapter.ts` `AgentAdapter`, `adapterFor`).
//!
//! The TypeScript `AgentAdapter` interface has six implementations with optional seams; the Rust hook
//! pipeline needs only Claude's and Codex's, so they are plain functions in `claude.rs` and `codex/`,
//! dispatched once by [`Agent`] in `hook/run.rs` and `hook/guards.rs` (no trait with one caller).

pub mod antigravity;
pub mod app_gate;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod cursor_approval;
pub mod cursor_question;
pub mod devin;
pub mod installer_lines;
pub mod locate;
pub mod muse;
pub mod owner;
pub mod phone_interrupt;
pub mod producer;
pub mod tails;
pub mod title;
pub mod title_repair;

use crate::base::procs::Pid;
use crate::session::SessionId;

/// The integrations this engine speaks for (`AgentKind`). The wire literal is part of the contract: it is
/// sealed as the blob's `agent`, stored as the record's `agent`, and names `last-hook-<agent>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    Claude,
    Codex,
    OpenCode,
    Cursor,
    Antigravity,
    Devin,
    /// Muse Code. Its rows wait for an app that can draw them ([`app_gate`]).
    Muse,
}

impl Agent {
    pub const ALL: [Agent; 7] = [
        Agent::Claude,
        Agent::Codex,
        Agent::OpenCode,
        Agent::Cursor,
        Agent::Antigravity,
        Agent::Devin,
        Agent::Muse,
    ];

    /// The frozen wire literal.
    pub const fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::OpenCode => "opencode",
            Agent::Cursor => "cursor",
            Agent::Antigravity => "antigravity",
            Agent::Devin => "devin",
            Agent::Muse => "muse",
        }
    }

    /// The agent a wire literal names, or `None` for a literal this build does not know.
    pub fn parse(s: &str) -> Option<Agent> {
        Agent::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// The blob/record `agent` key: OMITTED for Claude (absent means Claude to every reader, and a Claude
    /// blob stays byte-identical to the pre-Codex shape), the agent's own literal for everyone else.
    pub const fn wire_key(self) -> Option<&'static str> {
        match self {
            Agent::Claude => None,
            other => Some(other.as_str()),
        }
    }
}

/// The phone-interrupt mechanism an agent uses (`AgentAdapter.interrupt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptMode {
    /// The status hook reads a flag file and stops the turn with one stdout line (Claude, OpenCode).
    HookFlag,
    /// The helper interrupts the turn over Codex's app-server.
    AppServer,
    /// No phone interrupt from the status hook.
    None,
}

impl Agent {
    /// How this agent's turn is interrupted from the phone (`adapter.interrupt`).
    pub const fn interrupt_mode(self) -> InterruptMode {
        match self {
            Agent::Claude | Agent::OpenCode => InterruptMode::HookFlag,
            Agent::Codex => InterruptMode::AppServer,
            // Muse's is the helper's own short connection (`agents/muse/control.rs`), not its status hook.
            Agent::Cursor | Agent::Antigravity | Agent::Devin | Agent::Muse => InterruptMode::None,
        }
    }
}

/// One tracked session as the creation guards see it (`TrackedSessionLite`): a thin projection of a
/// record on disk and its file name.
#[derive(Debug, Clone)]
pub struct TrackedSession {
    pub session_id: SessionId,
    /// A whole-number `pid` (a fractional or non-number one can never equal a hook's pid).
    pub pid: Option<Pid>,
    /// `provisional === true`.
    pub provisional: bool,
    /// The record's `agent` when it is a string, verbatim (a newer peer install may stamp a literal this
    /// build does not know: each reader asks for the ONE kind it wants).
    pub agent: Option<String>,
    /// `ts ?? 0` for ordering.
    pub ts: f64,
}

impl TrackedSession {
    /// `agentKindOf(agent) === "claude"`: missing, empty or non-string means Claude.
    pub fn is_claude(&self) -> bool {
        matches!(self.agent.as_deref(), None | Some("" | "claude"))
    }

    /// `agent === "codex"`, exactly.
    pub fn is_codex(&self) -> bool {
        self.agent.as_deref() == Some("codex")
    }
}

/// The sub-status key a tool maps to, before it runs (`TOOL_DETAIL`: the Claude and Codex tables merged;
/// they share no names, so one lookup serves whichever agent fired). Unknown tools, MCP tools included,
/// get no detail rather than a wrong guess.
pub fn tool_detail(tool_name: &str) -> Option<&'static str> {
    claude::tool_detail(tool_name).or_else(|| codex::tool_detail(tool_name))
}

/// The cap on a free-text `detail` (a question preview, a computer-use app list): code points, including
/// the `…` that marks a cut (`USER_INPUT_DETAIL_MAX`, `clipDetail`).
pub const USER_INPUT_DETAIL_MAX: usize = 240;

/// Cut a free-text detail to [`USER_INPUT_DETAIL_MAX`] code points, ending in `…` when cut.
pub fn clip_detail(text: &str) -> String {
    use crate::base::jsstr::{code_point_len, code_point_prefix};
    if code_point_len(text) <= USER_INPUT_DETAIL_MAX {
        text.to_owned()
    } else {
        format!("{}…", code_point_prefix(text, USER_INPUT_DETAIL_MAX - 1))
    }
}

/// What an agent's question-answer channel carries beside the picked labels (`AgentAdapter.answerExtras`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerExtras {
    /// Typed "Other" text and per-question notes.
    All,
    /// Typed "Other" only (Codex, NOM-63: the app-server answer has no notes field; OpenCode likewise).
    OtherOnly,
    /// Neither.
    None,
}

/// The approval-hold capabilities (M4), as exhaustive matches: an eighth agent must fail to compile here
/// rather than inherit whichever answer it happened to fall into (`HOLD_BLOCKS_DIALOG`'s rule).
impl Agent {
    /// `HOLD_BLOCKS_DIALOG`: does a hold on this agent freeze a user-facing dialog while it runs? It
    /// decides one thing: whether the initial decision POST retries after a TIMEOUT (never where a
    /// dialog is frozen behind it; always where nothing waits on it).
    pub const fn hold_blocks_dialog(self) -> bool {
        match self {
            // Muse: true for the hook hold; over its session connection its own dialog is on screen, and one
            // POST that is not retried after a timeout costs nothing there.
            Agent::Claude | Agent::Codex | Agent::Antigravity | Agent::Devin | Agent::Muse => true,
            // OpenCode's own prompt is already on screen; Cursor never holds.
            Agent::OpenCode | Agent::Cursor => false,
        }
    }

    /// `AgentAdapter.allowMode`: can an Allow carry `updatedPermissions` (`setMode`)? Codex rejects the
    /// whole decision when that field is present.
    pub const fn allows_mode_switch(self) -> bool {
        matches!(self, Agent::Claude)
    }

    /// `AgentAdapter.answerExtras`.
    pub const fn answer_extras(self) -> AnswerExtras {
        match self {
            Agent::Claude | Agent::Devin | Agent::Muse => AnswerExtras::All,
            Agent::Codex | Agent::OpenCode => AnswerExtras::OtherOnly,
            Agent::Cursor | Agent::Antigravity => AnswerExtras::None,
        }
    }
}

/// `^[A-Za-z0-9_-][A-Za-z0-9._-]{0,127}$`: the conservative id shape the Cursor, Devin and Antigravity
/// producers accept from stdin before an id becomes a file name (no slash, no leading dot, bounded).
/// Stricter than [`crate::session::SessionId::parse`], which every id then also passes.
pub fn hook_safe_id(id: &str) -> Option<crate::session::SessionId> {
    let bytes = id.as_bytes();
    let first_ok = bytes
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-');
    let ok = first_ok
        && bytes.len() <= 128
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        crate::session::SessionId::parse(id)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_round_trip_and_claude_is_omitted() {
        for agent in Agent::ALL {
            assert_eq!(Agent::parse(agent.as_str()), Some(agent));
        }
        assert_eq!(Agent::parse("gemini"), None);
        assert_eq!(Agent::Claude.wire_key(), None);
        assert_eq!(Agent::Devin.wire_key(), Some("devin"));
    }

    /// AG-149: the Cursor adapter has no approval seam, no allow-mode and no phone interrupt: a Cursor
    /// hold never freezes a dialog, an Allow never carries a mode switch, nothing detects an interrupt.
    #[test]
    fn cursor_has_no_hold_mode_or_interrupt_seam() {
        assert!(!Agent::Cursor.hold_blocks_dialog());
        assert!(!Agent::Cursor.allows_mode_switch());
        assert_eq!(Agent::Cursor.interrupt_mode(), InterruptMode::None);
        assert_eq!(Agent::Cursor.answer_extras(), AnswerExtras::None);
        assert_eq!(Agent::Cursor.wire_key(), Some("cursor"));
        assert_eq!(Agent::parse("cursor"), Some(Agent::Cursor));
    }

    /// AD-09: the TypeScript adapters' OPTIONAL seams exist only where `adapter.ts` declares them. Rust has
    /// no adapter objects: each seam is a per-agent predicate (or an `agent == …` guard in the hook), so
    /// this pins every predicate's answer across [`Agent::ALL`] to the TypeScript table, and the hook's
    /// Claude-only / Codex-only seams to their guards.
    #[test]
    fn optional_seams_match_the_typescript_adapters() {
        /// One seam: its TypeScript name, the Rust predicate, and the agents TypeScript gives it to.
        type Seam<'f> = (&'static str, &'f dyn Fn(Agent) -> bool, &'static [Agent]);
        use crate::session::record::Record;
        // A current Codex `request_user_input`: the pending-attention seams answer for it.
        const ASK: &str = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","arguments":"{\"questions\":[{\"header\":\"Scope\",\"question\":\"Which files?\"}]}"}}"#;
        let title_repair = |a: Agent| {
            let now = crate::base::clock::UnixMillis(1_800_000_000_000);
            // The two shapes a repair is due for: an empty title (Codex), a fresh done row (the chat apps).
            [
                format!(
                    r#"{{"agent":"{}","title":"","lastEvent":"working","ts":{}}}"#,
                    a.as_str(),
                    now.0
                ),
                format!(
                    r#"{{"agent":"{}","title":"","lastEvent":"done","ts":{}}}"#,
                    a.as_str(),
                    now.0
                ),
            ]
            .iter()
            .any(|text| title_repair::due(&Record::parse(text).unwrap(), now))
        };
        let seams: [Seam<'_>; 7] = [
            (
                "discoverLive",
                &|a| codex::live::is_discovery_agent(a.as_str()),
                &[Agent::Codex],
            ),
            (
                "pidTurnActive",
                &|a| crate::helper::nets::provisional::has_turn_probe(a.as_str()),
                &[Agent::Codex],
            ),
            (
                "locateTuiPid",
                &|a| locate::has_locator(a.as_str()),
                &[Agent::Claude, Agent::Codex, Agent::OpenCode],
            ),
            (
                "tailShowsPendingApproval",
                &|a| tails::ApprovalTail::of(a.as_str()).is_some(),
                &[Agent::Claude, Agent::Codex],
            ),
            (
                "tailPendingAttentionKind/Detail",
                &|a| {
                    tails::ApprovalTail::of(a.as_str())
                        .and_then(|t| t.user_input(ASK))
                        .is_some()
                },
                &[Agent::Codex],
            ),
            (
                "completedTurnWaitState/Evidence",
                &|a| codex::plan_picker::has_completed_turn_wait(a.as_str()),
                &[Agent::Codex],
            ),
            (
                "titleRepair",
                &title_repair,
                &[
                    Agent::Codex,
                    Agent::Cursor,
                    Agent::Antigravity,
                    Agent::Devin,
                ],
            ),
        ];
        for (seam, has, expected) in seams {
            let with: Vec<Agent> = Agent::ALL.into_iter().filter(|a| has(*a)).collect();
            assert_eq!(with, expected, "{seam}");
        }

        // The hook's adapter seams are guarded inline: every call sits in a statement (back to the
        // previous `;`, `{` or `}`) that also requires its agent (Claude: isHeadless/isDesktop/
        // forkResumePredecessor/clearPredecessor; Codex: isChildSessionGhost, sessionCreationSuppression,
        // which also carries isInternalSessionGhost). `/clear` lineage names its guard in a binding.
        let hook = include_str!("../hook/run.rs");
        let statement = |at: usize| &hook[hook[..at].rfind([';', '{', '}']).unwrap_or(0)..at];
        let lineage = hook.find("let clear_lineage =").unwrap();
        assert!(
            statement(lineage + hook[lineage..].find(';').unwrap())
                .contains("agent == Agent::Claude")
        );
        for (call, guard) in [
            ("claude::clear_predecessor(", "if clear_lineage"),
            ("claude::fork_resume_predecessor(", "agent == Agent::Claude"),
            ("claude::headless_invocation(", "agent == Agent::Claude"),
            ("claude::desktop_invocation(", "agent == Agent::Claude"),
            ("ghost::child_session_ghost(", "agent == Agent::Codex"),
            ("ghost::creation_suppression(", "agent == Agent::Codex"),
        ] {
            let calls: Vec<usize> = hook.match_indices(call).map(|(i, _)| i).collect();
            assert!(!calls.is_empty(), "{call}");
            for at in calls {
                assert!(
                    statement(at).contains(guard),
                    "{call} must be guarded by `{guard}`"
                );
            }
        }
    }
}
