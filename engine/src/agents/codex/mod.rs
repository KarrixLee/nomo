//! Codex: tool details, the question preview, titles and model (`adapter.ts`, the Codex parts). Rollout
//! files, the Plan picker, creation guards and discovery live in the child modules.

pub mod discover;
pub mod ghost;
pub mod live;
pub mod locate;
pub mod plan_picker;
pub mod rollout;
pub mod trust;
pub mod turn;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::agents::title::clean_prompt_title;
use crate::base::json::{LenientStr, from_json_text, from_object_text};
use crate::base::jsstr::{collapse_js_whitespace, js_trim};
use crate::hook::HookInput;

/// The Codex adapter's title (`codexAdapter.title`): the `session_index.jsonl` thread name (re-read every
/// hook, so a later hook upgrades a prompt-derived fallback), else the rollout prefix's first user message,
/// else the `UserPromptSubmit` prompt cleaned (which may be `""`: kept as is, as TypeScript does).
pub fn title(
    session_id: &str,
    prefix: &str,
    input: &HookInput<'_>,
    codex_home: &str,
) -> Option<String> {
    if let Some(t) = rollout::index_title(session_id, codex_home) {
        return Some(t);
    }
    if !prefix.is_empty()
        && let Some(t) = rollout::session_title(prefix)
    {
        return Some(t);
    }
    let prompt = input.prompt.non_empty()?;
    (input.event() == "UserPromptSubmit").then(|| clean_prompt_title(prompt))
}

/// The Codex adapter's model (`codexSessionModel`).
pub fn model(
    input: &HookInput<'_>,
    prefix: &str,
    transcript_path: &str,
    codex_home: &str,
) -> Option<String> {
    rollout::session_model(input.model.get(), prefix, transcript_path, codex_home)
}

/// Codex CLI native tool names (canonical hook payload `tool_name`s) → sub-status key (`codexToolDetail`).
pub fn tool_detail(tool_name: &str) -> Option<&'static str> {
    Some(match tool_name {
        "shell" | "local_shell" => "running",
        "apply_patch" => "editing",
        "view_image" => "reading",
        "web_search" => "web",
        "spawn_agent" => "delegating",
        "update_plan" => "planning",
        _ => return None,
    })
}

/// The first human-facing question of a Codex `request_user_input` call, as the phone row's one-line
/// preview: `"<header>: <question>"` unless the question already starts with its header, whitespace
/// collapsed, clipped to 240 code points. Accepts the hook's parsed `tool_input` object or the rollout's
/// JSON-string `arguments` (a JSON string holding JSON text). `None` when there is no readable question.
pub fn request_user_input_detail(tool_input: Option<&RawValue>) -> Option<String> {
    #[derive(Deserialize)]
    struct Input<'a> {
        #[serde(borrow, default)]
        questions: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Question<'a> {
        #[serde(borrow, default)]
        question: LenientStr<'a>,
        #[serde(borrow, default)]
        header: LenientStr<'a>,
    }
    let raw = tool_input?.get();
    // A JSON string is the rollout's `arguments`: parse the text it holds (`JSON.parse`, failure → none).
    let mut raw_scratch = None;
    let inner: Option<String> = if raw.starts_with('"') {
        from_json_text::<String>(raw, &mut raw_scratch)
    } else {
        None
    };
    let object_text = inner.as_deref().unwrap_or(raw);
    // The decoded `arguments` text is a fresh document, with its own JSON.parse repairs if it needs any.
    let mut scratch = None;
    let input: Input<'_> = from_object_text(object_text, &mut scratch)?;
    let mut questions_scratch = None;
    let questions: Vec<&RawValue> = from_json_text(input.questions?.get(), &mut questions_scratch)?;
    let mut first_scratch = None;
    let first: Question<'_> = from_object_text(questions.first()?.get(), &mut first_scratch)?;

    let question = first.question.get().map_or_else(String::new, |q| {
        js_trim(&collapse_js_whitespace(q)).to_owned()
    });
    if question.is_empty() {
        return None;
    }
    let header = first.header.get().map_or_else(String::new, |h| {
        js_trim(&collapse_js_whitespace(h)).to_owned()
    });
    let text = if !header.is_empty()
        && !question
            .to_lowercase()
            .starts_with(&format!("{}:", header.to_lowercase()))
    {
        format!("{header}: {question}")
    } else {
        question
    };
    Some(crate::agents::clip_detail(&text))
}
