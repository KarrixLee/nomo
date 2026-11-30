//! The `Agent` enum and the `AgentAdapter` trait. Adapter logic lives here, never as `if agent == codex` elsewhere.
//!
//! M2 brings the enum and the per-agent tool-detail tables the blob needs; the adapter trait arrives with
//! the hook pipeline (M3).

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod devin;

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
}

impl Agent {
    pub const ALL: [Agent; 6] = [
        Agent::Claude,
        Agent::Codex,
        Agent::OpenCode,
        Agent::Cursor,
        Agent::Antigravity,
        Agent::Devin,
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
    /// Typed "Other" only (Codex, NOM-63: the app-server answer has no notes field).
    OtherOnly,
    /// Neither.
    None,
}

/// The approval-hold capabilities (M4), as exhaustive matches: a seventh agent must fail to compile here
/// rather than inherit whichever answer it happened to fall into (`HOLD_BLOCKS_DIALOG`'s rule).
impl Agent {
    /// `HOLD_BLOCKS_DIALOG`: does a hold on this agent freeze a user-facing dialog while it runs? It
    /// decides one thing: whether the initial decision POST retries after a TIMEOUT (never where a
    /// dialog is frozen behind it; always where nothing waits on it).
    pub const fn hold_blocks_dialog(self) -> bool {
        match self {
            Agent::Claude | Agent::Codex | Agent::Antigravity | Agent::Devin => true,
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
            Agent::Claude | Agent::Devin => AnswerExtras::All,
            Agent::Codex => AnswerExtras::OtherOnly,
            Agent::OpenCode | Agent::Cursor | Agent::Antigravity => AnswerExtras::None,
        }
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
}
