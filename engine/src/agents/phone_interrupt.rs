//! How the helper carries out the phone's `interrupt-session` for each agent (`AgentAdapter.interrupt` and
//! `interruptFlagSuffix`, `adapter.ts`), for the command drain in `helper/commands.rs`.

use super::Agent;
use crate::session::marker::InterruptFlag;

/// The mechanism behind one agent's phone interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneInterrupt {
    /// The helper stamps this flag file; the agent's hook stops the turn at its next tool call.
    Flag(InterruptFlag),
    /// The helper sends `turn/interrupt` over Codex's app-server.
    AppServer,
    /// The helper attaches to the live Muse Code session and stops its turn (`agents/muse/control.rs`).
    Muse,
    /// No seam: a deliberate no-op (Cursor, and a literal this build does not know).
    Unsupported,
}

/// `adapterFor(agent).interrupt` for a record's agent literal (`recordAgent`: missing means `claude`).
/// Devin's status hook reads Claude's `.interrupt` flag (its adapter names no suffix of its own).
pub fn phone_interrupt(agent: &str) -> PhoneInterrupt {
    match Agent::parse(agent) {
        Some(Agent::Claude | Agent::Devin) => PhoneInterrupt::Flag(InterruptFlag::Claude),
        Some(Agent::Antigravity) => PhoneInterrupt::Flag(InterruptFlag::Antigravity),
        Some(Agent::OpenCode) => PhoneInterrupt::Flag(InterruptFlag::OpenCode),
        Some(Agent::Codex) => PhoneInterrupt::AppServer,
        Some(Agent::Muse) => PhoneInterrupt::Muse,
        Some(Agent::Cursor) | None => PhoneInterrupt::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_agent_dispatch_matches_the_adapters() {
        assert_eq!(
            phone_interrupt("claude"),
            PhoneInterrupt::Flag(InterruptFlag::Claude)
        );
        assert_eq!(
            phone_interrupt("devin"),
            PhoneInterrupt::Flag(InterruptFlag::Claude)
        );
        assert_eq!(
            phone_interrupt("antigravity"),
            PhoneInterrupt::Flag(InterruptFlag::Antigravity)
        );
        assert_eq!(
            phone_interrupt("opencode"),
            PhoneInterrupt::Flag(InterruptFlag::OpenCode)
        );
        assert_eq!(phone_interrupt("codex"), PhoneInterrupt::AppServer);
        assert_eq!(phone_interrupt("muse"), PhoneInterrupt::Muse);
        assert_eq!(phone_interrupt("cursor"), PhoneInterrupt::Unsupported);
        assert_eq!(phone_interrupt("futureagent"), PhoneInterrupt::Unsupported);
    }
}
