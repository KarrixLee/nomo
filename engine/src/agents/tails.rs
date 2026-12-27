//! What a transcript/rollout TAIL says about the last turn, per agent: was it interrupted, is it parked on
//! the user (`adapter.ts` `lastTurnLine`, `hasInterruptMarker`, `codexLastTurnEvent`, `detectInterrupt`,
//! `codexTailPendingApproval`, `codexTailPendingUserInput*`, `tailShowsPendingApproval`; the helper's
//! interrupt net and pending-approval backstop read through here).
//!
//! An Esc-interrupt or a denied permission fires NO hook (on either agent). The helper tails the session
//! transcript and asks here whether the last turn was aborted; the two detections are structurally
//! different:
//!   - Claude Code writes "[Request interrupted by user]" into the LAST real turn line of its JSONL.
//!   - Codex persists a rollout `event_msg` whose payload.type is "`turn_aborted`" on Esc/abort
//!     (`EventMsg::TurnAborted`; verified in codex-rs/rollout/src/policy.rs — it IS persisted). Codex has no
//!     user/assistant turn lines, so we instead look at the LAST turn-lifecycle event (`task_started` /
//!     `task_complete` / `turn_aborted`): if that boundary is `turn_aborted`, the turn was aborted; a later
//!     `task_started` (a fresh/resumed turn) means it wasn't.
//!
//! Every scanner reads a byte-sliced tail: a partial first line (or a split character, U+FFFD) just fails
//! to parse and is skipped.

use serde_json::{Map, Value};

use crate::base::clock::UnixSeconds;
use crate::base::json::parse_object;
use crate::base::jsstr::{is_js_whitespace, js_trim};
use crate::session::record::Failure;

/// How Claude Code's interrupt marker BEGINS ("[Request interrupted by user]" or "…for tool use]").
const INTERRUPT_MARKER: &str = "[Request interrupted by user";
/// Codex rollout turn-lifecycle `event_msg` payload.type values; the LAST of them decides.
const CODEX_TURN_EVENTS: [&str; 3] = ["task_started", "task_complete", "turn_aborted"];
/// The Codex abort marker (payload.type of `EventMsg::TurnAborted`).
const CODEX_ABORT_EVENT: &str = "turn_aborted";

/// The non-blank lines of a tail, newest first, that parse to a JSON object.
fn rows_newest_first<'t>(
    text: &'t str,
    prefilter: impl Fn(&str) -> bool + 't,
) -> impl Iterator<Item = (&'t str, Map<String, Value>)> + 't {
    text.split('\n')
        .rev()
        .filter(|line| !js_trim(line).is_empty())
        .filter(move |line| prefilter(line))
        .filter_map(|line| parse_object(line).map(|row| (line, row)))
}

fn str_of<'v>(obj: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    obj.get(key).and_then(Value::as_str)
}

/// `lastTurnLine`: the transcript's LAST real turn line, the last line whose JSON is an object with
/// `type` "user" or "assistant", scanning from the end so Claude Code's post-interrupt bookkeeping lines
/// (system/summary/mode) are skipped.
pub fn last_turn_line(text: &str) -> Option<&str> {
    rows_newest_first(text, |_| true)
        .find(|(_, row)| matches!(str_of(row, "type"), Some("user" | "assistant")))
        .map(|(line, _)| line)
}

