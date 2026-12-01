//! A question card's options on the wire, and the phone's answer mapped back onto them
//! (`permission.ts` `usableQuestions`, `buildPermissionQuestions`, `capPermissionWireText`,
//! `questionsFullText`, `resolveAnswer`, `extrasArray`, `answerExtrasAccepted`).
//!
//! ONE filter ([`usable_questions`]) feeds both ends: what the phone renders and what its positional
//! `answers` zip against. An entry skipped here is skipped identically on both, so an answer can never
//! shift onto the wrong question.

use std::borrow::Cow;

use serde::Serialize;
use serde_json::Value;

use crate::agents::AnswerExtras;
use crate::base::json::{JsonObject, to_js_json};
use crate::base::jsstr::{code_point_len, code_point_prefix, js_trim, utf16_len};
use crate::wire::blob::RECORD_FULL_TEXT_MAX_CHARS;

/// Longest question text kept on the card (display only: the answers map is keyed by the ORIGINAL text).
pub const QUESTION_TEXT_MAX: usize = 240;
/// Longest option label kept on the card.
pub const QUESTION_LABEL_MAX: usize = 60;
/// Longest option description kept on the card: a sanity ceiling; the fit steps it down rung by rung.
pub const QUESTION_DESCRIPTION_MAX: usize = 600;
/// Longest option preview kept on the card (NOM-59). The answer echoes the ORIGINAL preview.
pub const QUESTION_PREVIEW_MAX: usize = 600;
/// Description caps the fit tries, widest first, before the picker gives up its descriptions entirely.
pub const QUESTION_DESCRIPTION_LADDER: [usize; 6] = [400, 280, 200, 160, 120, 80];
/// The cap on one phone answer string, and on each `other`/`notes` extra (UTF-16 units). Refused, never
/// sliced: a cut multi-select answer could read as a shorter, different real selection.
pub const ANSWER_MAX: usize = 500;

/// OpenCode's question tool is literally named `question`: a pinned cross-repo contract (the phone keys
/// its question matrix off this spelling together with the agent).
pub const OPENCODE_QUESTION_TOOL: &str = "question";

/// `capPermissionWireText`: at most `max` code points, ending in `…` when cut (never half a character).
pub fn cap_wire_text(value: &str, max: usize) -> Cow<'_, str> {
    if code_point_len(value) <= max {
        Cow::Borrowed(value)
    } else {
        Cow::Owned(format!(
            "{}…",
            code_point_prefix(value, max.saturating_sub(1))
        ))
    }
}

/// [`cap_wire_text`] on a value that may already be owned (a re-cap down the description ladder).
fn recap<'a>(value: &Cow<'a, str>, max: usize) -> Cow<'a, str> {
    match value {
        Cow::Borrowed(s) => cap_wire_text(s, max),
        Cow::Owned(s) => Cow::Owned(cap_wire_text(s, max).into_owned()),
    }
}

/// One question the agent sent that is both SHOWABLE and ANSWERABLE, with its ORIGINAL texts.
#[derive(Debug, Clone)]
pub struct UsableQuestion<'a> {
    pub text: &'a str,
    /// `header` when it is a non-empty string.
    pub header: Option<&'a str>,
    pub multi_select: bool,
    /// NOM-63: the Codex question accepts free-text "Other".
    pub is_other: bool,
    pub labels: Vec<&'a str>,
    /// Aligned with `labels`; `""` when the option has none.
    pub descriptions: Vec<&'a str>,
    /// Aligned with `labels`; `""` when the option has none.
    pub previews: Vec<&'a str>,
}

fn str_field<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.as_object()?.get(key)?.as_str()
}

