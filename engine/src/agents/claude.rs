//! Claude Code: tool details, titles, model, and who invoked a hook (host, headless, desktop, lineage)
//! (`adapter.ts`, the Claude parts).

use std::path::Path;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::{TrackedSession, title};
use crate::base::fsx;
use crate::base::json::{LenientStr, LenientTrue, from_json_text, from_object_text};
use crate::base::jsstr::{collapse_js_whitespace, is_js_whitespace, js_trim, utf16_prefix};
use crate::base::procs::Pid;
use crate::hook::HookInput;

/// Claude Code tool names → the phone's sub-status key (`claudeToolDetail`).
pub fn tool_detail(tool_name: &str) -> Option<&'static str> {
    Some(match tool_name {
        "Bash" | "PowerShell" => "running",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "editing",
        "Read" => "reading",
        "Grep" | "Glob" => "searching",
        "WebFetch" | "WebSearch" => "web",
        // The sub-agent tool: `Agent` since Claude Code 2.1.63, `Task` before.
        "Agent" | "Task" => "delegating",
        "TodoWrite" => "planning",
        _ => return None,
    })
}

/// Is this hook running INSIDE GROK's CLI rather than Claude Code? Grok loads installed Claude Code plugins
/// and runs their hooks with its own payloads, which since its September 2026 source also carry Claude's
/// `session_id` and `transcript_path`: without this check they would make Claude rows.
///
/// `GROK_SESSION_ID` is set for every Grok hook, but since 1.0.4 also for everything a Grok tool runs, a real
/// `claude` included. So the payload decides as well: Grok's always has the camelCase `sessionId` key, Claude
/// Code's never does.
pub fn grok_invocation(
    payload_has_camel_session_id: bool,
    env: &impl crate::base::paths::EnvLookup,
) -> bool {
    payload_has_camel_session_id && env("GROK_SESSION_ID").is_some()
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
    let rows = tool_rows(tail, |line| {
        line.contains("tool_use") || line.contains("tool_result")
    });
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

/// The main thread's transcript rows among `tail`'s lines that pass `keep` (a cheap text pre-filter run
/// before any parse). A byte-sliced first line fails to parse and is skipped; sidechain rows are dropped.
fn tool_rows(tail: &str, keep: impl Fn(&str) -> bool) -> Vec<serde_json::Value> {
    tail.split('\n')
        .filter(|line| !crate::base::jsstr::js_trim(line).is_empty() && keep(line))
        .filter_map(crate::base::json::parse_object)
        .filter(|row| row.get("isSidechain") != Some(&serde_json::Value::Bool(true)))
        .map(serde_json::Value::Object)
        .collect()
}

/// The id of the `tool_use` a permission prompt is about, while it is still waiting: THE ONE main-thread
/// `tool_use` named `tool_name` whose input equals the hook's `tool_input` (key order aside) and that no
/// `tool_result` answers yet. `None` when the tail holds no such call, its row was cut by the tail, or MORE
/// THAN ONE is waiting: identical calls in parallel (3-4 identical screenshot calls at once are real) cannot
/// be told apart, and arming on the wrong one would let Allow on one card withdraw another's live card. The
/// caller then never treats a result as an answer to THIS prompt.
pub fn tail_pending_tool_use(
    tail: &str,
    tool_name: &str,
    tool_input: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let rows = tool_rows(tail, |line| {
        line.contains("tool_use") || line.contains("tool_result")
    });
    let mut waiting = rows
        .iter()
        .filter(|row| row.get("type").and_then(serde_json::Value::as_str) == Some("assistant"))
        .filter_map(content_parts)
        .flatten()
        .filter_map(|part| {
            (part.get("type")?.as_str()? == "tool_use"
                && part.get("name")?.as_str()? == tool_name
                && part.get("input")?.as_object()? == tool_input)
                .then(|| part.get("id")?.as_str().filter(|id| !id.is_empty()))
                .flatten()
        })
        .filter(|id| !rows.iter().any(|r| has_tool_result_for(r, id)));
    let id = waiting.next()?;
    waiting.next().is_none().then(|| id.to_owned())
}

/// Does the tail hold the user row carrying the `tool_result` for `id` (the tool ran, or the user refused
/// it)? Only a `user` row counts: bookkeeping rows (API request copies, data-flow records) also quote ids.
pub fn tail_has_tool_result(tail: &str, id: &str) -> bool {
    tool_rows(tail, |line| {
        line.contains(id) && line.contains("tool_result")
    })
    .iter()
    .any(|r| {
        r.get("type").and_then(serde_json::Value::as_str) == Some("user")
            && has_tool_result_for(r, id)
    })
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

    /// The Windows terminal-answer watch (`hold::local_answer::ToolResultProbe`): the prompt's own call is
    /// found by name AND input, an earlier identical call that already ran is not it, a parallel call with
    /// another input is not it, and only a `user` row's result answers it.
    #[test]
    fn a_prompt_finds_its_own_call_and_its_result() {
        use super::{tail_has_tool_result, tail_pending_tool_use};
        let input = crate::base::json::parse_object(
            r#"{"description":"Create test.txt","command":"Set-Content test.txt hello"}"#,
        )
        .unwrap();
        // The transcript's key order differs from the hook's: equality ignores it.
        let call = |id: &str, cmd: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"PowerShell","input":{{"command":"{cmd}","description":"Create test.txt"}}}}]}}}}"#
            )
        };
        let result = |id: &str| {
            format!(
                r#"{{"type":"user","message":{{"content":[{{"tool_use_id":"{id}","type":"tool_result","content":"ok"}}]}}}}"#
            )
        };
        let mine = call("toolu_2", "Set-Content test.txt hello");
        let other = call("toolu_3", "Remove-Item x");
        let earlier = format!(
            "{}\n{}",
            call("toolu_1", "Set-Content test.txt hello"),
            result("toolu_1")
        );
        let tail = format!("{earlier}\n{mine}\n{other}\n");
        assert_eq!(
            tail_pending_tool_use(&tail, "PowerShell", &input).as_deref(),
            Some("toolu_2")
        );
        assert_eq!(
            tail_pending_tool_use(&tail, "Bash", &input),
            None,
            "name must match"
        );
        assert_eq!(
            tail_pending_tool_use(&earlier, "PowerShell", &input),
            None,
            "a call that already ran is never the pending one"
        );
        // Two identical calls waiting at once (parallel screenshots): which prompt is whose is unknowable, so
        // neither arms; once one has its result, the other is the only one left.
        let twin = call("toolu_4", "Set-Content test.txt hello");
        let twins = format!("{tail}{twin}\n");
        assert_eq!(tail_pending_tool_use(&twins, "PowerShell", &input), None);
        assert_eq!(
            tail_pending_tool_use(
                &format!("{twins}{}\n", result("toolu_2")),
                "PowerShell",
                &input
            )
            .as_deref(),
            Some("toolu_4")
        );
        assert!(!tail_has_tool_result(&tail, "toolu_2"));
        assert!(!tail_has_tool_result(
            &format!("{tail}{}", result("toolu_3")),
            "toolu_2"
        ));
        let quoted = r#"{"type":"data-flow-records","records":[{"tool_use_id":"toolu_2","type":"tool_result"}]}"#;
        assert!(!tail_has_tool_result(&format!("{tail}{quoted}"), "toolu_2"));
        assert!(tail_has_tool_result(
            &format!("{tail}{}", result("toolu_2")),
            "toolu_2"
        ));
    }
}