/// `hasInterruptMarker`: whether a raw transcript line IS the user-interrupt marker (Claude Code): a
/// `user` turn whose own text BEGINS with it (one text block, or a bare-string `message`/`content`).
/// Parsed, never substring-matched over the raw line: the phrase also sits INSIDE `tool_result` / `tool_use`
/// blocks whenever a tool reads a transcript or greps for it, and those turns are not interrupts —
/// matching them `POSTed` a false done. An assistant reply that merely OPENS with the phrase is not one.
pub fn has_interrupt_marker(line: &str) -> bool {
    let Some(row) = parse_object(line) else {
        return false;
    };
    if str_of(&row, "type") != Some("user") {
        return false;
    }
    let message = row.get("message");
    // `typeof message === "object" && message !== null ? message.content : message` (an array's
    // `.content` is undefined).
    let content = match message {
        Some(Value::Object(m)) => m.get("content"),
        Some(Value::Array(_)) => None,
        other => other,
    };
    let starts = |t: &str| {
        t.trim_start_matches(is_js_whitespace)
            .starts_with(INTERRUPT_MARKER)
    };
    match content {
        Some(Value::Array(parts)) => parts.iter().any(|part| {
            part.as_object()
                .filter(|p| str_of(p, "type") == Some("text"))
                .and_then(|p| str_of(p, "text"))
                .is_some_and(starts)
        }),
        Some(Value::String(text)) => starts(text),
        _ => false,
    }
}

/// `codexLastTurnEvent`: the rollout's LAST turn-lifecycle event type, skipping every non-boundary line
/// (response items, agent messages, token counts, byte-sliced fragments). The cheap `event_msg`
/// substring pre-filter skips the parse on the noise.
pub fn codex_last_turn_event(text: &str) -> Option<&'static str> {
    rows_newest_first(text, |line| line.contains("event_msg")).find_map(|(_, row)| {
        if str_of(&row, "type") != Some("event_msg") {
            return None;
        }
        let kind = row
            .get("payload")?
            .as_object()
            .and_then(|p| str_of(p, "type"))?;
        CODEX_TURN_EVENTS.into_iter().find(|t| *t == kind)
    })
}

/// Did the rollout's LAST turn end on an error, and which? Codex runs no `Stop` hook when a request fails;
/// it only writes `task_complete.error` (`TurnCompleteEvent`, codex-rs 0.180.0). `turn_id` is the turn the
/// session's record belongs to, when known: another turn's failure says nothing about it.
///
/// Only the closed code (`codex_error_info`) is read. `error.message` can quote the account or a path, and
/// neither leaves this Mac nor reaches a log.
///
/// `now` is what a limit's reset time is checked against ([`codex_limit_reset`]).
pub fn codex_turn_failure(tail: &str, turn_id: Option<&str>, now: UnixSeconds) -> Option<Failure> {
    let (_, row) =
        rows_newest_first(tail, |line| line.contains("event_msg")).find(|(_, row)| {
            codex_event(row).is_some_and(|(kind, _)| CODEX_TURN_EVENTS.contains(&kind))
        })?;
    let ("task_complete", payload) = codex_event(&row)? else {
        return None;
    };
    if let (Some(ours), Some(theirs)) = (turn_id, str_of(payload, "turn_id"))
        && ours != theirs
    {
        return None;
    }
    let info = payload.get("error")?.as_object()?.get("codex_error_info");
    // A plain code is a string; one with details is an object with the code as its only key.
    let code = match info {
        Some(Value::String(code)) => code.as_str(),
        Some(Value::Object(tagged)) => tagged.keys().next().map_or("", String::as_str),
        _ => "",
    };
    match code {
        // Codex itself does not count these as the turn failing (`affects_turn_status`).
        "active_turn_not_steerable" | "thread_rollback_failed" => None,
        "unauthorized" => Some(Failure::SignIn),
        "usage_limit_exceeded" | "rate_limit_exceeded" => Some(Failure::Limit {
            reset_at: codex_limit_reset(tail, now),
        }),
        code if code.ends_with("_spend_limit_exceeded") => Some(Failure::Limit {
            reset_at: codex_limit_reset(tail, now),
        }),
        _ => Some(Failure::Other),
    }
}

/// The payload type and payload of an `event_msg` row.
fn codex_event(row: &Map<String, Value>) -> Option<(&str, &Map<String, Value>)> {
    if str_of(row, "type") != Some("event_msg") {
        return None;
    }
    let payload = row.get("payload")?.as_object()?;
    Some((str_of(payload, "type")?, payload))
}

/// No limit resets later than this from now (the longest window is a month): a time further ahead is wrong.
const RESET_MAX_AHEAD_S: i64 = 60 * 24 * 60 * 60;