/// `usableQuestions`: entries with a non-empty `question` and at least one non-empty option label. ANY
/// question with a `kind` other than `"choice"` drops the whole picker (NOM-60): a picker covering only
/// some questions would make the answers map partial.
pub fn usable_questions(tool_input: &JsonObject) -> Vec<UsableQuestion<'_>> {
    let Some(Value::Array(qs)) = tool_input.get("questions") else {
        return Vec::new();
    };
    let non_choice = qs.iter().any(|q| {
        q.as_object()
            .and_then(|o| o.get("kind"))
            .is_some_and(|kind| kind.as_str() != Some("choice"))
    });
    if non_choice {
        return Vec::new();
    }
    let mut out = Vec::new();
    for raw in qs {
        let text = str_field(raw, "question").unwrap_or("");
        if text.is_empty() {
            continue;
        }
        let mut labels = Vec::new();
        let mut descriptions = Vec::new();
        let mut previews = Vec::new();
        if let Some(Value::Array(options)) = raw.as_object().and_then(|o| o.get("options")) {
            for opt in options {
                if let Some(label) = str_field(opt, "label").filter(|l| !l.is_empty()) {
                    labels.push(label);
                    descriptions.push(str_field(opt, "description").unwrap_or(""));
                    previews.push(str_field(opt, "preview").unwrap_or(""));
                }
            }
        }
        if labels.is_empty() {
            continue;
        }
        let flag = |key: &str| raw.as_object().and_then(|o| o.get(key)) == Some(&Value::Bool(true));
        out.push(UsableQuestion {
            text,
            header: str_field(raw, "header").filter(|h| !h.is_empty()),
            multi_select: flag("multiSelect"),
            is_other: flag("isOther"),
            labels,
            descriptions,
            previews,
        });
    }
    out
}

/// One question as it rides the sealed card, compact keys in the frozen order `q, h?, m?, o, d?, p?, x?`
/// (mirrored 1:1 by the phone). `p` holds `null` for an option without a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PermissionQuestion<'a> {
    pub q: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub m: Option<bool>,
    pub o: Vec<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub d: Option<Vec<Cow<'a, str>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p: Option<Vec<Option<Cow<'a, str>>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<bool>,
}

#[cfg(test)]
impl<'a> PermissionQuestion<'a> {
    /// A golden vector's question JSON (`{q, h?, m?, o, d?, p?, x?}`) as the struct.
    pub(crate) fn from_vector(v: &'a Value) -> Self {
        fn texts(a: &Value) -> Vec<Cow<'_, str>> {
            a.as_array()
                .unwrap()
                .iter()
                .map(|t| Cow::Borrowed(t.as_str().unwrap()))
                .collect()
        }
        PermissionQuestion {
            q: Cow::Borrowed(v["q"].as_str().unwrap()),
            h: v.get("h").map(|h| h.as_str().unwrap()),
            m: v.get("m").map(|m| m.as_bool().unwrap()),
            o: texts(&v["o"]),
            d: v.get("d").map(texts),
            p: v.get("p").map(|p| {
                p.as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_str().map(Cow::Borrowed))
                    .collect()
            }),
            x: v.get("x").map(|x| x.as_bool().unwrap()),
        }
    }
}

/// Whether the card's texts are capped for the wire, or the uncut set (the `permission-questions` full
/// text, NOM-239: one builder, so both have the same keys, order and length by construction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caps {
    Wire,
    Uncut,
}