// ---- titles ------------------------------------------------------------------------------------
//
// The session's name is the one given with `/rename` (`{"type":"custom-title","customTitle":"…"}` lines),
// else Claude Code's own generated summary when available (`{"type":"ai-title","aiTitle":"…"}` lines). Both
// are re-emitted as the session goes on, so the freshest wins. Else its first human prompt. Command/UI
// artifacts are skipped so the fallback lands on the real first ask.

/// How much of the transcript TAIL the title resolver reads (`TITLE_TAIL_BYTES`): on a long transcript
/// the freshest ai-title sits near EOF, far outside the head window (observed: a 3.7 MB transcript whose
/// first ai-title sat at byte ~590K).
const TITLE_TAIL_BYTES: usize = 128 * 1024;
/// How much of the transcript tail the model resolver reads (`MODEL_TAIL_BYTES`).
const MODEL_TAIL_BYTES: usize = 64 * 1024;

/// Which of Claude Code's two title rows to look for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TitleRow {
    /// `custom-title`: the name given with `/rename`.
    Custom,
    /// `ai-title`: the generated summary.
    Generated,
}

/// `aiTitleFromLines`, for either title row: bottom-up, the first (freshest) one with a non-blank title,
/// collapsed, trimmed and cut to 80 UTF-16 units. The row's quoted type must appear in the raw line (a
/// cheap pre-filter before any parse).
fn title_from_rows(transcript: &str, wanted: TitleRow) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(rename = "aiTitle", borrow, default)]
        ai_title: LenientStr<'a>,
        #[serde(rename = "customTitle", borrow, default)]
        custom_title: LenientStr<'a>,
    }
    let (kind, quoted_kind) = match wanted {
        TitleRow::Custom => ("custom-title", "\"custom-title\""),
        TitleRow::Generated => ("ai-title", "\"ai-title\""),
    };
    for line in transcript.split('\n').rev() {
        if !line.contains(quoted_kind) {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.kind.get() != Some(kind) {
            continue;
        }
        let title = match wanted {
            TitleRow::Custom => &row.custom_title,
            TitleRow::Generated => &row.ai_title,
        };
        let Some(title) = title.get() else {
            continue;
        };
        let collapsed = collapse_js_whitespace(title);
        let cleaned = js_trim(&collapsed);
        if !cleaned.is_empty() {
            return Some(utf16_prefix(cleaned, title::TITLE_MAX).into_owned());
        }
    }
    None
}

/// `aiTitle`: the freshest ai-title in the text.
pub fn ai_title(transcript: &str) -> Option<String> {
    title_from_rows(transcript, TitleRow::Generated)
}

/// The freshest `/rename` name in the text.
pub fn custom_title(transcript: &str) -> Option<String> {
    title_from_rows(transcript, TitleRow::Custom)
}

/// `firstUserPromptFromLines`: the first REAL user turn as a title. Skips `isMeta` rows, command/UI noise
/// and reminder-only messages (see [`title::display_title_from_user_text`]). A content array contributes
/// its first `type:"text"` part only.
fn first_user_prompt_from_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(rename = "isMeta", default)]
        is_meta: LenientTrue,
        #[serde(borrow, default)]
        message: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(borrow, default)]
        content: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Part<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        text: LenientStr<'a>,
    }
    for line in lines {
        if js_trim(line).is_empty() || !line.contains("\"user\"") {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.kind.get() != Some("user") || row.is_meta.0 {
            continue;
        }
        let mut message_scratch = None;
        let Some(content) = row
            .message
            .and_then(|m| from_object_text::<Message<'_>>(m.get(), &mut message_scratch))
            .and_then(|m| m.content)
        else {
            continue;
        };
        let mut text_scratch = None;
        let text: Option<String> = if content.get().starts_with('"') {
            from_json_text::<String>(content.get(), &mut text_scratch)
        } else {
            let mut list_scratch = None;
            from_json_text::<Vec<&RawValue>>(content.get(), &mut list_scratch).and_then(|parts| {
                parts.iter().find_map(|raw_part| {
                    let mut part_scratch = None;
                    from_object_text::<Part<'_>>(raw_part.get(), &mut part_scratch)
                        .filter(|part| part.kind.get() == Some("text"))
                        // The FIRST text part decides: a non-string text skips the whole row.
                        .map(|part| part.text.get().map(str::to_owned))
                })?
            })
        };
        let Some(text) = text else { continue };
        if let Some(title) = title::display_title_from_user_text(&text) {
            return Some(title);
        }
    }
    None
}

/// `firstUserPrompt`.
pub fn first_user_prompt(transcript: &str) -> Option<String> {
    first_user_prompt_from_lines(transcript.split('\n'))
}

/// `sessionTitle`: the `/rename` name, else the ai-title, else the first user prompt.
pub fn session_title(transcript: &str) -> Option<String> {
    custom_title(transcript)
        .or_else(|| ai_title(transcript))
        .or_else(|| first_user_prompt(transcript))
}

/// `claudeSessionTitle`: the freshest `/rename` name from a bounded transcript TAIL, else from the head
/// prefix; then the same two places for the ai-title; then the prefix's first prompt. A name the user gave
/// wins wherever it sits, also over a newer generated title. A missing or unreadable transcript falls
/// through to the prefix.
pub fn session_title_from(prefix: &str, transcript_path: &str) -> Option<String> {
    let tail = if transcript_path.is_empty() {
        None
    } else {
        fsx::read_suffix(Path::new(transcript_path), TITLE_TAIL_BYTES).ok()
    };
    let tail = tail.as_deref().unwrap_or("");
    custom_title(tail)
        .or_else(|| custom_title(prefix))
        .or_else(|| ai_title(tail))
        .or_else(|| ai_title(prefix))
        .or_else(|| first_user_prompt(prefix))
}

/// The Claude adapter's title (`claudeAdapter.title`): the transcript, else — for a first prompt so large
/// its own line overflows the head window — the `UserPromptSubmit` prompt through the same gauntlet.
pub fn title(prefix: &str, input: &HookInput<'_>, transcript_path: &str) -> Option<String> {
    session_title_from(prefix, transcript_path).or_else(|| {
        let prompt = input.prompt.non_empty()?;
        (input.event() == "UserPromptSubmit")
            .then(|| title::display_title_from_user_text(prompt))
            .flatten()
    })
}

// ---- model ---------------------------------------------------------------------------------------

/// `assistantModelFromLine`: a real assistant turn's TOP-LEVEL `message.model` (a Task call's
/// `tool_use` input carries its own `model` that is not the session's), never a sidechain row or a
/// synthetic `<…>` model.
fn assistant_model_from_line(line: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(rename = "isSidechain", default)]
        is_sidechain: LenientTrue,
        #[serde(borrow, default)]
        message: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(borrow, default)]
        model: LenientStr<'a>,
    }
    if !line.contains("\"assistant\"") || !line.contains("\"model\"") {
        return None;
    }
    let mut scratch = None;
    let row = from_object_text::<Row<'_>>(line, &mut scratch)?;
    if row.kind.get() != Some("assistant") || row.is_sidechain.0 {
        return None;
    }
    let mut message_scratch = None;
    let message = from_object_text::<Message<'_>>(row.message?.get(), &mut message_scratch)?;
    let cleaned = js_trim(message.model.get()?);
    (!cleaned.is_empty() && !cleaned.starts_with('<')).then(|| cleaned.to_owned())
}