/// When the limit that is used up resets: `resets_at` of a full window in the tail's newest rate-limit
/// snapshot, the later one when both are full. `None` when no window is full (the limit is another one). A time
/// that is over, or more than [`RESET_MAX_AHEAD_S`] ahead, is no reset time.
fn codex_limit_reset(tail: &str, now: UnixSeconds) -> Option<UnixSeconds> {
    rows_newest_first(tail, |line| line.contains("rate_limits"))
        .find_map(|(_, row)| {
            let (_, payload) = codex_event(&row).filter(|(kind, _)| *kind == "token_count")?;
            payload.get("rate_limits")?.as_object().cloned()
        })
        .and_then(|limits| {
            ["primary", "secondary"]
                .into_iter()
                .filter_map(|name| limits.get(name)?.as_object())
                .filter(|window| {
                    window
                        .get("used_percent")
                        .and_then(Value::as_f64)
                        .is_some_and(|used| used >= 100.0)
                })
                .filter_map(|window| UnixSeconds::from_js(window.get("resets_at")?.as_f64()?))
                .filter(|at| (1..=RESET_MAX_AHEAD_S).contains(&at.0.saturating_sub(now.0)))
                .max()
        })
}

/// `tailShowsInterrupt(tail, agent)` = `adapterFor(agent).detectInterrupt(tail)`. Only Claude (also an
/// absent/empty agent, read as Claude by the caller) and Codex have a transcript format; every other
/// agent, a future one included, answers "no interrupt seen" — running CLAUDE's marker detection over a
/// foreign transcript could fire a `done` at a LIVE turn.
pub fn detect_interrupt(agent: &str, tail: &str) -> bool {
    match agent {
        "claude" => last_turn_line(tail).is_some_and(has_interrupt_marker),
        "codex" => codex_last_turn_event(tail) == Some(CODEX_ABORT_EVENT),
        _ => false,
    }
}

// ---- pending approval (backstop for a DROPPED blocking hook) ----------------------------------------
//
// On Codex, `needsAttention` can come from a PermissionRequest hook (tool/patch approval) or the
// PreToolUse hook for request_user_input (an interactive question). Codex has NO upstream Notification
// event, and is known to SILENTLY DROP lifecycle hooks (openai/codex#16430). A pending episode is
// RESOLVED by the tool result / turn progress that follows the user's decision; "pending" = scanning the
// tail from the end, the FIRST decisive marker is a request, not a resolution.
//
// PERSISTENCE CAVEAT — verified against codex-rs `rollout/src/policy.rs` @ tag `rust-v0.142.5`: both
// approval-request events are "Transient, non-durable", so on that build they are NOT written to the
// rollout and this backstop stays DORMANT (0 approval events across 82 local rollouts). It is kept as a
// forward-/other-version-compatible net that costs one already-bounded tail read per sweep, and keys
// ONLY on the explicit approval event or a function_call named exactly request_user_input — never on an
// ordinary function_call awaiting output — so a long-running command cannot false-flag.

/// Codex approval-REQUEST `event_msg` payload.type values.
const CODEX_APPROVAL_REQUEST_EVENTS: [&str; 2] =
    ["exec_approval_request", "apply_patch_approval_request"];
/// The persisted function call that opens Codex's interactive choice UI and blocks on the user.
const CODEX_USER_INPUT_TOOL: &str = "request_user_input";
/// `event_msg` payload.type values that RESOLVE a pending approval.
const CODEX_APPROVAL_RESOLUTION_EVENTS: [&str; 6] = [
    "exec_command_end",
    "patch_apply_end",
    "task_complete",
    "turn_aborted",
    "task_started",
    "user_message",
];
/// `response_item` payload.type values that RESOLVE a pending approval (the tool RESULT landed).
const CODEX_APPROVAL_RESOLUTION_ITEMS: [&str; 2] =
    ["function_call_output", "custom_tool_call_output"];

