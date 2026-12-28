//! Codex rollout files: where a TUI's rollout is, what its `session_meta` says, and the title and model
//! scanners over rollouts, `session_index.jsonl` and `config.toml` (`adapter.ts`, the Codex rollout parts).
//!
//! A rollout is `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<started>-<uuid>.jsonl`. Every scanner here is a
//! bounded read plus a substring pre-filter before any parse; a byte-sliced or malformed line is skipped.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::agents::title::{clean_prompt_title, truncate_on_word};
use crate::base::fsx;
use crate::base::json::{LenientStr, from_json_text, from_object_text};
use crate::base::jsstr::{
    collapse_js_whitespace, is_js_line_terminator, is_js_whitespace, js_trim,
};
use crate::base::paths::node;
use crate::base::procs::{self, Pid};

/// Only the newest day-directories are visited (`ROLLOUT_SCAN_MAX_DAYS`)…
pub const ROLLOUT_SCAN_MAX_DAYS: usize = 10;
/// …and at most this many rollout heads read (`ROLLOUT_SCAN_MAX_HEADS`).
const ROLLOUT_SCAN_MAX_HEADS: usize = 40;
/// `session_meta` is the first line but embeds the whole base instructions (~41 KB measured).
const ROLLOUT_META_HEAD_BYTES: usize = 64 * 1024;
/// The session index grows for the life of the install; a session's freshest row is at the end.
const INDEX_SCAN_BYTES: usize = 128 * 1024;
/// The freshest `turn_context` must land inside one bounded tail read.
const MODEL_TAIL_BYTES: usize = 64 * 1024;
/// `config.toml` is a few KB; a giant one is not read on the hook path (plan 5.6 D27).
pub const CONFIG_TOML_READ_LIMIT: usize = 4 * 1024 * 1024;

/// The turn ids Codex gives a chat it imported from another agent (`external-import-turn-<n>`,
/// `external-agent-migration/src/sessions/export.rs`).
pub const IMPORT_TURN_PREFIX: &str = "external-import-turn-";

/// Is this a turn of an imported chat, which nobody ran in Codex? Judged per turn, never per file: a person
/// can go on with an imported chat, and those turns have ids of their own.
pub fn is_import_turn(turn_id: &str) -> bool {
    turn_id.starts_with(IMPORT_TURN_PREFIX)
}

/// `$CODEX_HOME/sessions` as Node's `join` builds it.
fn sessions_root(codex_home: &str) -> String {
    node::join(codex_home, "sessions")
}

/// Numeric child directories of `path`, newest first (`listNumericDirsDesc`: names compared as text).
fn numeric_dirs_desc(path: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    names.sort_by(|a, b| b.cmp(a));
    names
}

/// Is this file name a rollout (`rollout-*.jsonl`)?
pub fn is_rollout_name(name: &str) -> bool {
    // Case-sensitive on purpose, as `endsWith(".jsonl")` is.
    name.starts_with("rollout-") && name.as_bytes().ends_with(b".jsonl")
}

/// The rollout `pid` holds open (`rolloutViaLsof` / `rolloutPathFromLsof`): the TUI holds the fd only
/// around writes, so absence proves nothing.
pub fn rollout_open_by(pid: Pid) -> Option<PathBuf> {
    procs::open_files(pid).into_iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_rollout_name)
    })
}

/// One non-empty string field of the `session_meta` payload in a rollout head (`rolloutMetaField`).
fn meta_field(head: &str, originator: bool) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default)]
        cwd: LenientStr<'a>,
        #[serde(borrow, default)]
        originator: LenientStr<'a>,
    }
    for line in head.split('\n') {
        if !line.contains("session_meta") {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.kind.get() != Some("session_meta") {
            continue;
        }
        let mut meta_scratch = None;
        let Some(meta) = row
            .payload
            .and_then(|p| from_object_text::<Meta<'_>>(p.get(), &mut meta_scratch))
        else {
            continue;
        };
        let value = if originator {
            meta.originator.non_empty()
        } else {
            meta.cwd.non_empty()
        };
        if let Some(v) = value {
            return Some(v.to_owned());
        }
    }
    None
}

/// The `session_meta` `payload.cwd` of a rollout head (`rolloutMetaCwd`).
pub fn rollout_meta_cwd(head: &str) -> Option<String> {
    meta_field(head, false)
}

/// The `session_meta` `payload.originator` (the front-end that created the session).
pub fn rollout_meta_originator(head: &str) -> Option<String> {
    meta_field(head, true)
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_secs_f64() * 1000.0)
}

