//! Titles, model, interrupt marker, headless/desktop/daemon detection.
//!
//! M2: the Claude tool-detail table and the computer-use access detail the blob seals (`adapter.ts`
//! `claudeToolDetail`, `computerUseAccessDetail`). The rest arrives with the hook pipeline (M3).

use crate::base::jsstr::collapse_js_whitespace;

/// Claude Code tool names → the phone's sub-status key (`claudeToolDetail`).
pub fn tool_detail(tool_name: &str) -> Option<&'static str> {
    Some(match tool_name {
        "Bash" => "running",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "editing",
        "Read" => "reading",
        "Grep" | "Glob" => "searching",
        "WebFetch" | "WebSearch" => "web",
        "Task" => "delegating",
        "TodoWrite" => "planning",
        _ => return None,
    })
}

/// Claude Code's computer-use access tool. Its "Computer Use wants to control these apps" dialog answers
/// itself in-process (the tool is pre-allowed), so no hook can answer it; the phone only says what is
/// asked.
pub const COMPUTER_USE_ACCESS_TOOL: &str = "mcp__computer-use__request_access";

/// The phone's one-line heads-up for a computer-use access request, e.g. "Use iPhone Mirroring". Short on
/// purpose (the lock-screen Live Activity has ~188 pt beside "NEED HELP"); the `reason` is left out.
/// `None` when no app name is readable. `apps` is the tool input's `apps` field, still as JSON text.
pub fn computer_use_access_detail(
    tool_input: Option<&serde_json::value::RawValue>,
) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Input<'a> {
        #[serde(borrow, default)]
        apps: Option<&'a serde_json::value::RawValue>,
    }
    let mut scratch = None;
    let input: Input<'_> = crate::base::json::from_object_text(tool_input?.get(), &mut scratch)?;
    // `Array.isArray(apps)`, then keep only the string elements: other element types are skipped, never
    // an error.
    let mut apps_scratch = None;
    let apps: Vec<crate::base::json::LenientStr<'_>> =
        crate::base::json::from_json_text(input.apps?.get(), &mut apps_scratch)?;
    let names: Vec<String> = apps
        .iter()
        .filter_map(crate::base::json::LenientStr::get)
        .map(|a| crate::base::jsstr::js_trim(&collapse_js_whitespace(a)).to_owned())
        .filter(|a| !a.is_empty())
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(crate::agents::clip_detail(&format!(
        "Use {}",
        names.join(", ")
    )))
}

/// The Claude tools that block on the USER: a question or a plan approval only the human can answer
/// (`CLAUDE_USER_BLOCKING_TOOLS`). Deliberately NOT the computer-use access tool: its dialog is covered by
/// the `permission_prompt` Notification, and with every app granted it returns with no dialog at all.
const USER_BLOCKING_TOOLS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];

/// `message.content` of a transcript row, when it is an array.
fn content_parts(row: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    row.get("message")?.get("content")?.as_array()
}

/// `blockingToolUseId`: the id of a user-blocking `tool_use` in an assistant row (an ordinary in-flight
/// tool such as a long Bash never counts).
fn blocking_tool_use_id(row: &serde_json::Value) -> Option<&str> {
    content_parts(row)?.iter().find_map(|part| {
        let part = part.as_object()?;
        (part.get("type")?.as_str()? == "tool_use"
            && USER_BLOCKING_TOOLS.contains(&part.get("name")?.as_str()?))
        .then(|| part.get("id")?.as_str().filter(|id| !id.is_empty()))
        .flatten()
    })
}

/// `hasToolResultFor`: a user row carrying the `tool_result` for `id` (an approval or a rejection).
fn has_tool_result_for(row: &serde_json::Value, id: &str) -> bool {
    content_parts(row).is_some_and(|parts| {
        parts.iter().any(|part| {
            part.get("type").and_then(serde_json::Value::as_str) == Some("tool_result")
                && part.get("tool_use_id").and_then(serde_json::Value::as_str) == Some(id)
        })
    })
}

/// `claudeTailPendingApproval`: is the session parked on a user-blocking tool with no answer yet? The LAST
/// assistant row decides (sidechain rows skipped): pending only if it issues an `AskUserQuestion` /
/// `ExitPlanMode` `tool_use` with no later `tool_result`. Claude can only continue past such a tool once
/// the user answers, so the check is exact. A byte-sliced line fails to parse and is skipped. The ONE
/// classifier shared by the hold's local-answer watch and the helper's dropped-PreToolUse backstop.
pub fn tail_pending_approval(tail: &str) -> bool {
    let rows: Vec<serde_json::Value> = tail
        .split('\n')
        .filter(|line| !crate::base::jsstr::js_trim(line).is_empty())
        .filter(|line| line.contains("tool_use") || line.contains("tool_result"))
        .filter_map(crate::base::json::parse_object)
        .filter(|row| row.get("isSidechain") != Some(&serde_json::Value::Bool(true)))
        .map(serde_json::Value::Object)
        .collect();
    let Some(last) = rows
        .iter()
        .rposition(|r| r.get("type").and_then(serde_json::Value::as_str) == Some("assistant"))
    else {
        return false; // no assistant turn in the tail
    };
    let Some(id) = rows.get(last).and_then(blocking_tool_use_id) else {
        return false; // the last assistant turn is not a user-blocking tool
    };
    !rows
        .get(last + 1..)
        .unwrap_or_default()
        .iter()
        .any(|r| has_tool_result_for(r, id))
}

#[cfg(test)]
mod pending_tests {
    use super::tail_pending_approval;

    #[test]
    fn the_last_assistant_turn_decides() {
        let ask = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"AskUserQuestion"}]}}"#;
        let answer =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        let bash = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t2","name":"Bash"}]}}"#;
        let side = r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"tool_use","id":"t3","name":"Bash"}]}}"#;
        assert!(tail_pending_approval(ask));
        assert!(tail_pending_approval(&format!(
            "{ask}\n{side}\n{{\"partial"
        )));
        assert!(!tail_pending_approval(&format!("{ask}\n{answer}")));
        assert!(!tail_pending_approval(&format!("{ask}\n{bash}")));
        assert!(!tail_pending_approval(""));
    }
}