/// `buildPermissionQuestions`: the choice list compacted for the wire; `[]` for any tool that is not a
/// question.
pub fn build_permission_questions(
    tool_input: &JsonObject,
    caps: Caps,
) -> Vec<PermissionQuestion<'_>> {
    fn cap(value: &str, max: usize, caps: Caps) -> Cow<'_, str> {
        match caps {
            Caps::Wire => cap_wire_text(value, max),
            Caps::Uncut => Cow::Borrowed(value),
        }
    }
    usable_questions(tool_input)
        .into_iter()
        .map(|u| {
            let descriptions: Vec<Cow<'_, str>> = u
                .descriptions
                .iter()
                .map(|d| cap(d, QUESTION_DESCRIPTION_MAX, caps))
                .collect();
            let has_description = descriptions.iter().any(|d| !d.is_empty());
            // The agent only renders previews for single-select questions.
            let previews =
                (!u.multi_select && u.previews.iter().any(|p| !p.is_empty())).then(|| {
                    u.previews
                        .iter()
                        .map(|p| (!p.is_empty()).then(|| cap(p, QUESTION_PREVIEW_MAX, caps)))
                        .collect()
                });
            PermissionQuestion {
                q: cap(u.text, QUESTION_TEXT_MAX, caps),
                h: u.header,
                m: u.multi_select.then_some(true),
                o: u.labels
                    .iter()
                    .map(|l| cap(l, QUESTION_LABEL_MAX, caps))
                    .collect(),
                d: has_description.then_some(descriptions),
                p: previews,
                x: u.is_other.then_some(true),
            }
        })
        .collect()
}

/// The fit's question candidates, best first (`fitPermissionDetail`): the full set, then without previews
/// (the least essential field), then each description rung, then bare labels. Only descriptions are ever
/// shortened: a partial question or option list would be a lie. Built one at a time, so the common case
/// (the full set fits) builds nothing past the first.
pub fn question_candidate<'a>(
    questions: &[PermissionQuestion<'a>],
    rung: usize,
) -> Option<Vec<PermissionQuestion<'a>>> {
    let without_previews = |q: &PermissionQuestion<'a>| PermissionQuestion {
        p: None,
        ..q.clone()
    };
    let ladder = QUESTION_DESCRIPTION_LADDER.len();
    match rung {
        0 => Some(questions.to_vec()),
        1 => Some(questions.iter().map(without_previews).collect()),
        r if r < 2 + ladder => {
            let max = *QUESTION_DESCRIPTION_LADDER.get(r - 2)?;
            Some(
                questions
                    .iter()
                    .map(|q| PermissionQuestion {
                        d: q.d
                            .as_ref()
                            .map(|d| d.iter().map(|x| recap(x, max)).collect()),
                        ..without_previews(q)
                    })
                    .collect(),
            )
        }
        r if r == 2 + ladder => Some(
            questions
                .iter()
                .map(|q| PermissionQuestion {
                    d: None,
                    ..without_previews(q)
                })
                .collect(),
        ),
        _ => None,
    }
}

/// `questionsFullText`: the uncut set as JSON text, only when the card's set was cut, and only when the
/// text is within the record cap (cut JSON is unreadable, so an absurd set uploads nothing).
pub fn questions_full_text(full: &[PermissionQuestion<'_>], truncated: bool) -> Option<String> {
    if !truncated || full.is_empty() {
        return None;
    }
    let json = to_js_json(full).ok()?;
    (code_point_len(&json) <= RECORD_FULL_TEXT_MAX_CHARS).then_some(json)
}

/// `resolveAnswer`: map ONE answer string back onto the question's ORIGINAL labels. The whole string is
/// tried as one label first (a label may contain a comma), then the multi-select `"A, B"` form; each piece
/// must match exactly one label in its raw or capped form, or the whole answer is unanswerable.
pub fn resolve_answer(answer: &str, labels: &[&str]) -> Option<String> {
    let match_one = |piece: &str| -> Option<&str> {
        let mut hit: Option<&str> = None;
        for label in labels {
            if *label == piece || cap_wire_text(label, QUESTION_LABEL_MAX) == piece {
                match hit {
                    Some(h) if h != *label => return None, // ambiguous: two distinct labels match
                    _ => hit = Some(label),
                }
            }
        }
        hit
    };
    if let Some(whole) = match_one(answer) {
        return Some(whole.to_owned());
    }
    let pieces: Vec<&str> = answer
        .split(',')
        .map(js_trim)
        .filter(|p| !p.is_empty())
        .collect();
    if pieces.is_empty() {
        return None;
    }
    let mut mapped = Vec::with_capacity(pieces.len());
    for piece in pieces {
        mapped.push(match_one(piece)?);
    }
    Some(mapped.join(", "))
}

/// `extrasArray`: one NOM-54 extras array (`other` / `notes`) normalised to trimmed strings (`""` = none).
/// Absent (or `null`) is all-empty; `None` = unrepresentable (not an array, wrong length, an entry that is
/// neither a string nor null, or a string over [`ANSWER_MAX`]).
pub fn extras_array(value: Option<&Value>, length: usize) -> Option<Vec<&str>> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Some(vec![""; length]);
    };
    let entries = value.as_array().filter(|a| a.len() == length)?;
    entries
        .iter()
        .map(|entry| match entry {
            Value::Null => Some(""),
            Value::String(s) => Some(js_trim(s)).filter(|t| utf16_len(t) <= ANSWER_MAX),
            _ => None,
        })
        .collect()
}