/// `lastAssistantModel`: the freshest assistant model (tracks a mid-session `/model` switch).
pub fn last_assistant_model(text: &str) -> Option<String> {
    text.split('\n').rev().find_map(assistant_model_from_line)
}

/// `firstAssistantModel`: the session's opening model.
pub fn first_assistant_model(text: &str) -> Option<String> {
    text.split('\n').find_map(assistant_model_from_line)
}

/// `claudeSessionModel`: the last assistant model in a bounded tail, else the first in the head prefix.
pub fn model(prefix: &str, transcript_path: &str) -> Option<String> {
    if !transcript_path.is_empty()
        && let Ok(tail) = fsx::read_suffix(Path::new(transcript_path), MODEL_TAIL_BYTES)
        && let Some(m) = last_assistant_model(&tail)
    {
        return Some(m);
    }
    if prefix.is_empty() {
        None
    } else {
        first_assistant_model(prefix)
    }
}

// ---- who invoked this hook (host, headless, desktop, lineage) ---------------------------------------

/// Headless `claude` argv tokens, matched as WHOLE tokens on the invoker's own command line.
fn is_headless_token(tok: &str) -> bool {
    matches!(tok, "-p" | "--print" | "--output-format")
}

/// The claude binary's own detached modes (`daemon run --origin transient`, the `--bg-pty-host` /
/// `--bg-spare` ring), matched as SUBSTRINGS over the invoker and its ancestors. The desktop app's bundled
/// binary forks the same ring, so the desktop allow-list must never rescue it.
const SELF_DAEMON_MARKERS: [&str; 3] = ["daemon run --origin transient", "bg-pty-host", "bg-spare"];

/// Third-party launchers that spawn headless Claude (claude-mem's worker-service), substring-matched
/// over the chain. They also match a flag VALUE (the desktop app passes `--plugin-dir …/claude-mem/…`),
/// which is why the desktop allow-list is consulted first.
/// ponytail: a substring can still hit a flag value on a non-desktop invoker; a shell-quote-aware argv
/// split is the cure if a second false-positive source appears.
const LAUNCHER_MARKERS: [&str; 2] = ["claude-mem", "worker-service"];

/// `CLAUDE_CODE_ENTRYPOINT` of a desktop-app conversation window (a terminal session says `cli`).
const DESKTOP_ENTRYPOINT: &str = "claude-desktop";
/// The desktop app's bundled binary path, split around its version segment.
const DESKTOP_BUNDLED_PATH_PARTS: [&str; 2] = [
    "/Library/Application Support/Claude/claude-code/",
    "/claude.app/Contents/MacOS/claude",
];
/// The desktop app's launcher between Electron and the bundled `claude`.
const DESKTOP_LAUNCHER: &str = "Claude.app/Contents/Helpers/disclaimer";

/// `claudeDesktopInvocation`: the entrypoint says so, or (fallback, never a veto) the invoker runs the
/// bundled binary AND some ancestor is the `disclaimer` launcher. Either path anchor alone is not enough.
pub fn desktop_invocation(
    self_args: Option<&str>,
    ancestor_args: &[Option<&str>],
    entrypoint: Option<&str>,
) -> bool {
    if entrypoint == Some(DESKTOP_ENTRYPOINT) {
        return true;
    }
    let Some(self_args) = self_args.filter(|s| !s.is_empty()) else {
        return false;
    };
    if !DESKTOP_BUNDLED_PATH_PARTS
        .iter()
        .all(|part| self_args.contains(part))
    {
        return false;
    }
    ancestor_args
        .iter()
        .flatten()
        .any(|a| a.contains(DESKTOP_LAUNCHER))
}

fn js_tokens(s: &str) -> impl Iterator<Item = &str> {
    js_trim(s).split(is_js_whitespace).filter(|t| !t.is_empty())
}

/// `claudeForkResumePredecessor`: the predecessor id of the daemon fork/replay argv shape
/// `--fork-session --resume <old>.jsonl --reply-on-resume` (both flags as whole tokens, a `.jsonl` path,
/// a UUID-shaped file name). Quoted paths and `--resume=<path>` are read.
pub fn fork_resume_predecessor(command: Option<&str>) -> Option<String> {
    let command = command.filter(|c| !c.is_empty())?;
    let tokens: Vec<&str> = js_tokens(command).collect();
    if !tokens.contains(&"--fork-session") || !tokens.contains(&"--reply-on-resume") {
        return None;
    }
    let resume = resume_value(command)?;
    // Case-sensitive on purpose, as `endsWith(".jsonl")` is.
    if !resume.as_bytes().ends_with(b".jsonl") {
        return None;
    }
    // `basename(resume, ".jsonl")`: a base name that IS ".jsonl" keeps it whole (never a UUID).
    let base = crate::base::paths::node::basename(resume);
    let id = base
        .strip_suffix(".jsonl")
        .filter(|id| !id.is_empty())
        .unwrap_or(base);
    is_uuid(id).then(|| id.to_owned())
}

/// The value of the first `--resume` (at the start or after whitespace) followed by `=` or whitespace:
/// `"…"` or `'…'` (closed) or the following non-whitespace run (`/(?:^|\s)--resume(?:=|\s+)(…)/`).
fn resume_value(command: &str) -> Option<&str> {
    let mut search = 0;
    while let Some(found) = command.get(search..)?.find("--resume") {
        let at = search + found;
        search = at + 1;
        let preceded = at == 0
            || command
                .get(..at)
                .and_then(|h| h.chars().next_back())
                .is_some_and(is_js_whitespace);
        if !preceded {
            continue;
        }
        let rest = command.get(at + "--resume".len()..)?;
        let value = if let Some(v) = rest.strip_prefix('=') {
            v
        } else {
            let trimmed = rest.trim_start_matches(is_js_whitespace);
            if trimmed.len() == rest.len() {
                continue;
            }
            trimmed
        };
        for quote in ['"', '\''] {
            if let Some(inner) = value.strip_prefix(quote)
                && let Some(end) = inner.find(quote)
                && end > 0
            {
                return inner.get(..end);
            }
        }
        let end = value.find(is_js_whitespace).unwrap_or(value.len());
        if end > 0 {
            return value.get(..end);
        }
    }
    None
}

