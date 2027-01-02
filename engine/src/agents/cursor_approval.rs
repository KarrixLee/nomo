//! Answering a Cursor `beforeShellExecution` from the phone: the opt-in "phone is the gate" mode
//! (NOM-289). Installed only by `nomo setup cursor-install --approvals on`; the `hooks.json` entry IS the switch.
//!
//! THE WIRE (Cursor 3.33.7, `cursor-agent-exec/dist/main.js`): Cursor reads only `deny` (reject) and `ask`
//! (its own prompt, even in Run Everything). `allow` is never read: the hook runs BEFORE Cursor's own
//! check, so a command the hook lets through runs only when Cursor would auto-run it (Run Everything). So a
//! phone Allow prints `allow` (a no-op Cursor may honour one day) and the requirement is stated by the
//! switch and the docs: Cursor's approval mode cannot be read reliably from disk (a per-chat override, the
//! global mode, `permissions.json`, admin policies and Ask mode all decide it, partly in memory).
//!
//! FAIL TO CURSOR'S PROMPT: every path without a phone answer (no pairing, paused approvals, a free
//! pairing, no hold, an expired card, the relay down, the hold's deadline, the entry's own cap) prints
//! `{"permission":"ask"}`, never nothing: the installer writes the entry with `failClosed: true`, so an
//! empty answer (a crash) blocks the command instead of letting it run.
//!
//! GROK BUILD reads `~/.cursor/hooks.json` too and fires a `beforeShellExecution` entry on EVERY
//! `PreToolUse` (its own payload, `hookEventName: "pre_tool_use"`). Such a payload is not ours to gate:
//! it gets `{"decision":"allow"}` at once, which Grok documents as "declines to deny" (its own checks
//! still run).

use serde::Serialize;
use serde_json::{Map, Value};

use super::Agent;
use super::cursor::{CursorInput, session_ids};
use crate::base::clock::UnixMillis;
use crate::base::json::{parse_object, to_js_json};
use crate::hold::run::{HoldCall, HoldEnv, Stdin, run_hold, trace_exit_event};
use crate::hook::HookEnv;
use crate::session::record::Record;

/// The `timeout` the installer writes (seconds; Cursor has no upper cap, a value over an hour only warns).
pub const APPROVAL_TIMEOUT_S: u32 = 86_400;
/// The hold's own deadline (T − 600 s) sits strictly inside the entry's cap (T − 300 s), inside T.
pub const HOLD_DEADLINE_MS: u32 = (APPROVAL_TIMEOUT_S - 600) * 1000;
pub const ENTRY_CAP_MS: u32 = (APPROVAL_TIMEOUT_S - 300) * 1000;

/// No phone answer: Cursor's own prompt.
pub const ASK: &str = r#"{"permission":"ask"}"#;
/// A phone Allow (Cursor ignores it today: its own check then runs the command in Run Everything).
pub const ALLOW: &str = r#"{"permission":"allow"}"#;
/// Another host's payload (Grok Build's `PreToolUse`): no opinion, in that host's words.
pub const NOT_CURSOR: &str = r#"{"decision":"allow"}"#;

const EVENT: &str = "beforeShellExecution";
const DENIED_FROM_PHONE: &str = "Denied from phone";
const DENY_USER_MESSAGE: &str = "Denied from your phone (Nomo).";
const DENY_AGENT_MESSAGE: &str = "The user denied this command from their phone. Do not run it again; ask in chat if you need it.";

/// The Claude-shaped request the shared hold receives. Key order is the stdin's.
#[derive(Debug, Serialize)]
struct PermissionStdin<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
    hook_event_name: &'static str,
    tool_name: &'static str,
    tool_input: ToolInput<'a>,
}

#[derive(Debug, Serialize)]
struct ToolInput<'a> {
    command: &'a str,
}

#[derive(Serialize)]
struct Deny<'a> {
    permission: &'static str,
    user_message: &'static str,
    agent_message: &'a str,
}

/// The hold's emitted line → Cursor's answer. Every allow variant is an allow; a deny carries the phone's
/// note to the agent; anything else (nothing emitted, garbage) is Cursor's own prompt.
pub fn decision(line: Option<&str>) -> String {
    let root = line.filter(|l| !l.is_empty()).and_then(parse_object);
    let d = root
        .as_ref()
        .and_then(|v| v.get("hookSpecificOutput"))
        .and_then(|v| v.get("decision"));
    match d.and_then(|d| d.get("behavior")).and_then(Value::as_str) {
        Some("allow") => ALLOW.to_owned(),
        Some("deny") => {
            let agent_message = d
                .and_then(|d| d.get("message"))
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty() && *m != DENIED_FROM_PHONE)
                .unwrap_or(DENY_AGENT_MESSAGE);
            to_js_json(&Deny {
                permission: "deny",
                user_message: DENY_USER_MESSAGE,
                agent_message,
            })
            .unwrap_or_else(|_| ASK.to_owned())
        }
        _ => ASK.to_owned(),
    }
}