/// `codexNewestRolloutForCwd`: the most recently WRITTEN rollout in the newest day-directories whose
/// `session_meta` cwd is `cwd` (mtime, not the file name's start stamp: a resumed session still being
/// appended to outranks a dead sibling). An unreadable day-directory is not counted toward the window.
pub fn newest_rollout_for_cwd(cwd: &str, codex_home: &str) -> Option<PathBuf> {
    let sessions = sessions_root(codex_home);
    let mut candidates: Vec<(PathBuf, f64)> = Vec::new();
    let mut days = 0;
    'outer: for y in numeric_dirs_desc(&sessions) {
        let year = node::join(&sessions, &y);
        for m in numeric_dirs_desc(&year) {
            let month = node::join(&year, &m);
            for d in numeric_dirs_desc(&month) {
                let dir = node::join(&month, &d);
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if !is_rollout_name(&name) {
                        continue;
                    }
                    let path = PathBuf::from(node::join(&dir, &name));
                    if let Some(mtime) = mtime_ms(&path) {
                        candidates.push((path, mtime));
                    }
                }
                days += 1;
                if days >= ROLLOUT_SCAN_MAX_DAYS {
                    break 'outer;
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    candidates
        .into_iter()
        .take(ROLLOUT_SCAN_MAX_HEADS)
        .find(|(path, _)| {
            fsx::read_prefix(path, ROLLOUT_META_HEAD_BYTES)
                .ok()
                .and_then(|head| rollout_meta_cwd(&head))
                .as_deref()
                == Some(cwd)
        })
        .map(|(path, _)| path)
}

/// `codexRolloutExistsForSession`: any rollout file NAME carrying the session id in the newest day
/// windows (no file is read). An unreadable day-directory still counts toward the window.
pub fn rollout_exists_for_session(session_id: &str, codex_home: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    let sessions = sessions_root(codex_home);
    let mut days = 0;
    for y in numeric_dirs_desc(&sessions) {
        let year = node::join(&sessions, &y);
        for m in numeric_dirs_desc(&year) {
            let month = node::join(&year, &m);
            for d in numeric_dirs_desc(&month) {
                let dir = node::join(&month, &d);
                let found = std::fs::read_dir(&dir).is_ok_and(|entries| {
                    entries.flatten().any(|e| {
                        e.file_name()
                            .to_str()
                            .is_some_and(|n| is_rollout_name(n) && n.contains(session_id))
                    })
                });
                if found {
                    return true;
                }
                days += 1;
                if days >= ROLLOUT_SCAN_MAX_DAYS {
                    return false;
                }
            }
        }
    }
    false
}

/// `codexRolloutForPid`: the rollout a Codex TUI owns — the exact open fd first, else the newest
/// rollout for its working directory.
pub fn rollout_for_pid(pid: Pid, codex_home: &str) -> Option<PathBuf> {
    rollout_open_by(pid).or_else(|| {
        let cwd = procs::cwd(pid)?;
        newest_rollout_for_cwd(&cwd.to_string_lossy(), codex_home)
    })
}

// ---- the user's message ----------------------------------------------------------------------------

/// An `event_msg` payload, read for the user's own message. A rollout holds that message in one of two
/// forms: `user_message` with its text, or (the paginated form, the only one in 0.178's and 0.179's files)
/// `item_completed` with a `UserMessage` item, whose text is a list of parts.
#[derive(Deserialize)]
pub(super) struct EventPayload<'a> {
    #[serde(rename = "type", borrow, default)]
    pub(super) kind: LenientStr<'a>,
    #[serde(borrow, default)]
    turn_id: LenientStr<'a>,
    #[serde(borrow, default)]
    message: LenientStr<'a>,
    #[serde(borrow, default)]
    item: Option<&'a RawValue>,
}

/// The `item` of an `item_completed` event.
#[derive(Deserialize)]
struct EventItem<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LenientStr<'a>,
    #[serde(borrow, default)]
    content: Option<&'a RawValue>,
}