/// `/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i`.
fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Shells Claude Code may run a hook through on Windows (Git Bash, which is `bin\bash.exe` starting
/// `usr\bin\bash.exe`; PowerShell when Git for Windows is missing), plus `cmd` and `sh` for a hook line
/// that starts one itself.
#[cfg(any(windows, test))]
const WINDOWS_SHELLS: [&str; 5] = ["bash", "sh", "pwsh", "powershell", "cmd"];

/// The program of a Windows command line as `procs` joins it (argv by single spaces, so a path with
/// spaces arrives split): the text up to the first `.exe` that ends a token (any case), else the first
/// token; then its file name without `.exe`. `C:\Program Files\Git\usr\bin\bash.exe -c …` is `bash`.
#[cfg(any(windows, test))]
fn windows_program(command: &str) -> &str {
    let command = js_trim(command);
    let exe_end = command.char_indices().find_map(|(at, _)| {
        let end = at + ".exe".len();
        let ext = command.get(at..end)?;
        let rest = command.get(end..)?;
        (ext.eq_ignore_ascii_case(".exe") && rest.chars().next().is_none_or(is_js_whitespace))
            .then_some(end)
    });
    let end = exe_end.unwrap_or_else(|| command.find(is_js_whitespace).unwrap_or(command.len()));
    let path = command.get(..end).unwrap_or(command);
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.len().checked_sub(".exe".len()) {
        Some(stem)
            if name
                .get(stem..)
                .is_some_and(|e| e.eq_ignore_ascii_case(".exe")) =>
        {
            name.get(..stem).unwrap_or(name)
        }
        _ => name,
    }
}

/// The Windows invoker whose tokens decide headless: the nearest command line in the chain (the hook's
/// parent first, then its ancestors) whose program is not one of [`WINDOWS_SHELLS`]. Windows has no `exec`:
/// a shell Claude Code runs the hook through stays our parent, where on Unix it replaced itself with us.
/// An unreadable command line ends the search with no invoker: it may not be a shell, so nothing past it
/// is read as ours.
#[cfg(any(windows, test))]
fn windows_invoker<'a>(
    self_args: Option<&'a str>,
    ancestor_args: &[Option<&'a str>],
) -> Option<&'a str> {
    for args in std::iter::once(self_args).chain(ancestor_args.iter().copied()) {
        let args = args.filter(|s| !s.is_empty())?;
        let program = windows_program(args);
        if !WINDOWS_SHELLS
            .iter()
            .any(|shell| program.eq_ignore_ascii_case(shell))
        {
            return Some(args);
        }
    }
    None
}

/// `claudeHeadlessInvocation`: is the invoking `claude` (or an ancestor) a non-interactive or
/// daemon-spawned run whose session must NOT become a phone row?
///
/// No terminal device is consulted, so the rules hold on Windows, which has none. On Windows (NOM-321)
/// two things differ, both only where a path is read: the invoker the headless tokens are read from is
/// [`windows_invoker`] (past the Git Bash or PowerShell Claude Code ran the hook through), and the ring's
/// owner is `claude` by [`windows_program`] (`claude.exe`, any folder). The headless tokens are the same
/// (`-p`, `--print`, `--output-format`; the Agent SDK always passes `--output-format stream-json`), and so
/// are the ring and launcher markers. The desktop fallback's bundled path is the Mac app's, so on Windows
/// only `CLAUDE_CODE_ENTRYPOINT=claude-desktop` names the desktop app.
///
/// Order matters: the binary's own detached ring first and unconditionally (rescued only when its
/// outermost marker hangs directly off an interactive `claude` — since Claude Code 2.1.296 a session's
/// own daemon runs its later hooks in that ring); then the replay daemon's flag pair; only then the
/// desktop allow-list (a desktop window's argv is headless-shaped and carries a claude-mem flag value),
/// then the launchers and the headless tokens. `entrypoint` reaches only the allow-list.
pub fn headless_invocation(
    self_args: Option<&str>,
    ancestor_args: &[Option<&str>],
    entrypoint: Option<&str>,
) -> bool {
    let chain: Vec<&str> = std::iter::once(self_args)
        .chain(ancestor_args.iter().copied())
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    let is_ring = |args: &str| SELF_DAEMON_MARKERS.iter().any(|m| args.contains(m));
    if let Some(ring_top) = chain.iter().rposition(|a| is_ring(a)) {
        let owner: Vec<&str> = chain
            .get(ring_top + 1)
            .map_or_else(Vec::new, |a| js_tokens(a).collect());
        #[cfg(windows)]
        let owner_is_claude = chain
            .get(ring_top + 1)
            .is_some_and(|a| windows_program(a).eq_ignore_ascii_case("claude"));
        #[cfg(not(windows))]
        let owner_is_claude =
            crate::base::paths::node::basename(owner.first().copied().unwrap_or("")) == "claude";
        if !owner_is_claude || owner.iter().any(|t| is_headless_token(t)) {
            return true;
        }
    }
    #[cfg(windows)]
    let invoker = windows_invoker(self_args, ancestor_args);
    #[cfg(not(windows))]
    let invoker = self_args;
    let tokens: Vec<&str> = invoker.map_or_else(Vec::new, |s| js_tokens(s).collect());
    if tokens.contains(&"--fork-session") && tokens.contains(&"--reply-on-resume") {
        return true;
    }
    if desktop_invocation(self_args, ancestor_args, entrypoint) {
        return false;
    }
    if chain
        .iter()
        .any(|args| LAUNCHER_MARKERS.iter().any(|m| args.contains(m)))
    {
        return true;
    }
    tokens.iter().any(|t| is_headless_token(t))
}

/// `claudeClearPredecessor`: the newest Claude record on the SAME process is the predecessor of a
/// `SessionStart source:"clear"` (Claude keeps the TUI across `/clear`, changes only the id, and sends no
/// `SessionEnd` for the old one). Provisional rows and every non-Claude record are excluded; a missing or
/// empty `agent` means Claude.
pub fn clear_predecessor<'t>(
    session_id: &str,
    hook_pid: Pid,
    tracked: &'t [TrackedSession],
) -> Option<&'t TrackedSession> {
    let mut candidates: Vec<&TrackedSession> = tracked
        .iter()
        .filter(|t| {
            t.session_id.as_str() != session_id
                && !t.provisional
                && t.is_claude()
                && t.pid == Some(hook_pid)
        })
        .collect();
    // Stable, newest `ts` first (`(b.ts ?? 0) - (a.ts ?? 0)`).
    candidates.sort_by(|a, b| b.ts.total_cmp(&a.ts));
    candidates.first().copied()
}

/// Nomo's Claude Code plugin as Claude Code itself records it ([`nomo_plugin`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NomoPlugin {
    /// `nomo-cc@<marketplace>`.
    pub key: String,
    /// Not turned off: no `false` for it in `settings.json`'s `enabledPlugins`.
    pub enabled: bool,
}

