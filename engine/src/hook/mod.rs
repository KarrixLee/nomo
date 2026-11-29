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

use std::io::Read;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::base::json::{LenientStr, LenientTrue, from_object_text};

/// The agent's hook event on stdin, the fields the engine reads. Every field is lenient (a wrong type
/// reads as absent, as TypeScript's `typeof` checks do) and borrowed from the stdin buffer; the open
/// sub-objects (`tool_input`, `background_tasks`) stay raw JSON text until a reader needs them.
#[derive(Default, Deserialize)]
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

/// Read the hook event from `stdin`: at most [`HOOK_STDIN_LIMIT`] bytes are kept. A larger event is
/// ignored (`None`, plan 5.6 D13) but still READ TO THE END into a sink, so the agent writing it never
/// blocks or sees EPIPE. The text is decoded as UTF-8 with replacement characters (as Node decodes stdin)
/// and passed through [`crate::base::json::prepare`], ready for [`HookInput::parse`].
pub fn read_stdin_event(stdin: impl Read) -> Option<String> {
    read_event_with_limit(stdin, HOOK_STDIN_LIMIT)
}

fn read_event_with_limit(mut stdin: impl Read, limit: usize) -> Option<String> {
    let mut buf = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let read = stdin.by_ref().take(cap).read_to_end(&mut buf);
    if read.is_err() || buf.len() > limit {
        let _ = std::io::copy(&mut stdin, &mut std::io::sink());
        return None;
    }
    let text = match String::from_utf8(buf) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Some(crate::base::json::prepare(&text).into_owned())
}

/// The user's words and the tool's input (file contents, commands) never reach a `Debug` print, a trace
/// or a panic message: only whether they were present.
impl std::fmt::Debug for HookInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let present = |p: bool| if p { "<redacted>" } else { "<absent>" };
        f.debug_struct("HookInput")
            .field("session_id", &self.session_id.get())
            .field("hook_event_name", &self.hook_event_name.get())
            .field("tool_name", &self.tool_name.get())
            .field("tool_input", &present(self.tool_input.is_some()))
            .field("prompt", &present(self.prompt.get().is_some()))
            .field("message", &present(self.message.get().is_some()))
            .field("source", &self.source.get())
            .field("trigger", &self.trigger.get())
            .field("notification_type", &self.notification_type.get())
            .field("is_interrupt", &self.is_interrupt.0)
            .field("cwd", &self.cwd.get())
            .finish_non_exhaustive()
    }
}

impl<'a> HookInput<'a> {
    /// Parse hook stdin as [`read_stdin_event`] returned it. Not a JSON object → `None`: the hook exits 0
    /// in silence.
    pub fn parse(stdin: &'a str) -> Option<Self> {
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

    /// Counts how much of an oversized event was consumed: all of it, or the writer would block / EPIPE.
    struct CountingReader {
        remaining: usize,
        consumed: usize,
    }

    impl std::io::Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.remaining);
            buf[..n].fill(b' ');
            self.remaining -= n;
            self.consumed += n;
            Ok(n)
        }
    }

    #[test]
    fn oversized_events_are_ignored_but_drained() {
        let mut reader = CountingReader {
            remaining: 5000,
            consumed: 0,
        };
        assert_eq!(read_event_with_limit(&mut reader, 1024), None);
        assert_eq!(reader.consumed, 5000, "the whole event was read to the end");
        let small = br#"{"session_id":"s","x":"\ud800","x":"y"}"#;
        assert_eq!(
            read_event_with_limit(&small[..], 1024).as_deref(),
            Some(r#"{"session_id":"s","x":"y"}"#),
            "prepared on the way in"
        );
        assert_eq!(
            read_event_with_limit(&b"{\"a\":\"\xff\"}"[..], 1024).as_deref(),
            Some("{\"a\":\"\u{FFFD}\"}")
        );
    }

    #[test]
    fn debug_never_shows_the_prompt_or_tool_input() {
        let input = HookInput::parse(r#"{"session_id":"s","prompt":"my secret plan","tool_input":{"content":"API_KEY=sk-123"},"message":"pw?"}"#).unwrap();
        let shown = format!("{input:?}");
        for secret in ["my secret plan", "API_KEY", "sk-123", "pw?"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("\"s\"") && shown.contains("<redacted>"));
    }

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