/// The item type of the user's own message.
pub const USER_ITEM: &str = "UserMessage";

/// May this rollout line hold the user's message? A cheap filter before any parse.
pub(super) fn may_hold_user_message(line: &str) -> bool {
    line.contains("\"user_message\"") || line.contains("\"UserMessage\"")
}

impl EventPayload<'_> {
    /// Is this the user's message, in either form?
    pub(super) fn is_user_message(&self) -> bool {
        match self.kind.get() {
            Some("user_message") => true,
            Some("item_completed") => self.item.is_some_and(|item| {
                let mut scratch = None;
                from_object_text::<EventItem<'_>>(item.get(), &mut scratch)
                    .is_some_and(|i| i.kind.get() == Some(USER_ITEM))
            }),
            _ => false,
        }
    }

    /// Does it belong to a turn of an imported chat ([`is_import_turn`])?
    pub(super) fn is_imported(&self) -> bool {
        self.turn_id.get().is_some_and(is_import_turn)
    }

    /// The text of the user's message: an item's text parts joined, as Codex joins them (images have none).
    /// `None` for any other event.
    fn user_text(&self) -> Option<Cow<'_, str>> {
        #[derive(Deserialize)]
        struct Part<'a> {
            #[serde(rename = "type", borrow, default)]
            kind: LenientStr<'a>,
            #[serde(borrow, default)]
            text: LenientStr<'a>,
        }
        match self.kind.get()? {
            "user_message" => self.message.get().map(Cow::Borrowed),
            "item_completed" => {
                let mut scratch = None;
                let item = from_object_text::<EventItem<'_>>(self.item?.get(), &mut scratch)?;
                if item.kind.get() != Some(USER_ITEM) {
                    return None;
                }
                let mut list_scratch = None;
                let parts: Vec<&RawValue> = from_json_text(item.content?.get(), &mut list_scratch)?;
                let mut text = String::new();
                for raw_part in parts {
                    let mut part_scratch = None;
                    if let Some(part) =
                        from_object_text::<Part<'_>>(raw_part.get(), &mut part_scratch)
                        && part.kind.get() == Some("text")
                        && let Some(t) = part.text.get()
                    {
                        text.push_str(t);
                    }
                }
                Some(Cow::Owned(text))
            }
            _ => None,
        }
    }
}

// ---- titles ----------------------------------------------------------------------------------------

/// `codexThreadName`: the `thread_name` Codex writes to `session_index.jsonl` for this id (the label
/// `codex resume` shows), last matching row wins, word-truncated (already a summary: no Markdown strip).
pub fn thread_name(index_content: &str, session_id: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(borrow, default)]
        id: LenientStr<'a>,
        #[serde(borrow, default)]
        thread_name: LenientStr<'a>,
    }
    let mut found = None;
    for line in index_content.split('\n') {
        if !line.contains(session_id) {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.id.get() != Some(session_id) {
            continue;
        }
        let Some(name) = row.thread_name.get() else {
            continue;
        };
        let collapsed = collapse_js_whitespace(name);
        let cleaned = js_trim(&collapsed);
        if !cleaned.is_empty() {
            found = Some(truncate_on_word(cleaned, crate::agents::title::TITLE_MAX).into_owned());
        }
    }
    found
}

/// `codexIndexTitle`: the thread name from a bounded tail of `$CODEX_HOME/session_index.jsonl`.
pub fn index_title(session_id: &str, codex_home: &str) -> Option<String> {
    let path = node::join(codex_home, "session_index.jsonl");
    let content = fsx::read_suffix(Path::new(&path), INDEX_SCAN_BYTES).ok()?;
    thread_name(&content, session_id)
}

/// `/^\[[$@]/`: a skill or plugin invocation artifact (`[$nomo:…](…)`, `[@nomo-cc](…)`).
pub fn is_skill_invocation(text: &str) -> bool {
    text.starts_with("[$") || text.starts_with("[@")
}