/// Is this Cursor asking about a shell command? The event name only: Grok Build's payloads name
/// `pre_tool_use`, and Cursor names every hook it runs.
fn is_cursor_shell_event(input: &CursorInput<'_>) -> bool {
    input
        .hook_event_name
        .get()
        .or_else(|| input.hook_event_name_camel.get())
        == Some(EVENT)
}

/// One hook run → exactly one answer line. `abandoned` says Cursor gave up on the hook (our parent pid
/// changed). Never fails.
pub fn run_approval(
    hook_env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    raw: &str,
    abandoned: &mut dyn FnMut() -> bool,
    hold_deadline_ms: f64,
) -> String {
    let mut scratch = None;
    let Some(input) = CursorInput::parse(raw, &mut scratch) else {
        return ASK.to_owned();
    };
    if !is_cursor_shell_event(&input) {
        return NOT_CURSOR.to_owned();
    }
    let Some(command) = command_of(raw).filter(|c| !c.is_empty()) else {
        return ASK.to_owned();
    };
    // The row's id as the status hook keys it: a candidate already tracked, else `conversation_id`.
    let ids = session_ids(&input);
    let sessions_dir = hook_env.paths.sessions_dir();
    let Some(session) = ids
        .iter()
        .find(|id| Record::read(&sessions_dir, id).is_some())
        .or_else(|| ids.first())
    else {
        return ASK.to_owned();
    };
    let Ok(stdin) = to_js_json(&PermissionStdin {
        session_id: session.as_str(),
        cwd: input.cwd(),
        hook_event_name: "PermissionRequest",
        tool_name: "shell",
        tool_input: ToolInput { command: &command },
    }) else {
        return ASK.to_owned();
    };
    let mut line: Option<String> = None;
    let mut emit = |l: String| line = Some(l);
    // Paused approvals or a free pairing: nothing to post; Cursor's own prompt follows.
    let mut delegate = || {};
    let env = HoldEnv {
        paths: hook_env.paths.clone(),
        seams: hook_env.seams.clone(),
        env: lookup,
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(env.seams.clock.now().0 + hold_deadline_ms as i64);
    run_hold(
        &mut HoldCall {
            agent: Agent::Cursor,
            stdin: Stdin::Given(stdin),
            delegate: &mut delegate,
            emit: &mut emit,
            deadline_at: Some(deadline_at),
            abandoned: Some(abandoned),
            stop: None,
            // No Always allow: a hook answers one command, and Cursor keeps no rule Nomo could write.
            grant: None,
            detail: None,
            card_extra: None,
            exact: None,
            hold_id: None,
            request_id: None,
            on_granted: None,
        },
        &env,
    );
    trace_exit_event(&env.paths, env.seams.clock, 0);
    decision(line.as_deref())
}

/// The payload's `command` when it is a string. Read from the parsed object (JSON escapes resolved), not
/// borrowed: a command with a quote or a newline is the common case.
fn command_of(raw: &str) -> Option<String> {
    let mut root: Map<String, Value> = parse_object(raw)?;
    match root.remove("command")? {
        Value::String(c) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hold_line_becomes_cursors_answer() {
        let line = |behavior: &str, extra: &str| {
            format!(
                r#"{{"hookSpecificOutput":{{"hookEventName":"PermissionRequest","decision":{{"behavior":"{behavior}"{extra}}}}}}}"#
            )
        };
        assert_eq!(decision(Some(&line("allow", ""))), ALLOW);
        assert_eq!(
            decision(Some(&line("allow", r#","updatedPermissions":[{}]"#))),
            ALLOW
        );
        assert_eq!(
            decision(Some(&line("deny", r#","message":"Denied from phone""#))),
            r#"{"permission":"deny","user_message":"Denied from your phone (Nomo).","agent_message":"The user denied this command from their phone. Do not run it again; ask in chat if you need it."}"#
        );
        assert_eq!(
            decision(Some(&line("deny", r#","message":"use \"bun\"""#))),
            r#"{"permission":"deny","user_message":"Denied from your phone (Nomo).","agent_message":"use \"bun\""}"#
        );
        for none in [None, Some(""), Some("garbage"), Some("{}")] {
            assert_eq!(decision(none), ASK, "{none:?}");
        }
    }
}
