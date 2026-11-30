//! Which Codex `request_user_input` shapes the phone can DISPLAY and LOSSLESSLY ANSWER
//! (`codex-user-input-shape.ts` `renderableCodexUserInput`, HD-85).
//!
//! The app-server bridge (`remote_input`) is its only caller and the only producer of a Codex question
//! card. It was once shared with a blocking `PreToolUse` hook so the two would agree on ownership, but that
//! hook can never answer a question (it can rewrite a tool's input, never substitute its result) and was
//! deleted; see the note at the top of `hold`.

use std::collections::HashSet;

use serde_json::Value;

use crate::base::json::JsonObject;
use crate::base::jsstr::{js_trim, utf16_len};
use crate::hold::questions::{ANSWER_MAX, QUESTION_LABEL_MAX, cap_wire_text};

/// Convert only a shape the bridge can display and losslessly answer: the Claude-shaped tool input
/// `{questions:[{question, header?, multiSelect:false, options:[{label, description}], isOther?:true}]}`
/// that the shared card builders read. `None` = the Mac picker keeps ownership.
///
/// `questions` is the request's question list as JSON (the request's typed questions, serialised, in
/// production; any value from the vectors and the fuzzer).
pub fn renderable_codex_user_input(questions: &Value) -> Option<JsonObject> {
    let raw_questions = questions.as_array()?;
    if raw_questions.is_empty() || raw_questions.len() > 3 {
        return None;
    }
    let mut out = Vec::with_capacity(raw_questions.len());
    // The question ids never reach the phone (the card is positional), but the ANSWER path maps the
    // phone's positional picks back onto them (`codex_answers_from_phone`). An id that is missing/empty,
    // or shared by two questions, makes that map lossy: the answers collapse onto one key and a real
    // human decision is silently dropped. This is the chokepoint every path passes through, so the
    // request is refused here, before an unanswerable card is ever shown, and the Mac picker keeps it.
    let mut ids: HashSet<&str> = HashSet::with_capacity(raw_questions.len());
    for raw in raw_questions {
        let q = raw.as_object()?;
        if q.get("isSecret") == Some(&Value::Bool(true)) {
            return None;
        }
        let question = q.get("question").and_then(Value::as_str)?;
        if question.is_empty() {
            return None;
        }
        let id = q
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())?;
        if !ids.insert(id) {
            return None;
        }
        let options = q.get("options").and_then(Value::as_array)?;
        if options.is_empty() {
            return None;
        }
        let mut rendered = Vec::with_capacity(options.len());
        let mut labels: HashSet<&str> = HashSet::with_capacity(options.len());
        let mut capped: HashSet<String> = HashSet::with_capacity(options.len());
        for candidate in options {
            let option = candidate.as_object()?;
            let label = option.get("label").and_then(Value::as_str)?;
            if label.is_empty() || label != js_trim(label) || utf16_len(label) > ANSWER_MAX {
                return None;
            }
            // Unique raw AND unique after the phone's 60-character cap: two labels that display the same
            // could never be told apart in the phone's answer.
            if !labels.insert(label)
                || !capped.insert(cap_wire_text(label, QUESTION_LABEL_MAX).into_owned())
            {
                return None;
            }
            let description = option
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut o = JsonObject::new();
            o.insert("label".to_owned(), label.into());
            o.insert("description".to_owned(), description.into());
            rendered.push(Value::Object(o));
        }
        let mut entry = JsonObject::new();
        entry.insert("question".to_owned(), question.into());
        if let Some(header) = q.get("header").and_then(Value::as_str) {
            entry.insert("header".to_owned(), header.into());
        }
        entry.insert("multiSelect".to_owned(), false.into());
        entry.insert("options".to_owned(), Value::Array(rendered));
        // NOM-63: rides to the phone as the compact question's `x: true` (free-text Other accepted).
        if q.get("isOther") == Some(&Value::Bool(true)) {
            entry.insert("isOther".to_owned(), true.into());
        }
        out.push(Value::Object(entry));
    }
    let mut input = JsonObject::new();
    input.insert("questions".to_owned(), Value::Array(out));
    Some(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;
    use crate::crypto::vectors::{rows, str_at};
    use crate::hold::questions::{Caps, build_permission_questions};

    #[test]
    fn ledger_codex_question_render_rows() {
        let mut seen = 0;
        for row in rows("ledger-codex-question.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("renderableCodexUserInput"))
        {
            let name = str_at(row, "/name");
            let questions = &row["input"]["toolInput"]["questions"];
            let got = renderable_codex_user_input(questions);
            let expected = &row["expected"]["renderable"];
            match &got {
                None => assert!(expected.is_null(), "{name}"),
                Some(obj) => {
                    assert_eq!(&Value::Object(obj.clone()), expected, "{name}");
                    let compact = build_permission_questions(obj, Caps::Wire);
                    assert_eq!(
                        to_js_json(&compact).unwrap(),
                        to_js_json(&row["expected"]["compact"]).unwrap(),
                        "{name}"
                    );
                }
            }
            seen += 1;
        }
        assert_eq!(seen, 6);
    }

    fn q(label_a: &str, label_b: &str) -> Value {
        serde_json::json!([{ "id": "a", "question": "Q?", "options": [{ "label": label_a }, { "label": label_b }] }])
    }

    #[test]
    fn refuses_what_the_phone_cannot_answer_losslessly() {
        assert!(renderable_codex_user_input(&q("A", "B")).is_some());
        // Secret, option-less, padded, over-long, duplicate, and same-after-cap labels.
        let secret = serde_json::json!([{ "id": "a", "question": "Q?", "isSecret": true, "options": [{ "label": "A" }] }]);
        assert!(renderable_codex_user_input(&secret).is_none());
        let none = serde_json::json!([{ "id": "a", "question": "Q?", "options": [] }]);
        assert!(renderable_codex_user_input(&none).is_none());
        assert!(renderable_codex_user_input(&q(" A", "B")).is_none());
        assert!(renderable_codex_user_input(&q(&"x".repeat(501), "B")).is_none());
        assert!(renderable_codex_user_input(&q("A", "A")).is_none());
        let long = "y".repeat(70);
        assert!(
            renderable_codex_user_input(&q(&format!("{long}1"), &format!("{long}2"))).is_none()
        );
        // Four questions, or none, is not a picker.
        assert!(renderable_codex_user_input(&serde_json::json!([1, 2, 3, 4])).is_none());
        assert!(renderable_codex_user_input(&serde_json::json!([])).is_none());
        // A missing description reads as "".
        let got = renderable_codex_user_input(&q("A", "B")).unwrap();
        assert_eq!(
            to_js_json(&got).unwrap(),
            r#"{"questions":[{"question":"Q?","multiSelect":false,"options":[{"label":"A","description":""},{"label":"B","description":""}]}]}"#
        );
    }
}