/// `answerExtrasAccepted`: whether the channel can carry these (normalised) extras. Silently dropping
/// typed text would be a lie, so a non-empty extra the channel cannot carry releases the hold.
pub fn answer_extras_accepted(cap: AnswerExtras, other: &[&str], notes: &[&str]) -> bool {
    if cap == AnswerExtras::All {
        return true;
    }
    if notes.iter().any(|t| !t.is_empty()) {
        return false;
    }
    cap == AnswerExtras::OtherOnly || other.iter().all(|t| t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::parse_object;

    fn input(json: &str) -> JsonObject {
        parse_object(json).unwrap()
    }

    #[test]
    fn caps_count_code_points_and_never_split_a_character() {
        assert_eq!(cap_wire_text("abc", 3), "abc");
        assert_eq!(cap_wire_text("abcd", 3), "ab…");
        assert_eq!(cap_wire_text("🚀🚀🚀🚀", 3), "🚀🚀…");
    }

    #[test]
    fn a_non_choice_kind_drops_the_whole_picker() {
        let ti = input(
            r#"{"questions":[{"question":"a","options":[{"label":"x"}]},{"question":"b","kind":null,"options":[{"label":"y"}]}]}"#,
        );
        assert!(usable_questions(&ti).is_empty());
        let ti = input(
            r#"{"questions":[{"question":"a","kind":"choice","options":[{"label":"x"},{"label":""}]},{"question":"","options":[{"label":"y"}]},{"question":"c","options":[]}]}"#,
        );
        let u = usable_questions(&ti);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].labels, ["x"]);
    }

    #[test]
    fn wire_keys_and_order() {
        let ti = input(
            r#"{"questions":[{"question":"Q","header":"H","multiSelect":true,"isOther":true,"options":[{"label":"A","description":"","preview":"p"},{"label":"B","description":"d"}]}]}"#,
        );
        let qs = build_permission_questions(&ti, Caps::Wire);
        assert_eq!(
            to_js_json(&qs).unwrap(),
            r#"[{"q":"Q","h":"H","m":true,"o":["A","B"],"d":["","d"],"x":true}]"#
        );
        let ti = input(
            r#"{"questions":[{"question":"Q","options":[{"label":"A","preview":"p"},{"label":"B"}]}]}"#,
        );
        assert_eq!(
            to_js_json(&build_permission_questions(&ti, Caps::Wire)).unwrap(),
            r#"[{"q":"Q","o":["A","B"],"p":["p",null]}]"#
        );
    }

    #[test]
    fn candidates_shed_previews_then_descriptions() {
        let ti = input(&format!(
            r#"{{"questions":[{{"question":"Q","options":[{{"label":"A","description":"{}","preview":"p"}}]}}]}}"#,
            "d".repeat(500)
        ));
        let qs = build_permission_questions(&ti, Caps::Wire);
        let all: Vec<_> = (0..).map_while(|r| question_candidate(&qs, r)).collect();
        assert_eq!(all.len(), 9);
        assert!(all[0][0].p.is_some() && all[1][0].p.is_none());
        let first_rung = &all[2][0].d.as_ref().unwrap()[0];
        assert_eq!(code_point_len(first_rung), 400);
        assert!(first_rung.ends_with('…'));
        assert!(all[8][0].d.is_none());
    }

    #[test]
    fn answers_round_trip_capped_labels_and_refuse_ambiguity() {
        let long = "L".repeat(70);
        let capped = format!("{}…", "L".repeat(59));
        let labels = [long.as_str(), "Short", "A, B"];
        assert_eq!(
            resolve_answer(&capped, &labels).as_deref(),
            Some(long.as_str())
        );
        assert_eq!(resolve_answer("A, B", &labels).as_deref(), Some("A, B"));
        assert_eq!(
            resolve_answer("Short, Short", &labels).as_deref(),
            Some("Short, Short")
        );
        assert_eq!(resolve_answer("Z", &labels), None);
        // Two distinct labels that cap to the same wire text: ambiguous.
        let a = format!("{}a", "L".repeat(65));
        let b = format!("{}b", "L".repeat(65));
        assert_eq!(resolve_answer(&capped, &[a.as_str(), b.as_str()]), None);
    }

    #[test]
    fn extras_are_refused_never_sliced() {
        assert_eq!(extras_array(None, 2), Some(vec!["", ""]));
        assert_eq!(extras_array(Some(&Value::Null), 1), Some(vec![""]));
        let v: Value = serde_json::from_str(r#"[" t ",null]"#).unwrap();
        assert_eq!(extras_array(Some(&v), 2), Some(vec!["t", ""]));
        assert_eq!(extras_array(Some(&v), 3), None);
        let v: Value = serde_json::from_str("[1]").unwrap();
        assert_eq!(extras_array(Some(&v), 1), None);
        let over = Value::Array(vec![Value::String("x".repeat(501))]);
        assert_eq!(extras_array(Some(&over), 1), None);
        assert!(answer_extras_accepted(
            AnswerExtras::OtherOnly,
            &["t"],
            &[""]
        ));
        assert!(!answer_extras_accepted(
            AnswerExtras::OtherOnly,
            &[""],
            &["n"]
        ));
        assert!(!answer_extras_accepted(AnswerExtras::None, &["t"], &[""]));
    }

    /// `spec/vectors/ledger-hold-questions.json`: `buildPermissionQuestions` capped and uncut (exact text),
    /// and `questionsFullText` pinned by length, code points and sha256.
    #[test]
    fn ledger_hold_questions_vectors() {
        use crate::crypto::vectors::{expand, rows, str_at};
        use sha2::Digest as _;
        for r in rows("ledger-hold-questions.json") {
            let name = str_at(&r, "/name");
            let i = expand(&r["input"]);
            if let Some(full) = i["full"].as_array() {
                let full: Vec<_> = full.iter().map(PermissionQuestion::from_vector).collect();
                let got =
                    questions_full_text(&full, i["truncated"].as_bool().unwrap()).map(|out| {
                        serde_json::json!({
                            "utf16Length": utf16_len(&out),
                            "codePoints": code_point_len(&out),
                            "sha256": crate::crypto::hex(&sha2::Sha256::digest(out.as_bytes())),
                        })
                    });
                assert_eq!(
                    got.as_ref().unwrap_or(&Value::Null),
                    &r["expected"],
                    "{name}"
                );
                continue;
            }
            let ti = input(&i["toolInput"].to_string());
            assert_eq!(
                to_js_json(&build_permission_questions(&ti, Caps::Wire)).unwrap(),
                str_at(&r, "/expected/cappedText"),
                "{name}: capped"
            );
            assert_eq!(
                to_js_json(&build_permission_questions(&ti, Caps::Uncut)).unwrap(),
                str_at(&r, "/expected/uncutText"),
                "{name}: uncut"
            );
        }
    }
}