/// `codexSessionTitle`: the first usable user message (either form) of a rollout prefix, skipping empty,
/// `<…>` command artifacts and `[$…`/`[@…` skill invocations, cleaned like a first prompt.
pub fn session_title(transcript: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
    }
    for line in transcript.split('\n') {
        if js_trim(line).is_empty() || !may_hold_user_message(line) {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.kind.get() != Some("event_msg") {
            continue;
        }
        let mut payload_scratch = None;
        let Some(payload) = row
            .payload
            .and_then(|p| from_object_text::<EventPayload<'_>>(p.get(), &mut payload_scratch))
        else {
            continue;
        };
        let Some(message) = payload.user_text() else {
            continue;
        };
        let collapsed = collapse_js_whitespace(&message);
        let cleaned = js_trim(&collapsed);
        if cleaned.is_empty() || cleaned.starts_with('<') || is_skill_invocation(cleaned) {
            continue;
        }
        return Some(clean_prompt_title(cleaned));
    }
    None
}

// ---- model -----------------------------------------------------------------------------------------

/// `codexModelFromRollout`: the freshest `turn_context` `payload.model`, trimmed, non-empty.
pub fn model_from_rollout(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Payload<'a> {
        #[serde(borrow, default)]
        model: LenientStr<'a>,
    }
    for line in text.split('\n').rev() {
        if !line.contains("turn_context") {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if row.kind.get() != Some("turn_context") {
            continue;
        }
        let mut payload_scratch = None;
        let model = row
            .payload
            .and_then(|p| from_object_text::<Payload<'_>>(p.get(), &mut payload_scratch))
            .and_then(|p| p.model.get().map(|m| js_trim(m).to_owned()));
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            return Some(m);
        }
    }
    None
}

/// The text after `key\s*=\s*` on a top-level TOML line (`/^\s*<key>\s*=\s*(.*)$/`): `None` when the line
/// is not that assignment, or when the rest holds a line terminator (`.` never matches one, and `$` is
/// the end of the line text, so a CRLF line does not match at all).
pub fn toml_assignment<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line
        .trim_start_matches(is_js_whitespace)
        .strip_prefix(key)?;
    let rest = rest
        .trim_start_matches(is_js_whitespace)
        .strip_prefix('=')?;
    let rest = rest.trim_start_matches(is_js_whitespace);
    (!rest.contains(is_js_line_terminator)).then_some(rest)
}

/// `/^\s*\[/`: a table header, past which no root key lives.
pub fn is_toml_table_header(line: &str) -> bool {
    line.trim_start_matches(is_js_whitespace).starts_with('[')
}

/// `codexConfigModel`: the root `model = "…"` (or `'…'`) of `config.toml`, the weakest model source.
/// A basic string is decoded as JSON (a trailing comment after the closing quote is ignored); a present
/// but unusable value stops the scan with no model.
pub fn config_model(toml: &str) -> Option<String> {
    for line in toml.split('\n') {
        if is_toml_table_header(line) {
            break;
        }
        let Some(rest) = toml_assignment(line, "model") else {
            continue;
        };
        let rest = js_trim(rest);
        if let Some(body) = basic_string_body(rest) {
            let mut scratch = None;
            let quoted = format!("\"{body}\"");
            return from_json_text::<String>(&quoted, &mut scratch).filter(|v| !v.is_empty());
        }
        if let Some(inner) = rest.strip_prefix('\'')
            && let Some(end) = inner.find('\'')
        {
            return inner
                .get(..end)
                .filter(|v| !v.is_empty())
                .map(str::to_owned);
        }
        return None;
    }
    None
}

/// `/^"((?:[^"\\]|\\.)*)"/`: the body of a leading double-quoted string with backslash escapes.
fn basic_string_body(rest: &str) -> Option<&str> {
    let inner = rest.strip_prefix('"')?;
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return inner.get(..i),
            // `\\.`: `.` never matches a line terminator, and the rest holds none.
            '\\' => {
                chars.next()?;
            }
            _ => {}
        }
    }
    None
}