/// The first decisive Codex row of a tail, newest first.
enum CodexDecisive {
    /// An approval-request event.
    ApprovalRequest,
    /// A `request_user_input` function call, with its first-question preview when recoverable.
    UserInput(Option<String>),
    Resolved,
}

/// Is this `item_completed` payload the user's own message? Codex writes that message either so or as
/// `user_message`; the other items (tool calls, answers) say nothing about a pending question.
fn is_user_item(payload: &Map<String, Value>) -> bool {
    let item = payload.get("item").and_then(Value::as_object);
    item.and_then(|i| str_of(i, "type")) == Some(super::codex::rollout::USER_ITEM)
}

fn codex_decisive(tail: &str) -> Option<CodexDecisive> {
    rows_newest_first(tail, |line| {
        line.contains("event_msg") || line.contains("response_item")
    })
    .find_map(|(_, row)| {
        let payload = row.get("payload")?.as_object()?;
        let kind = str_of(payload, "type")?;
        match str_of(&row, "type") {
            Some("event_msg") if CODEX_APPROVAL_REQUEST_EVENTS.contains(&kind) => {
                Some(CodexDecisive::ApprovalRequest)
            }
            Some("event_msg")
                if CODEX_APPROVAL_RESOLUTION_EVENTS.contains(&kind)
                    || (kind == "item_completed" && is_user_item(payload)) =>
            {
                Some(CodexDecisive::Resolved)
            }
            Some("response_item")
                if kind == "function_call"
                    && str_of(payload, "name") == Some(CODEX_USER_INPUT_TOOL) =>
            {
                let arguments = payload
                    .get("arguments")
                    .and_then(|a| serde_json::value::to_raw_value(a).ok());
                Some(CodexDecisive::UserInput(
                    super::codex::request_user_input_detail(arguments.as_deref()),
                ))
            }
            Some("response_item") if CODEX_APPROVAL_RESOLUTION_ITEMS.contains(&kind) => {
                Some(CodexDecisive::Resolved)
            }
            _ => None, // the proposing function_call, token_count, agent_message, … → keep scanning
        }
    })
}

/// `codexTailPendingApproval`: an approval REQUEST (or an open `request_user_input`) with no later
/// resolution.
pub fn codex_tail_pending_approval(tail: &str) -> bool {
    matches!(
        codex_decisive(tail),
        Some(CodexDecisive::ApprovalRequest | CodexDecisive::UserInput(_))
    )
}

/// A CURRENT pending Codex `request_user_input` (`codexTailPendingUserInput`): the clear envelope's
/// `attentionKind:"userInput"` discriminator, and the first-question preview when recoverable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUserInput {
    pub detail: Option<String>,
}

/// `codexTailPendingUserInput`: the same reverse decisive-marker scan, so an older question never leaks
/// through a later result/turn boundary.
pub fn codex_tail_pending_user_input(tail: &str) -> Option<PendingUserInput> {
    match codex_decisive(tail) {
        Some(CodexDecisive::UserInput(detail)) => Some(PendingUserInput { detail }),
        _ => None,
    }
}

/// The agents whose adapter offers `tailShowsPendingApproval` (Claude and Codex; Cursor, Antigravity,
/// Devin and OpenCode have none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalTail {
    Claude,
    Codex,
}

