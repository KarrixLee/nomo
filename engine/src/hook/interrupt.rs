//! The phone interrupt for hook-flag agents (Claude): the turn boundaries that retire a flag, and the one
//! stdout line that stops a turn from a tool hook (`hook.ts` `interruptHookOutput`, `clearsInterruptFlag`,
//! `INTERRUPT_STOP_REASON`).
//!
//! Verified on Claude Code 2.1.296: `continue:false` ends the turn and leaves the session at the prompt;
//! from `PreToolUse` it does NOT block the tool it fired on, hence the explicit deny; and no Stop hook fires
//! afterwards, so the event that stopped the turn reports the done itself (see `run.rs`).

use std::io::Write;

use super::HookInput;
use super::plan::has_running_background_agent;

/// What the Claude Code TUI shows, and what stays in the conversation, when the phone interrupts.
pub const INTERRUPT_STOP_REASON: &str = "Interrupted from Nomo";

/// The `PreToolUse` line: stop the turn AND deny the tool it fired on.
const PRE_TOOL_USE_LINE: &str = r#"{"continue":false,"stopReason":"Interrupted from Nomo","hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Interrupted from Nomo"}}"#;
/// The `PostToolUse` / `PostToolUseFailure` line (a failed tool fires no `PostToolUse`, so it is a tool
/// boundary too; not device-verified on that event, and the flag is not consumed, so the next `PreToolUse`
/// still stops the turn if Claude Code ignores it there).
const POST_TOOL_USE_LINE: &str = r#"{"continue":false,"stopReason":"Interrupted from Nomo"}"#;

/// `interruptHookOutput`: the exact line that stops a turn from this event, or `None` for an event that
/// cannot.
pub fn interrupt_line(hook_name: &str) -> Option<&'static str> {
    match hook_name {
        "PreToolUse" => Some(PRE_TOOL_USE_LINE),
        "PostToolUse" | "PostToolUseFailure" => Some(POST_TOOL_USE_LINE),
        _ => None,
    }
}

/// `clearsInterruptFlag`: events that end or begin a turn retire a pending interrupt (it must never reach
/// the next turn). Not every Stop is a turn end: with a background subagent in flight the row stays
/// working and the interrupt is still owed.
pub fn clears_interrupt_flag(input: &HookInput<'_>) -> bool {
    match input.event() {
        "Stop" => !has_running_background_agent(input),
        "UserPromptSubmit" | "StopFailure" | "SessionEnd" => true,
        _ => false,
    }
}

/// Write the line and flush it before the hook goes on (Claude Code acts on it once this process exits).
/// A closed stdout is ignored: the done must still be recorded and sent (the Rust runtime ignores
/// SIGPIPE, so a gone reader is an error value here, never a signal).
pub fn write_interrupt_line(out: &mut impl Write, line: &str) {
    let _ = out
        .write_all(line.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_byte_exact() {
        assert_eq!(
            interrupt_line("PreToolUse"),
            Some(
                r#"{"continue":false,"stopReason":"Interrupted from Nomo","hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Interrupted from Nomo"}}"#
            )
        );
        assert_eq!(
            interrupt_line("PostToolUseFailure"),
            Some(r#"{"continue":false,"stopReason":"Interrupted from Nomo"}"#)
        );
        assert_eq!(interrupt_line("UserPromptSubmit"), None);
        let mut out = Vec::new();
        write_interrupt_line(&mut out, "x");
        assert_eq!(out, b"x\n");
    }

    #[test]
    fn turn_boundaries() {
        let parse = |t: &'static str| HookInput::parse(t, Box::leak(Box::new(None))).unwrap();
        assert!(clears_interrupt_flag(&parse(
            r#"{"hook_event_name":"Stop"}"#
        )));
        assert!(!clears_interrupt_flag(&parse(
            r#"{"hook_event_name":"Stop","background_tasks":[{"type":"subagent","status":"running"}]}"#
        )));
        assert!(clears_interrupt_flag(&parse(
            r#"{"hook_event_name":"SessionEnd"}"#
        )));
        assert!(!clears_interrupt_flag(&parse(
            r#"{"hook_event_name":"PreToolUse"}"#
        )));
    }

    #[test]
    fn clears_interrupt_flag_vectors() {
        for row in crate::crypto::vectors::rows("ledger-hook-interrupt.json") {
            let name = crate::crypto::vectors::str_at(&row, "/name");
            let mut stdin = row["input"]["input"].as_object().cloned().unwrap();
            stdin.insert(
                "hook_event_name".to_owned(),
                row["input"]["hookName"].clone(),
            );
            let text = serde_json::Value::Object(stdin).to_string();
            let mut scratch = None;
            let input = HookInput::parse(&text, &mut scratch).unwrap();
            assert_eq!(
                Some(clears_interrupt_flag(&input)),
                row["expected"]["clears"].as_bool(),
                "{name}"
            );
        }
    }
}
