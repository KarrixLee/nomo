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