impl ApprovalTail {
    /// The classifier of the record's agent literal, when it has one.
    pub fn of(agent: &str) -> Option<Self> {
        match agent {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    /// `tailShowsPendingApproval`.
    pub fn pending(self, tail: &str) -> bool {
        match self {
            Self::Claude => super::claude::tail_pending_approval(tail),
            Self::Codex => codex_tail_pending_approval(tail),
        }
    }

    /// `tailPendingAttentionKind` + `tailPendingAttentionDetail` (Codex only).
    pub fn user_input(self, tail: &str) -> Option<PendingUserInput> {
        match self {
            Self::Claude => None,
            Self::Codex => codex_tail_pending_user_input(tail),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn agent_tail_vectors() {
        let mut seen = 0;
        for row in rows("ledger-agent-tails.json") {
            let name = str_at(&row, "/name");
            let tail = str_at(&row, "/input/tail");
            let expected = &row["expected"];
            if name.starts_with("lastTurnLine") {
                assert_eq!(last_turn_line(tail), expected.as_str(), "{name}");
            } else if name.starts_with("codexLastTurnEvent") {
                assert_eq!(codex_last_turn_event(tail), expected.as_str(), "{name}");
            } else if name.starts_with("tailShowsInterrupt") {
                let agent = str_at(&row, "/input/agent");
                assert_eq!(
                    Some(detect_interrupt(agent, tail)),
                    expected.as_bool(),
                    "{name}"
                );
            } else if name.starts_with("claudeTailPendingApproval") {
                assert_eq!(
                    Some(ApprovalTail::Claude.pending(tail)),
                    expected.as_bool(),
                    "{name}"
                );
            } else {
                panic!("unhandled vector {name}");
            }
            seen += 1;
        }
        assert!(seen >= 20);
    }

    #[test]
    fn a_failed_codex_turn_names_its_code_and_the_reset_of_a_full_window() {
        const NOW: UnixSeconds = UnixSeconds(1000);
        let complete = |error: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"task_complete","turn_id":"t1","error":{error}}}}}"#
            )
        };
        let coded = |code: &str| {
            complete(&format!(
                r#"{{"message":"a@b.c reached the limit","codex_error_info":{code}}}"#
            ))
        };
        let snapshot = |primary: &str, secondary: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"primary":{primary},"secondary":{secondary}}}}}}}"#
            )
        };
        let limit = |reset_at: Option<i64>| {
            Some(Failure::Limit {
                reset_at: reset_at.map(UnixSeconds),
            })
        };
        for (error, failure) in [
            (r#""usage_limit_exceeded""#, limit(None)),
            (r#""rate_limit_exceeded""#, limit(None)),
            (r#""workspace_spend_limit_exceeded""#, limit(None)),
            (r#""unauthorized""#, Some(Failure::SignIn)),
            (r#""server_overloaded""#, Some(Failure::Other)),
            (
                r#"{"http_connection_failed":{"http_status_code":502}}"#,
                Some(Failure::Other),
            ),
            ("null", Some(Failure::Other)),
            (r#""thread_rollback_failed""#, None),
            (
                r#"{"active_turn_not_steerable":{"turn_kind":"review"}}"#,
                None,
            ),
        ] {
            assert_eq!(
                codex_turn_failure(&coded(error), Some("t1"), NOW),
                failure,
                "{error}"
            );
        }
        let used_up = coded(r#""usage_limit_exceeded""#);
        let full = r#"{"used_percent":100.0,"resets_at":2000}"#;
        let over = r#"{"used_percent":104,"resets_at":3000}"#;
        let free = r#"{"used_percent":40,"resets_at":9000}"#;
        let at = |at: i64| format!(r#"{{"used_percent":100,"resets_at":{at}}}"#);
        let last = NOW.0 + RESET_MAX_AHEAD_S;
        for (limits, reset) in [
            (snapshot(full, free), Some(2000)),
            (snapshot(full, over), Some(3000)),
            (snapshot(free, "null"), None),
            (snapshot(r#"{"used_percent":100}"#, "null"), None),
            (snapshot(&at(NOW.0), "null"), None),
            (snapshot(&at(last), "null"), Some(last)),
            (snapshot(&at(last + 1), full), Some(2000)),
            // The newest snapshot decides.
            (
                [snapshot(full, free), snapshot(free, free)].join("\n"),
                None,
            ),
        ] {
            let tail = [limits, used_up.clone()].join("\n");
            assert_eq!(codex_turn_failure(&tail, None, NOW), limit(reset), "{tail}");
        }
        // Another turn's failure, a turn that ended well, one that was aborted, and one already begun.
        assert_eq!(codex_turn_failure(&used_up, Some("t2"), NOW), None);
        assert_eq!(codex_turn_failure(&complete("null"), Some("t1"), NOW), None);
        for next in ["task_started", "turn_aborted"] {
            let later = format!(r#"{{"type":"event_msg","payload":{{"type":"{next}"}}}}"#);
            let tail = [used_up.clone(), later].join("\n");
            assert_eq!(codex_turn_failure(&tail, Some("t1"), NOW), None, "{next}");
        }
        assert_eq!(codex_turn_failure("not json", None, NOW), None);
    }

    #[test]
    fn the_interrupt_marker_is_a_parsed_user_text() {
        let user =
            |content: &str| format!(r#"{{"type":"user","message":{{"content":{content}}}}}"#);
        assert!(has_interrupt_marker(&user(
            r#"[{"type":"text","text":"  [Request interrupted by user for tool use]"}]"#
        )));
        assert!(has_interrupt_marker(&user(
            r#""[Request interrupted by user]""#
        )));
        assert!(has_interrupt_marker(
            r#"{"type":"user","message":"[Request interrupted by user]"}"#
        ));
        assert!(!has_interrupt_marker(&user(
            r#"[{"type":"tool_result","content":"[Request interrupted by user]"}]"#
        )));
        assert!(!has_interrupt_marker(
            r#"{"type":"assistant","message":{"content":"[Request interrupted by user]"}}"#
        ));
        assert!(!has_interrupt_marker(
            r#"{"type":"user","message":["[Request interrupted by user]"]}"#
        ));
        // The last TURN line decides: bookkeeping after it is skipped, a sliced first line is skipped.
        let tail = format!(
            "ial\":1}}\n{}\n{{\"type\":\"system\"}}\n",
            user(r#""[Request interrupted by user]""#)
        );
        assert!(detect_interrupt("claude", &tail));
        assert!(!detect_interrupt("cursor", &tail));
    }

    #[test]
    fn codex_pending_user_action_is_the_first_decisive_row() {
        let ev = |t: &str| format!(r#"{{"type":"event_msg","payload":{{"type":"{t}"}}}}"#);
        let ask = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","arguments":"{\"questions\":[{\"header\":\"Scope\",\"question\":\"Which  files?\"}]}"}}"#;
        let out = r#"{"type":"response_item","payload":{"type":"function_call_output"}}"#;
        let noise = r#"{"type":"event_msg","payload":{"type":"token_count"}}"#;
        assert!(codex_tail_pending_approval(&ev("exec_approval_request")));
        assert!(codex_tail_pending_approval(&format!(
            "{}\n{noise}",
            ev("apply_patch_approval_request")
        )));
        assert!(!codex_tail_pending_approval(&format!(
            "{}\n{}",
            ev("exec_approval_request"),
            ev("exec_command_end")
        )));
        assert!(!codex_tail_pending_approval(&ev("task_complete")));
        assert!(!codex_tail_pending_approval(""));
        assert_eq!(
            codex_tail_pending_user_input(&format!("{ask}\n{noise}")),
            Some(PendingUserInput {
                detail: Some("Scope: Which files?".to_owned())
            })
        );
        assert!(codex_tail_pending_approval(ask));
        assert_eq!(
            codex_tail_pending_user_input(&format!("{ask}\n{out}")),
            None
        );
        assert_eq!(
            codex_tail_pending_user_input(&format!("{ask}\n{}", ev("exec_approval_request"))),
            None,
            "a later approval request is not a question"
        );
        let bare = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","arguments":"nope"}}"#;
        assert_eq!(
            codex_tail_pending_user_input(bare),
            Some(PendingUserInput { detail: None }),
            "the kind survives unreadable arguments"
        );
        // The user's own message answers it, in either form; another finished item does not.
        let item = |ty: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"{ty}"}}}}}}"#
            )
        };
        for (row, pending) in [
            (ev("user_message"), false),
            (item("UserMessage"), false),
            (item("AgentMessage"), true),
            (ev("item_completed"), true),
        ] {
            let tail = format!("{ask}\n{row}");
            assert_eq!(codex_tail_pending_approval(&tail), pending, "{row}");
        }
        assert_eq!(ApprovalTail::of("cursor"), None);
    }
}
