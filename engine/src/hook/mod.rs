//! The Claude/Codex status pipeline (`core/hook.ts`). Synchronous: no async runtime on the normal path.
//!
//! M2 brings the typed hook input and the op planner with the blob/envelope composition (needed by the
//! foundation's vectors); the pipeline driver, guards, interrupt and stash arrive in M3.

pub mod guards;
pub mod interrupt;
pub mod notify;
pub mod notify_wire;
pub mod plan;
pub mod run;
pub mod stash;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::base::json::{LenientStr, LenientTrue, from_object_text};

/// The agent's hook event on stdin, the fields the engine reads. Every field is lenient (a wrong type
/// reads as absent, as TypeScript's `typeof` checks do) and borrowed from the stdin buffer; the open
/// sub-objects (`tool_input`, `background_tasks`) stay raw JSON text until a reader needs them.
#[derive(Debug, Default, Deserialize)]
pub struct HookInput<'a> {
    #[serde(borrow, default)]
    pub session_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub hook_event_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_input: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub source: LenientStr<'a>,
    #[serde(borrow, default)]
    pub trigger: LenientStr<'a>,
    #[serde(borrow, default)]
    pub notification_type: LenientStr<'a>,
    #[serde(borrow, default)]
    pub message: LenientStr<'a>,
    #[serde(default)]
    pub is_interrupt: LenientTrue,
    #[serde(borrow, default)]
    pub background_tasks: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub cwd: LenientStr<'a>,
    #[serde(borrow, default)]
    pub transcript_path: LenientStr<'a>,
    #[serde(borrow, default)]
    pub prompt: LenientStr<'a>,
    #[serde(borrow, default)]
    pub turn_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub agent_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub agent_type: LenientStr<'a>,
}

/// The most hook stdin the engine will parse. Real events are kilobytes; a `tool_input` carrying a large
/// file edit can reach megabytes. Past this the event is ignored (exit 0, silent), never buffered whole.
pub const HOOK_STDIN_LIMIT: usize = 16 * 1024 * 1024;

impl<'a> HookInput<'a> {
    /// Parse hook stdin, already passed through [`crate::base::json::prepare`] (the bounded reader does
    /// it). Not a JSON object (or too large) → `None`: the hook exits 0 in silence.
    pub fn parse(stdin: &'a str) -> Option<Self> {
        if stdin.len() > HOOK_STDIN_LIMIT {
            return None;
        }
        from_object_text(stdin)
    }

    /// The session id, parsed at the boundary: `None` when absent, empty, or unsafe as a file name (too
    /// long, a `/`, a NUL, `.`/`..`), and such an event produces no frame and no file.
    pub fn session(&self) -> Option<crate::session::SessionId> {
        crate::session::SessionId::parse(self.session_id.get()?)
    }

    /// `hook_event_name`, `""` when absent.
    pub fn event(&self) -> &str {
        self.hook_event_name.get().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_parse_and_refusals() {
        let input = HookInput::parse(r#"{"session_id":"s1","hook_event_name":"PreToolUse","tool_name":5,"tool_input":{"a":[1]},"is_interrupt":"yes","extra":{"x":1}}"#).unwrap();
        assert_eq!(
            (input.session_id.get(), input.event(), input.tool_name.get()),
            (Some("s1"), "PreToolUse", None)
        );
        assert_eq!(input.tool_input.map(RawValue::get), Some(r#"{"a":[1]}"#));
        assert!(!input.is_interrupt.0);
        assert!(HookInput::parse("[1,2]").is_none());
        assert!(HookInput::parse("not json").is_none());
        assert_eq!(HookInput::parse("{}").unwrap().event(), "");
    }
}