/// `codexSessionModel`: the hook payload's own `model` (exact), else the freshest rollout `turn_context`
/// (a bounded tail, then the head prefix), else `config.toml`'s default.
pub fn session_model(
    input_model: Option<&str>,
    prefix: &str,
    transcript_path: &str,
    codex_home: &str,
) -> Option<String> {
    if let Some(m) = input_model.map(js_trim).filter(|m| !m.is_empty()) {
        return Some(m.to_owned());
    }
    if !transcript_path.is_empty()
        && let Ok(tail) = fsx::read_suffix(Path::new(transcript_path), MODEL_TAIL_BYTES)
        && let Some(m) = model_from_rollout(&tail)
    {
        return Some(m);
    }
    if !prefix.is_empty()
        && let Some(m) = model_from_rollout(prefix)
    {
        return Some(m);
    }
    let config = fsx::read_limited_following(
        Path::new(&node::join(codex_home, "config.toml")),
        CONFIG_TOML_READ_LIMIT,
    )
    .ok()?;
    config_model(&config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_and_rollout_titles() {
        let index = [
            r#"{"id":"s1","thread_name":"First  name"}"#,
            r#"{"id":"s2","thread_name":"other"}"#,
            r#"{"id":"s1","thread_name":"  Second name "}"#,
            r#"{"id":"s1","thread_name":"   "}"#,
        ]
        .join("\n");
        assert_eq!(thread_name(&index, "s1").as_deref(), Some("Second name"));
        let rollout = [
            r#"{"type":"session_meta","payload":{"cwd":"/p","originator":"codex-tui"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"[$nomo:pair](x)"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"<ctx>"}}"#,
            r#"{"type":"event_msg","payload":{"type":"user_message","message":"Fix **this**"}}"#,
        ]
        .join("\n");
        assert_eq!(session_title(&rollout).as_deref(), Some("Fix this"));
        assert_eq!(rollout_meta_cwd(&rollout).as_deref(), Some("/p"));
        assert_eq!(
            rollout_meta_originator(&rollout).as_deref(),
            Some("codex-tui")
        );
    }

    #[test]
    fn the_title_comes_from_a_user_message_item_too() {
        let item = |ty: &str, content: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","turn_id":"t","item":{{"type":"{ty}","id":"i","client_id":"c","content":{content}}}}}}}"#
            )
        };
        let rollout = [
            item("AgentMessage", r#"[{"type":"text","text":"Not the user"}]"#),
            item("UserMessage", r#"[{"type":"local_image","path":"/p.png"}]"#),
            item("UserMessage", r#"[{"type":"text","text":"<ctx>"}]"#),
            item(
                "UserMessage",
                r#"[{"type":"text","text":"Fix ","text_elements":[]},{"type":"local_image","path":"/p.png"},{"type":"text","text":"**this**"}]"#,
            ),
            item("UserMessage", r#"[{"type":"text","text":"Later"}]"#),
        ]
        .join("\n");
        assert_eq!(session_title(&rollout).as_deref(), Some("Fix this"));
        let broken = [item("UserMessage", "5"), item("UserMessage", "[5]")].join("\n");
        assert_eq!(session_title(&broken), None);
    }

    #[test]
    fn models() {
        let r = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"a\"}}\n{\"type\":\"turn_context\",\"payload\":{\"model\":\" b \"}}";
        assert_eq!(model_from_rollout(r).as_deref(), Some("b"));
        assert_eq!(
            config_model("model = \"gpt-5\" # c\n[x]\nmodel=\"no\"").as_deref(),
            Some("gpt-5")
        );
        assert_eq!(config_model("model = 'lit'").as_deref(), Some("lit"));
        assert_eq!(config_model("model = \"a\\u0062\"").as_deref(), Some("ab"));
        assert_eq!(
            config_model("model = 5\nmodel = \"late\""),
            None,
            "present but unusable stops"
        );
        assert_eq!(
            config_model("model = \"crlf\"\r"),
            None,
            "a CRLF line does not match"
        );
        assert_eq!(config_model("[t]\nmodel = \"x\""), None);
        assert_eq!(config_model("models = \"x\""), None);
        assert_eq!(
            session_model(Some(" m "), "", "", "/nowhere").as_deref(),
            Some("m")
        );
    }

    /// `ledger-adapter-codex-rollout`: the Codex rollout-tail classifiers, dispatched on the row name's
    /// first word. `codexPlanPickerTailAnalysis` rows run `codexPidPlanPickerState` over a live pid (this
    /// test process) and a rollout file holding the tail; a `readError` row points at a missing file.
    #[test]
    fn ledger_adapter_codex_rollout_vectors() {
        use crate::agents::codex::{locate, plan_picker, request_user_input_detail, turn};
        use crate::agents::tails::{self, ApprovalTail};
        use crate::base::fsx::testdir::TestDir;
        use crate::crypto::vectors::{rows, str_at};
        let dir = TestDir::new("ledger-codex-rollout");
        let rollout_path = dir.path().join("rollout.jsonl");
        let user_input = |tail: &str| {
            let u = tails::codex_tail_pending_user_input(tail);
            (u.as_ref().map(|_| "userInput"), u.and_then(|u| u.detail))
        };
        for r in rows("ledger-adapter-codex-rollout.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let tail = || str_at(a, "/tail");
            let got = match name.split(' ').next() {
                Some("codexTurnActiveFromTail") => serde_json::json!({
                    "active": turn::turn_active_from_tail(tail(), a["silentForMs"].as_f64().unwrap())
                }),
                Some("codexPlanPickerTailAnalysis") => {
                    let path = if a["readError"].is_string() {
                        dir.path().join("missing.jsonl")
                    } else {
                        std::fs::write(&rollout_path, tail()).unwrap();
                        rollout_path.clone()
                    };
                    let pid = crate::base::procs::Pid(std::process::id());
                    let evidence = plan_picker::pid_evidence(
                        pid,
                        path.to_str().unwrap(),
                        "/nonexistent-codex-home",
                    );
                    serde_json::json!({ "state": evidence.state.as_str() })
                }
                Some("codexPlanPickerStateFromTail") => {
                    serde_json::json!({ "state": plan_picker::state_from_tail(tail()).as_str() })
                }
                Some("rolloutMetaCwd") => {
                    serde_json::json!({ "cwd": rollout_meta_cwd(str_at(a, "/head")) })
                }
                Some("codexTailPendingApproval") => {
                    let (kind, detail) = user_input(tail());
                    serde_json::json!({
                        "pending": tails::codex_tail_pending_approval(tail()),
                        "attentionKind": kind,
                        "userInputDetail": detail,
                    })
                }
                Some("requestUserInputDetail") => {
                    let raw = serde_json::value::RawValue::from_string(a["toolInput"].to_string())
                        .unwrap();
                    serde_json::json!({ "detail": request_user_input_detail(Some(&raw)) })
                }
                Some("codexAdapter") => {
                    let (kind, detail) = ApprovalTail::Codex
                        .user_input(tail())
                        .map_or((None, None), |u| (Some("userInput"), u.detail));
                    serde_json::json!({
                        "pending": ApprovalTail::Codex.pending(tail()),
                        "attentionKind": kind,
                        "detail": detail,
                    })
                }
                Some("codexDesktopOriginator") => {
                    serde_json::json!({ "desktop": locate::desktop_originator(str_at(a, "/head")) })
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// `ledger-adapter-codex-sessions-tree`: TS `codexNewestRolloutForCwd` and
    /// `codexRolloutExistsForSession` over the row's `CODEX_HOME` tree, recreated with its mtimes.
    #[test]
    fn ledger_adapter_codex_sessions_tree_vectors() {
        use crate::base::fsx::testdir::TestDir;
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-adapter-codex-sessions-tree.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let dir = TestDir::new("ledger-codex-tree");
            let home = dir.path().to_str().unwrap();
            for (rel, f) in a["files"].as_object().unwrap() {
                let path = dir.path().join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, str_at(f, "/text")).unwrap();
                let mtime = std::time::UNIX_EPOCH
                    + std::time::Duration::from_millis(f["mtimeMs"].as_u64().unwrap());
                std::fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(mtime)
                    .unwrap();
            }
            let home = if a["home"] == "<missing>" {
                "/nonexistent/codex-home"
            } else {
                home
            };
            let got = match name.split(' ').next() {
                Some("codexNewestRolloutForCwd") => {
                    let path = newest_rollout_for_cwd(str_at(a, "/cwd"), home)
                        // `node::join` writes `/` on Windows too (NOM-320): compare against the same spelling.
                        .map(|p| {
                            p.to_str()
                                .unwrap()
                                .replace(&node::normalize(home), "<root>")
                        });
                    serde_json::json!({ "path": path })
                }
                Some("codexRolloutExistsForSession") => serde_json::json!({
                    "exists": rollout_exists_for_session(str_at(a, "/sessionId"), home)
                }),
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