/// Is Nomo's plugin installed in Claude Code for the user? Read from what Claude Code reads: a `nomo-cc@<marketplace>`
/// key in `installed_plugins.json` (what `claude plugin install` adds and `claude plugin uninstall` removes)
/// with a user-scope (or managed) entry, never the plugin cache, whose folder outlives an uninstall (it gets an
/// `.orphaned_at` file). A key whose entries are all project or local scope (`{"scope":"local","projectPath":…}`)
/// is Nomo in one project only: its hooks never run elsewhere, so it is not installed for the user. A version 1
/// file (one object per key, from before scopes) is the user's.
///
/// THE folder Claude Code uses, as its docs say (code.claude.com/docs/en/env-vars, /settings): `CLAUDE_CONFIG_DIR`
/// when set (one folder, used INSTEAD of `~/.claude`), else `<home>/.claude`; its `settings.json` holds
/// `enabledPlugins`, and its `plugins` folder holds the registry unless `CLAUDE_CODE_PLUGIN_CACHE_DIR` moves that
/// root. The one place for this rule: setup's "already installed", "update" and "uninstall" lines ask it.
pub fn nomo_plugin(home: &str, env: &impl crate::base::paths::EnvLookup) -> Option<NomoPlugin> {
    /// One install of a plugin (version 2): only its scope is read.
    #[derive(Deserialize)]
    struct Install {
        #[serde(default)]
        scope: Option<String>,
    }
    /// The file's own `version` says the shape: 2 and later, a list of installs per key; before it (no
    /// `version`, or 1), one object per key, a user install.
    #[derive(Deserialize)]
    struct Installed {
        #[serde(default)]
        version: Option<u64>,
        #[serde(default)]
        plugins: std::collections::BTreeMap<String, serde_json::Value>,
    }
    impl Installed {
        /// For the user: a user-scope install, or a managed one (the organisation's policy enables it in every
        /// project the user opens, code.claude.com/docs/en/plugins/loading). A version 2 entry that is not a
        /// list of installs is no install at all.
        fn for_the_user(&self, installs: serde_json::Value) -> bool {
            if self.version.unwrap_or(1) < 2 {
                return true;
            }
            serde_json::from_value::<Vec<Install>>(installs).is_ok_and(|all| {
                all.iter()
                    .any(|i| matches!(i.scope.as_deref(), Some("user" | "managed")))
            })
        }
    }
    /// `enabledPlugins` only; a value is `true`, `false` or whatever a later Claude Code writes there.
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default, rename = "enabledPlugins")]
        enabled: std::collections::BTreeMap<String, serde_json::Value>,
    }
    const LIMIT: usize = 4 * 1024 * 1024;
    let set = |name: &str| {
        env(name)
            .map(|v| js_trim(&v).to_owned())
            .filter(|v| !v.is_empty())
    };
    let config = set("CLAUDE_CONFIG_DIR").unwrap_or_else(|| format!("{home}/.claude"));
    let config = Path::new(&config);
    let plugins = set("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .map_or_else(|| config.join("plugins"), std::path::PathBuf::from);
    let mut installed = fsx::read_limited_following(&plugins.join("installed_plugins.json"), LIMIT)
        .ok()
        .and_then(|t| serde_json::from_str::<Installed>(&t).ok())?;
    let settings = fsx::read_limited_following(&config.join("settings.json"), LIMIT)
        .ok()
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok());
    let mut turned_off = None;
    let plugins = std::mem::take(&mut installed.plugins);
    for (key, installs) in plugins {
        if !key.starts_with("nomo-cc@") || !installed.for_the_user(installs) {
            continue;
        }
        let off = settings
            .as_ref()
            .and_then(|s| s.enabled.get(&key))
            .is_some_and(|v| *v == serde_json::Value::Bool(false));
        if !off {
            return Some(NomoPlugin { key, enabled: true });
        }
        turned_off.get_or_insert(NomoPlugin {
            key,
            enabled: false,
        });
    }
    turned_off
}

#[cfg(test)]
mod nomo_plugin_tests {
    use super::{NomoPlugin, nomo_plugin};
    use crate::base::fsx::testdir::TestDir;

    fn unset(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn installed_means_claude_codes_own_registry_not_the_cache() {
        let dir = TestDir::new("ccplugin");
        let home = dir.path().to_string_lossy().into_owned();
        let claude = dir.path().join(".claude");
        // What `claude plugin uninstall` leaves: the cache folder, marked orphaned, and no registry entry.
        std::fs::create_dir_all(claude.join("plugins/cache/nomo/nomo-cc/2.5.8")).unwrap();
        std::fs::write(
            claude.join("plugins/cache/nomo/nomo-cc/2.5.8/.orphaned_at"),
            "1",
        )
        .unwrap();
        std::fs::write(
            claude.join("plugins/installed_plugins.json"),
            r#"{"version":2,"plugins":{"other@x":[{"scope":"user"}]}}"#,
        )
        .unwrap();
        assert_eq!(nomo_plugin(&home, &unset), None);

        std::fs::write(
            claude.join("plugins/installed_plugins.json"),
            r#"{"version":2,"plugins":{"nomo-cc@nomo":[{"scope":"user"}]}}"#,
        )
        .unwrap();
        let on = Some(NomoPlugin {
            key: "nomo-cc@nomo".to_owned(),
            enabled: true,
        });
        assert_eq!(nomo_plugin(&home, &unset), on);
        std::fs::write(
            claude.join("settings.json"),
            r#"{"enabledPlugins":{"nomo-cc@nomo":false}}"#,
        )
        .unwrap();
        let off = nomo_plugin(&home, &unset);
        assert_eq!(off.as_ref().map(|p| p.enabled), Some(false));
    }

    /// Only a user-scope install counts: Nomo installed in one project (`local` with its `projectPath`, or
    /// `project`) runs nowhere else. The shape is a real version 2 file's; a version 1 file (an object per key)
    /// predates scopes and is the user's.
    #[test]
    fn only_a_user_scope_install_is_installed_for_the_user() {
        let dir = TestDir::new("ccplugin-scope");
        let home = dir.path().to_string_lossy().into_owned();
        let registry = dir.path().join(".claude/plugins/installed_plugins.json");
        std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
        let key = |text: &str| {
            std::fs::write(&registry, text).unwrap();
            nomo_plugin(&home, &unset).map(|p| p.key)
        };
        assert_eq!(
            key(
                r#"{"version":2,"plugins":{"nomo-cc@nomo":[{"scope":"local","projectPath":"/Users/me/ask","installPath":"x","version":"2.5.8"},{"scope":"project","projectPath":"/w"}]}}"#
            ),
            None
        );
        assert_eq!(key(r#"{"version":2,"plugins":{"nomo-cc@nomo":[]}}"#), None);
        assert_eq!(
            key(
                r#"{"version":2,"plugins":{"nomo-cc@nomo":[{"scope":"local","projectPath":"/Users/me/ask"},{"scope":"user","version":"2.5.8"}]}}"#
            ),
            Some("nomo-cc@nomo".to_owned())
        );
        assert_eq!(
            key(
                r#"{"version":1,"plugins":{"nomo-cc@mine":{"version":"2.5.0","installedAt":"x"}}}"#
            ),
            Some("nomo-cc@mine".to_owned())
        );
        // An organisation's install counts; a version 2 entry of the wrong shape is no install.
        assert_eq!(
            key(r#"{"version":2,"plugins":{"nomo-cc@org":[{"scope":"managed"}]}}"#),
            Some("nomo-cc@org".to_owned())
        );
        assert_eq!(
            key(r#"{"version":2,"plugins":{"nomo-cc@nomo":{"scope":"user"}}}"#),
            None
        );
        assert_eq!(
            key(r#"{"version":2,"plugins":{"nomo-cc@nomo":[{"scope":"user"},7]}}"#),
            None
        );
    }

    /// `CLAUDE_CONFIG_DIR` is the folder Claude Code uses INSTEAD of `~/.claude` (its docs): Nomo in `~/.claude`
    /// alone is not installed then, Nomo there is, and its own `settings.json` says whether it is on.
    /// `CLAUDE_CODE_PLUGIN_CACHE_DIR` moves only the plugins root.
    #[test]
    fn claude_config_dir_replaces_the_home_folder() {
        let dir = TestDir::new("ccplugin-config-dir");
        let home = dir.path().to_string_lossy().into_owned();
        let write = |root: &std::path::Path, key: &str| {
            std::fs::create_dir_all(root.join("plugins")).unwrap();
            std::fs::write(
                root.join("plugins/installed_plugins.json"),
                format!(r#"{{"version":2,"plugins":{{"{key}":[{{"scope":"user"}}]}}}}"#),
            )
            .unwrap();
        };
        write(&dir.path().join(".claude"), "nomo-cc@nomo");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let work_text = work.to_string_lossy().into_owned();
        let env = |name: &str| (name == "CLAUDE_CONFIG_DIR").then(|| format!(" {work_text} "));
        assert_eq!(nomo_plugin(&home, &env), None);

        write(&work, "nomo-cc@mine");
        std::fs::write(
            work.join("settings.json"),
            r#"{"enabledPlugins":{"nomo-cc@mine":false}}"#,
        )
        .unwrap();
        assert_eq!(
            nomo_plugin(&home, &env).map(|p| (p.key, p.enabled)),
            Some(("nomo-cc@mine".to_owned(), false))
        );
        let empty = |name: &str| (name == "CLAUDE_CONFIG_DIR").then(String::new);
        assert_eq!(
            nomo_plugin(&home, &empty).map(|p| p.key),
            Some("nomo-cc@nomo".to_owned()),
            "set but empty: ~/.claude"
        );

        // The variable names the plugins root itself (not its parent): the registry is right in it.
        write(&dir.path().join("moved"), "nomo-cc@moved");
        let roots_text = dir
            .path()
            .join("moved/plugins")
            .to_string_lossy()
            .into_owned();
        let moved =
            |name: &str| (name == "CLAUDE_CODE_PLUGIN_CACHE_DIR").then(|| roots_text.clone());
        assert_eq!(
            nomo_plugin(&home, &moved).map(|p| p.key),
            Some("nomo-cc@moved".to_owned())
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sub_agent_tool_is_delegating_under_both_its_names() {
        assert_eq!(tool_detail("Agent"), Some("delegating"));
        assert_eq!(tool_detail("Task"), Some("delegating"));
        assert_eq!(tool_detail("AgentX"), None);
    }

    #[test]
    fn titles_from_transcripts() {
        let t = [
            r#"{"type":"user","isMeta":true,"message":{"content":"Caveat: x"}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","message":{"content":[{"type":"image"},{"type":"text","text":"**Fix** the  bug"}]}}"#,
            r#"{"type":"ai-title","aiTitle":"  old  "}"#,
            r#"{"type":"ai-title","aiTitle":"Fresh   title"}"#,
            r#"{"type":"ai-title","aiTitle":"   "}"#,
        ]
        .join("\n");
        assert_eq!(ai_title(&t).as_deref(), Some("Fresh title"));
        assert_eq!(first_user_prompt(&t).as_deref(), Some("Fix the bug"));
        let first_text_not_string = r#"{"type":"user","message":{"content":[{"type":"text","text":5},{"type":"text","text":"later"}]}}"#;
        assert_eq!(first_user_prompt(first_text_not_string), None);
        assert_eq!(
            ai_title(&format!(
                r#"{{"type":"ai-title","aiTitle":"{}"}}"#,
                "é".repeat(90)
            ))
            .map(|s| s.chars().count()),
            Some(80)
        );
    }

    #[test]
    fn a_renamed_session_keeps_the_users_name() {
        let named = r#"{"type":"custom-title","customTitle":"  My   name ","sessionId":"s"}"#;
        let generated = r#"{"type":"ai-title","aiTitle":"Generated"}"#;
        let blank = r#"{"type":"custom-title","customTitle":"  ","sessionId":"s"}"#;
        let quoted = r#"{"type":"user","message":{"content":"say \"custom-title\" twice"}}"#;
        let t = [named, generated, blank, quoted].join("\n");
        assert_eq!(session_title(&t).as_deref(), Some("My name"));
        assert_eq!(ai_title(&t).as_deref(), Some("Generated"));
        let long = format!(
            r#"{{"type":"custom-title","customTitle":"{}"}}"#,
            "é".repeat(90)
        );
        assert_eq!(custom_title(&long).map(|s| s.chars().count()), Some(80));

        let dir = crate::base::fsx::testdir::TestDir::new("custom-title");
        let path = dir.path().join("t.jsonl");
        let path_text = path.to_str().unwrap();
        // The name only in the head, the generated title only in the tail: the name still wins.
        std::fs::write(&path, generated).unwrap();
        assert_eq!(
            session_title_from(named, path_text).as_deref(),
            Some("My name")
        );
        // A newer name in the tail beats the head's.
        std::fs::write(
            &path,
            r#"{"type":"custom-title","customTitle":"Newer name"}"#,
        )
        .unwrap();
        assert_eq!(
            session_title_from(named, path_text).as_deref(),
            Some("Newer name")
        );
        // No name anywhere: the generated title, as before.
        std::fs::write(&path, generated).unwrap();
        assert_eq!(
            session_title_from(quoted, path_text).as_deref(),
            Some("Generated")
        );
    }

    #[test]
    fn models_from_transcripts() {
        let t = [
            r#"{"type":"assistant","message":{"model":"claude-a","content":[{"type":"tool_use","input":{"model":"opus"}}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"side"}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>"}}"#,
            r#"{"type":"assistant","message":{"model":" claude-b "}}"#,
        ]
        .join("\n");
        assert_eq!(last_assistant_model(&t).as_deref(), Some("claude-b"));
        assert_eq!(first_assistant_model(&t).as_deref(), Some("claude-a"));
    }

    #[test]
    fn invocation_classifiers() {
        let none: [Option<&str>; 0] = [];
        assert!(headless_invocation(
            Some("claude -p --output-format stream-json"),
            &none,
            None
        ));
        assert!(!headless_invocation(Some("claude"), &none, None));
        assert!(headless_invocation(
            Some("node /x/claude-mem/worker"),
            &none,
            None
        ));
        // The ring under an interactive claude is that session; under a headless one or nothing, a phantom.
        let ring = Some("/bin/claude --bg-spare");
        assert!(!headless_invocation(
            ring,
            &[Some("/usr/local/bin/claude")],
            None
        ));
        assert!(headless_invocation(ring, &[Some("claude -p")], None));
        assert!(headless_invocation(ring, &none, None));
        assert!(headless_invocation(
            Some("claude --fork-session --reply-on-resume"),
            &none,
            None
        ));
        let desktop_self = "/Users/u/Library/Application Support/Claude/claude-code/2.1.0/claude.app/Contents/MacOS/claude --output-format stream-json --plugin-dir /x/claude-mem/1";
        let launcher = [Some(
            "/Applications/Claude.app/Contents/Helpers/disclaimer x",
        )];
        assert!(desktop_invocation(Some(desktop_self), &launcher, None));
        assert!(!headless_invocation(Some(desktop_self), &launcher, None));
        assert!(!desktop_invocation(Some(desktop_self), &none, None));
        assert!(desktop_invocation(None, &none, Some("claude-desktop")));
        assert!(!headless_invocation(
            Some("claude --output-format x"),
            &none,
            Some("claude-desktop")
        ));
    }

    /// Windows command lines in the shape `procs` gives them there (argv joined by single spaces, quotes
    /// gone): Claude Code from the native installer and from npm, the Agent SDK, and the Git Bash and
    /// PowerShell hosts Claude Code runs a shell-form hook through (NOM-321, NOM-333).
    mod windows_lines {
        pub const GIT_BASH_INNER: &str = r#"C:\Program Files\Git\usr\bin\bash.exe -c R="${CLAUDE_PLUGIN_ROOT}"; mkdir -p "$HOME/.config"; exec "$R/plugin/bin/nomo-windows-x86_64.exe" cc-status"#;
        pub const GIT_BASH_LAUNCHER: &str = r#"C:\Program Files\Git\bin\bash.exe -c R="${CLAUDE_PLUGIN_ROOT}"; mkdir -p "$HOME/.config"; exec "$R/plugin/bin/nomo-windows-x86_64.exe" cc-status"#;
        pub const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe -NoProfile -Command & ${env:CLAUDE_PLUGIN_ROOT}/plugin/bin/nomo-windows-x86_64.exe cc-status -p";
        pub const WINDOWS_POWERSHELL: &str =
            r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -Command x";
        pub const CMD: &str = r"C:\WINDOWS\system32\cmd.exe /d /s /c claude.cmd -p hi";
        pub const NATIVE: &str = r"C:\Users\Dev User\.local\bin\claude.exe";
        pub const NATIVE_RESUME: &str =
            r"C:\Users\Dev User\.local\bin\claude.exe --resume 1b0c2d3e";
        pub const NATIVE_PRINT: &str =
            r"C:\Users\Dev User\.local\bin\claude.exe -p fix the failing test";
        pub const NPM_PRINT: &str = r"C:\Program Files\nodejs\node.exe C:\Users\dev\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js --print hello";
        pub const NPM_INTERACTIVE: &str = r"C:\Program Files\nodejs\node.exe C:\Users\dev\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js";
        pub const SDK_TS: &str = r"C:\Program Files\nodejs\node.exe C:\work\app\node_modules\@anthropic-ai\claude-agent-sdk\cli.js --output-format stream-json --verbose --input-format stream-json";
        pub const SDK_PY: &str = r"C:\Users\dev\.local\bin\claude.exe --output-format stream-json --verbose --input-format stream-json --permission-mode default";
        pub const TERMINAL: &str = r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.21.3231.0_x64__8wekyb3d8bbwe\WindowsTerminal.exe";
        pub const USER_SHELL: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
    }

    #[test]
    fn windows_program_names() {
        use windows_lines::*;
        for (line, program) in [
            (GIT_BASH_INNER, "bash"),
            (GIT_BASH_LAUNCHER, "bash"),
            (PWSH, "pwsh"),
            (WINDOWS_POWERSHELL, "powershell"),
            (CMD, "cmd"),
            (NATIVE, "claude"),
            (NATIVE_PRINT, "claude"),
            (NATIVE_RESUME, "claude"),
            (SDK_PY, "claude"),
            (NPM_PRINT, "node"),
            (NPM_INTERACTIVE, "node"),
            (SDK_TS, "node"),
            (TERMINAL, "WindowsTerminal"),
            (r"C:\Windows\system32\PING.EXE -n 3 127.0.0.1", "PING"),
            ("node C:\\x\\cli.js", "node"),
            ("/usr/local/bin/claude --bg-spare", "claude"),
            ("  claude  ", "claude"),
            ("", ""),
        ] {
            assert_eq!(windows_program(line), program, "{line}");
        }
    }

    #[test]
    fn windows_invoker_skips_hook_shells() {
        use windows_lines::*;
        // Exec form: no shell, Claude Code is our parent.
        assert_eq!(
            windows_invoker(Some(NATIVE), &[Some(TERMINAL)]),
            Some(NATIVE)
        );
        // Git Bash (launcher + inner bash) or PowerShell between Claude Code and the hook.
        let via_bash = [
            Some(GIT_BASH_LAUNCHER),
            Some(NATIVE_PRINT),
            Some(USER_SHELL),
        ];
        assert_eq!(
            windows_invoker(Some(GIT_BASH_INNER), &via_bash),
            Some(NATIVE_PRINT)
        );
        assert_eq!(
            windows_invoker(Some(PWSH), &[Some(NPM_PRINT)]),
            Some(NPM_PRINT)
        );
        assert_eq!(
            windows_invoker(Some(WINDOWS_POWERSHELL), &[Some(CMD), Some(SDK_TS)]),
            Some(SDK_TS)
        );
        // An unreadable line may not be a shell: nothing past it is read as the invoker.
        assert_eq!(
            windows_invoker(Some(GIT_BASH_INNER), &[None, Some(NATIVE_PRINT)]),
            None
        );
        assert_eq!(windows_invoker(None, &[Some(NATIVE_PRINT)]), None);
        assert_eq!(windows_invoker(Some(PWSH), &[]), None);
    }

    /// The headless rules on Windows chains (wired only there): the tokens are read off the invoker past
    /// the hook's shell, never off the shell's own `-c` text.
    #[cfg(windows)]
    #[test]
    fn headless_on_windows_command_lines() {
        use windows_lines::*;
        let headless = |self_args: &str, ancestors: &[&str]| {
            let ancestors: Vec<Option<&str>> = ancestors.iter().map(|a| Some(*a)).collect();
            headless_invocation(Some(self_args), &ancestors, None)
        };
        // Interactive sessions, hooks run with no shell, through Git Bash or through PowerShell.
        assert!(!headless(NATIVE, &[USER_SHELL, TERMINAL]));
        assert!(!headless(NATIVE_RESUME, &[USER_SHELL]));
        assert!(!headless(
            GIT_BASH_INNER,
            &[GIT_BASH_LAUNCHER, NATIVE, USER_SHELL]
        ));
        assert!(!headless(PWSH, &[NPM_INTERACTIVE, USER_SHELL]));
        // `-p` in a shell's own text (`mkdir -p`, a hook argument) is not Claude Code's.
        assert!(!headless(PWSH, &[NATIVE]));
        // `-p` / `--print`, and the Agent SDK's `--output-format`.
        assert!(headless(NATIVE_PRINT, &[USER_SHELL]));
        assert!(headless(GIT_BASH_INNER, &[GIT_BASH_LAUNCHER, NATIVE_PRINT]));
        assert!(headless(PWSH, &[NPM_PRINT]));
        assert!(headless(GIT_BASH_INNER, &[GIT_BASH_LAUNCHER, SDK_TS]));
        assert!(headless(SDK_PY, &[]));
        // The desktop app says so in its environment; its argv is headless-shaped.
        let ancestors = [Some(GIT_BASH_LAUNCHER), Some(SDK_PY)];
        assert!(!headless_invocation(
            Some(GIT_BASH_INNER),
            &ancestors,
            Some("claude-desktop")
        ));
        // The detached ring is rescued only under an interactive `claude.exe`.
        let ring = r"C:\Users\dev\.local\bin\claude.exe --bg-spare";
        assert!(!headless(ring, &[NATIVE]));
        assert!(headless(ring, &[NPM_INTERACTIVE]));
        assert!(headless(ring, &[NATIVE_PRINT]));
    }

    #[test]
    fn fork_resume_shapes() {
        let id = "0b8c1d2e-1111-4222-8333-944455556666";
        for cmd in [
            format!("claude --fork-session --resume /x/{id}.jsonl --reply-on-resume"),
            format!("claude --fork-session --resume=\"/a b/{id}.jsonl\" --reply-on-resume"),
            format!("claude --reply-on-resume --resume   '/q/{id}.jsonl' --fork-session"),
        ] {
            assert_eq!(
                fork_resume_predecessor(Some(&cmd)).as_deref(),
                Some(id),
                "{cmd}"
            );
        }
        assert_eq!(
            fork_resume_predecessor(Some(&format!("claude --resume /x/{id}.jsonl"))),
            None
        );
        assert_eq!(
            fork_resume_predecessor(Some(
                "claude --fork-session --resume /x/nope.jsonl --reply-on-resume"
            )),
            None
        );
        assert_eq!(
            fork_resume_predecessor(Some(&format!(
                "claude --fork-session x--resume /x/{id}.jsonl --reply-on-resume"
            ))),
            None
        );
    }

    /// `ledger-hook-titles`: TS `codexSessionTitle`, `firstUserPrompt` and `aiTitle`, dispatched on the row
    /// name's first word the way the generator names them.
    #[test]
    fn ledger_hook_titles_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-hook-titles.json") {
            let name = str_at(&r, "/name");
            let transcript = str_at(&r, "/input/transcript");
            let got = match name.split(' ').next() {
                Some("codexSessionTitle") => {
                    crate::agents::codex::rollout::session_title(transcript)
                }
                Some("firstUserPrompt") => first_user_prompt(transcript),
                Some("aiTitle") => ai_title(transcript),
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(
                got.map_or(serde_json::Value::Null, serde_json::Value::from),
                r["expected"]["title"],
                "{name}"
            );
        }
    }

    /// `ledger-adapter-titles`: TS `codexSessionTitle`, `codexThreadName`, `firstUserPrompt`, `aiTitle`,
    /// `sessionTitle` and `claudeAdapter.title` (prefix and transcript path empty), dispatched on the row
    /// name's first word.
    #[test]
    fn ledger_adapter_titles_vectors() {
        use crate::agents::codex::rollout;
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-adapter-titles.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let transcript = || str_at(a, "/transcript");
            let got = match name.split(' ').next() {
                Some("codexSessionTitle") => rollout::session_title(transcript()),
                Some("codexThreadName") => {
                    rollout::thread_name(str_at(a, "/index"), str_at(a, "/sessionId"))
                }
                Some("firstUserPrompt") => first_user_prompt(transcript()),
                Some("aiTitle") => ai_title(transcript()),
                Some("sessionTitle") => session_title(transcript()),
                Some("claudeAdapter.title") => {
                    let text = a["input"].to_string();
                    let mut scratch = None;
                    let input = HookInput::parse(&text, &mut scratch).unwrap();
                    title("", &input, "")
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(
                got.map_or(serde_json::Value::Null, serde_json::Value::from),
                r["expected"]["title"],
                "{name}"
            );
        }
    }

    /// `ledger-adapter-model`: TS `firstAssistantModel`, `lastAssistantModel`, `codexModelFromRollout`,
    /// `codexConfigModel` and `codexSessionModel` (no transcript path, a `CODEX_HOME` that does not exist),
    /// dispatched on the row name's first word.
    #[test]
    fn ledger_adapter_model_vectors() {
        use crate::agents::codex::rollout;
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-adapter-model.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let got = match name.split(' ').next() {
                Some("firstAssistantModel") => first_assistant_model(str_at(a, "/text")),
                Some("lastAssistantModel") => last_assistant_model(str_at(a, "/text")),
                Some("codexModelFromRollout") => rollout::model_from_rollout(str_at(a, "/text")),
                Some("codexConfigModel") => rollout::config_model(str_at(a, "/toml")),
                Some("codexSessionModel") => rollout::session_model(
                    a["input"]["model"].as_str(),
                    str_at(a, "/prefix"),
                    "",
                    "/nonexistent-codex-home",
                ),
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(
                got.map_or(serde_json::Value::Null, serde_json::Value::from),
                r["expected"]["model"],
                "{name}"
            );
        }
    }

    /// `ledger-adapter-claude-transcript`: TS `claudeTailPendingApproval`, `hasInterruptMarker` and
    /// `claudeAdapter.detectInterrupt`, dispatched on the row name's first word.
    #[test]
    fn ledger_adapter_claude_transcript_vectors() {
        use crate::agents::tails;
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-adapter-claude-transcript.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let got = match name.split(' ').next() {
                Some("claudeTailPendingApproval") => {
                    serde_json::json!({ "pending": tail_pending_approval(str_at(a, "/tail")) })
                }
                Some("hasInterruptMarker") => {
                    serde_json::json!({ "marker": tails::has_interrupt_marker(str_at(a, "/line")) })
                }
                Some("claudeAdapter.detectInterrupt") => {
                    serde_json::json!({ "interrupted": tails::detect_interrupt("claude", str_at(a, "/tail")) })
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// `ledger-adapter-claude-invocation`: TS `claudeHeadlessInvocation` and `claudeDesktopInvocation`
    /// (null argv = unreadable, absent entrypoint = unset).
    #[test]
    fn ledger_adapter_claude_invocation_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-adapter-claude-invocation.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let self_args = a["selfArgs"].as_str();
            let ancestors: Vec<Option<&str>> = a["ancestorArgs"]
                .as_array()
                .unwrap()
                .iter()
                .map(serde_json::Value::as_str)
                .collect();
            let entrypoint = a["entrypoint"].as_str();
            let got = match name.split(' ').next() {
                Some("claudeHeadlessInvocation") => serde_json::json!({
                    "headless": headless_invocation(self_args, &ancestors, entrypoint)
                }),
                Some("claudeDesktopInvocation") => serde_json::json!({
                    "desktop": desktop_invocation(self_args, &ancestors, entrypoint)
                }),
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
