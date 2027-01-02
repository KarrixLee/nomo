//! The one decision line on stdout, and what each phone answer becomes (`permission.ts` `decisionLine`,
//! `allowLine`, `denyLine`, `allowAlwaysLine`, `allowModeLine`, `answerLine`, `emitDecision`).
//!
//! Byte contract: Claude Code reads `{"hookSpecificOutput":{…}}`; Codex reads the same object wrapped as
//! `{"continue":true,"hookSpecificOutput":{…}}` (`continue` first). A plain allow and a deny without a
//! message stay byte-identical to the pre-1.1 plugin.
//!
//! THE RELEASE RULE. On an answer tool (`AskUserQuestion`; OpenCode's `question`) a bare allow is dropped
//! by Claude Code interactively and becomes a hard DENY headless, so there is no safe line to print: such
//! an answer prints NOTHING and lets the hold go ("released"), and the agent shows its own picker.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::agents::Agent;
use crate::base::json::{JsonObject, LenientStr, set_key, to_js_json};
use crate::base::jsstr::{js_trim, utf16_len, utf16_prefix};

use super::card::{Part, Spread};
use super::grant::session_scoped_suggestions;
use super::questions::{
    ANSWER_MAX, OPENCODE_QUESTION_TOOL, answer_extras_accepted, extras_array, resolve_answer,
    usable_questions,
};
use super::{Trace, Tracer};

/// A custom deny message's cap (UTF-16 units): a runaway string must not bloat the line the agent parses.
const DENY_MESSAGE_MAX: usize = 500;
/// The frozen deny message when the phone sends none.
const DENY_DEFAULT: &str = "Denied from phone";

/// The phone's decrypted answer: the fields this build reads. Every field is lenient (a wrong type reads
/// as absent); unknown fields from a newer phone are ignored.
#[derive(Debug, Default, Deserialize)]
pub struct PhoneAnswer<'a> {
    #[serde(rename = "requestId", borrow, default)]
    pub request_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub decision: LenientStr<'a>,
    #[serde(borrow, default)]
    pub message: LenientStr<'a>,
    #[serde(borrow, default)]
    pub mode: LenientStr<'a>,
    #[serde(default)]
    pub answers: Option<Value>,
    #[serde(default)]
    pub other: Option<Value>,
    #[serde(default)]
    pub notes: Option<Value>,
}

/// Why an opened answer is not an answer at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerError {
    /// Not JSON (`JSON.parse` threw: the hold fails open).
    NotJson,
    /// JSON `null` (`null.requestId` threw: the hold fails open).
    Null,
    /// An object with a key no phone answer carries: something else sealed under the pairing key, such as
    /// a blob this computer sealed itself, replayed as an answer (plan D84).
    Foreign,
}

/// EVERY key a phone answer may carry: the iOS `CCDecisionAnswer` (`CCEnvelopeCrypto.swift`), all schema
/// versions. A CLOSED set (plan D84, security review F6): the pairing key seals in both directions with no
/// AAD (frozen wire, plan 5.3), so a compromised relay could hand a hold a blob THIS computer sealed (a
/// session blob, a full-text upload carrying the live `requestId`). Every Mac-sealed message carries at
/// least one key outside this set (`status`, `title`, `sessionId`, `what`, `content`, …), so it is refused
/// even if it ever gained a `decision`. A new phone field is added here in the same release that teaches
/// the hold to read it; the phone already sends newer fields only to a plugin that advertises them.
pub const PHONE_ANSWER_KEYS: [&str; 8] = [
    "requestId",
    "decision",
    "message",
    "ts",
    "answers",
    "mode",
    "other",
    "notes",
];

/// Does this opened object carry only phone-answer keys?
pub fn has_only_phone_answer_keys(object: &JsonObject) -> bool {
    object
        .keys()
        .all(|k| PHONE_ANSWER_KEYS.contains(&k.as_str()))
}

/// Read the phone's opened answer plaintext: `Ok(None)` for JSON that is not an object (its `requestId`
/// reads as absent, so it can only be a mismatch).
///
/// # Errors
///
/// [`AnswerError::NotJson`] and [`AnswerError::Null`] where TypeScript threw; [`AnswerError::Foreign`] for
/// an object that is not a phone answer.
pub fn parse_phone_answer<'a>(
    text: &'a str,
    scratch: &'a mut Option<String>,
) -> Result<Option<PhoneAnswer<'a>>, AnswerError> {
    let mut probe = None;
    let value: Value =
        crate::base::json::from_json_text(text, &mut probe).ok_or(AnswerError::NotJson)?;
    match value {
        Value::Null => Err(AnswerError::Null),
        Value::Object(object) if !has_only_phone_answer_keys(&object) => Err(AnswerError::Foreign),
        Value::Object(_) => Ok(crate::base::json::from_object_text(text, scratch)),
        _ => Ok(None),
    }
}

/// What the hold must do with a matched answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Print this line (without its newline): the hold is over.
    Emitted(String),
    /// Print NOTHING and let the hold go: a known verb this tool cannot honour.
    Released,
    /// An UNRECOGNISED verb (a newer phone, an older plugin): keep waiting for one we understand.
    KeepPolling,
}

/// What the hook knows about the request it is answering.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub agent: Agent,
    pub tool_name: &'a str,
    pub tool_input: &'a JsonObject,
    /// Claude Code's `permission_suggestions`, as sent.
    pub suggestions: Option<&'a Value>,
}

#[derive(Serialize)]
struct Line<'a> {
    #[serde(rename = "continue", skip_serializing_if = "Option::is_none")]
    cont: Option<bool>,
    #[serde(rename = "hookSpecificOutput")]
    hso: Hso<'a>,
}

#[derive(Serialize)]
struct Hso<'a> {
    #[serde(rename = "hookEventName")]
    event: &'static str,
    decision: Decision<'a>,
}

/// The decision object; key order `behavior, message?, updatedInput?, updatedPermissions?`.
#[derive(Serialize)]
struct Decision<'a> {
    behavior: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
    #[serde(rename = "updatedInput", skip_serializing_if = "Option::is_none")]
    updated_input: Option<Spread<'a>>,
    #[serde(rename = "updatedPermissions", skip_serializing_if = "Option::is_none")]
    updated_permissions: Option<&'a [JsonObject]>,
}

/// `decisionLine`: the one envelope difference between the agents.
fn decision_line(agent: Agent, decision: Decision<'_>) -> Option<String> {
    to_js_json(&Line {
        cont: (agent == Agent::Codex).then_some(true),
        hso: Hso {
            event: "PermissionRequest",
            decision,
        },
    })
    .ok()
}

/// The tool input echoed as is (`updatedInput: toolInput`).
fn echo(tool_input: &JsonObject) -> Spread<'_> {
    Spread {
        base: tool_input,
        parts: Vec::new(),
    }
}

/// `allowLine`. `ExitPlanMode` (NOM-36): a bare allow is a no-op for the plan exit, so the ORIGINAL input is
/// echoed back; every other tool's allow stays byte-identical to the frozen line.
fn allow_line(r: &Request<'_>) -> Option<String> {
    decision_line(
        r.agent,
        Decision {
            behavior: "allow",
            message: None,
            updated_input: (r.tool_name == "ExitPlanMode").then(|| echo(r.tool_input)),
            updated_permissions: None,
        },
    )
}

/// `denyLine`: the trimmed message, first 500 UTF-16 units; absent/blank → the frozen line.
fn deny_line(agent: Agent, message: Option<&str>) -> Option<String> {
    let trimmed = message.map_or("", js_trim);
    let message = utf16_prefix(trimmed, DENY_MESSAGE_MAX);
    decision_line(
        agent,
        Decision {
            behavior: "deny",
            message: Some(if message.is_empty() {
                DENY_DEFAULT
            } else {
                &message
            }),
            updated_input: None,
            updated_permissions: None,
        },
    )
}

/// `allowWithPermissionsLine`: `behavior, updatedInput (ExitPlanMode only), updatedPermissions`.
fn allow_with_permissions_line(r: &Request<'_>, permissions: &[JsonObject]) -> Option<String> {
    decision_line(
        r.agent,
        Decision {
            behavior: "allow",
            message: None,
            updated_input: (r.tool_name == "ExitPlanMode").then(|| echo(r.tool_input)),
            updated_permissions: Some(permissions),
        },
    )
}

fn object(entries: &[(&str, Value)]) -> JsonObject {
    let mut obj = JsonObject::new();
    for (k, v) in entries {
        obj.insert((*k).to_owned(), v.clone());
    }
    obj
}

/// `allowAlwaysLine`: Claude Code's own suggestions narrowed and forced to the session (NOM-124); the
/// whole-tool session rule only when CC offered none at all; a plain allow when the filter removed every
/// one. Codex rejects `updatedPermissions` outright, so it gets the plain allow.
fn allow_always_line(r: &Request<'_>) -> Option<String> {
    if r.agent == Agent::Codex {
        return allow_line(r);
    }
    let offered = r
        .suggestions
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !offered {
        let rule = object(&[("toolName", Value::from(r.tool_name))]);
        let whole_tool = object(&[
            ("type", Value::from("addRules")),
            ("rules", Value::Array(vec![Value::Object(rule)])),
            ("behavior", Value::from("allow")),
            ("destination", Value::from("session")),
        ]);
        return allow_with_permissions_line(r, &[whole_tool]);
    }
    let scoped = session_scoped_suggestions(r.suggestions);
    if scoped.is_empty() {
        allow_line(r)
    } else {
        allow_with_permissions_line(r, &scoped)
    }
}

/// `allowModeLine`: allow and switch the SESSION's mode (CC's own "Yes, and auto-accept edits" shape);
/// an agent that cannot take `updatedPermissions` gets a plain allow.
fn allow_mode_line(r: &Request<'_>, mode: &str) -> Option<String> {
    if !r.agent.allows_mode_switch() {
        return allow_line(r);
    }
    let set_mode = object(&[
        ("type", Value::from("setMode")),
        ("mode", Value::from(mode)),
        ("destination", Value::from("session")),
    ]);
    allow_with_permissions_line(r, &[set_mode])
}

/// `isAnswerTool`: (name, agent) together, like the phone. `question` is the answer channel only for
/// OpenCode; a Claude or Codex MCP tool of that name must not have its Allow swallowed.
pub fn is_answer_tool(tool_name: &str, agent: Agent) -> bool {
    tool_name == "AskUserQuestion"
        || (agent == Agent::OpenCode && tool_name == OPENCODE_QUESTION_TOOL)
}

/// `{...toolInput.annotations, ...ours}`; ours: `{notes?, preview?}` in that order. `None` when we have none.
/// Only an object is merged (plan 5.6 D20: TypeScript would spread a string or an array as indexed entries).
fn merged_annotations(
    tool_input: &JsonObject,
    annotations: &[(&str, Option<&str>, Option<&str>)],
) -> Option<JsonObject> {
    (!annotations.is_empty()).then(|| {
        let mut merged = match tool_input.get("annotations") {
            Some(Value::Object(existing)) => existing.clone(),
            _ => JsonObject::new(),
        };
        for (text, note, preview) in annotations {
            let mut entry = JsonObject::new();
            if let Some(note) = note {
                entry.insert("notes".to_owned(), Value::from(*note));
            }
            if let Some(preview) = preview {
                entry.insert("preview".to_owned(), Value::from(*preview));
            }
            set_key(&mut merged, text, Value::Object(entry));
        }
        merged
    })
}

/// `answerLine`: allow plus the phone's answer injected through `updatedInput` (the original input echoed
/// VERBATIM, `answers` keyed by the ORIGINAL question text with the ORIGINAL label). Anything that cannot
/// become a REAL, COMPLETE answers map is `None` (released): never a bare allow, a guessed label or a
/// partial map.
fn answer_line(r: &Request<'_>, answer: &PhoneAnswer<'_>) -> Option<String> {
    if !is_answer_tool(r.tool_name, r.agent) {
        return None;
    }
    let answers = answer.answers.as_ref()?.as_array()?;
    let questions = usable_questions(r.tool_input);
    if questions.is_empty() {
        return None;
    }
    // Duplicate question TEXT: the map is keyed by text, so two such questions are unanswerable.
    let mut texts = std::collections::HashSet::new();
    if !questions.iter().all(|q| texts.insert(q.text)) {
        return None;
    }
    let other = extras_array(answer.other.as_ref(), questions.len())?;
    let notes = extras_array(answer.notes.as_ref(), questions.len())?;
    if !answer_extras_accepted(r.agent.answer_extras(), &other, &notes) {
        return None;
    }
    let mut map = JsonObject::new();
    // OpenCode takes typed text beside the picks, not joined into them: its picks are several labels, so a
    // typed answer with ", " in it could not be told apart from them again.
    let mut typed_apart = JsonObject::new();
    // Per question: (notes, preview) annotations, in question order.
    let mut annotations: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
    for (i, q) in questions.iter().enumerate() {
        let raw = js_trim(answers.get(i)?.as_str()?);
        let mut typed = other.get(i).copied().unwrap_or("");
        if r.agent == Agent::OpenCode && !typed.is_empty() {
            set_key(&mut typed_apart, q.text, Value::from(typed));
            typed = "";
        }
        let note = notes.get(i).copied().unwrap_or("");
        let mut annotation = (q.text, (!note.is_empty()).then_some(note), None);
        if raw.is_empty() {
            if typed.is_empty() && !typed_apart.contains_key(q.text) {
                return None;
            }
            set_key(&mut map, q.text, Value::from(typed));
        } else {
            // Bound the line by REFUSING, never by slicing (a cut could read as a different selection).
            if utf16_len(raw) > ANSWER_MAX {
                return None;
            }
            let resolved = resolve_answer(raw, &q.labels)?;
            // NOM-59: a single-select pick of one label echoes that option's ORIGINAL preview.
            let preview = if q.multi_select || !typed.is_empty() {
                ""
            } else {
                q.labels
                    .iter()
                    .position(|l| *l == resolved)
                    .and_then(|at| q.previews.get(at).copied())
                    .unwrap_or("")
            };
            if !preview.is_empty() {
                annotation.2 = Some(preview);
            }
            let value = if typed.is_empty() {
                resolved
            } else {
                format!("{resolved}, {typed}")
            };
            set_key(&mut map, q.text, Value::String(value));
        }
        if annotation.1.is_some() || annotation.2.is_some() {
            annotations.push(annotation);
        }
    }
    if map.len() != questions.len() {
        return None;
    }
    let merged = merged_annotations(r.tool_input, &annotations);
    let mut parts = vec![("answers", Part::Object(&map))];
    if !typed_apart.is_empty() {
        parts.push(("typed", Part::Object(&typed_apart)));
    }
    if let Some(merged) = &merged {
        parts.push(("annotations", Part::Object(merged)));
    }
    decision_line(
        r.agent,
        Decision {
            behavior: "allow",
            message: None,
            updated_input: Some(Spread {
                base: r.tool_input,
                parts,
            }),
            updated_permissions: None,
        },
    )
}

/// The modes the phone's `allow_mode` may carry (NOM-54); any other is an UNKNOWN verb, never guessed.
fn known_mode(mode: Option<&str>) -> Option<&str> {
    mode.filter(|m| matches!(*m, "acceptEdits" | "auto"))
}

/// `emitDecision`: what a matched phone answer means for this request.
pub fn decide(r: &Request<'_>, answer: &PhoneAnswer<'_>, tracer: &Tracer) -> Outcome {
    let question = is_answer_tool(r.tool_name, r.agent);
    let released = || {
        tracer.trace(&Trace::Release {
            reason: "bare-allow-on-question",
            tool_name: None,
            reads: None,
        });
        Outcome::Released
    };
    let emitted =
        |line: Option<String>, decision: &str, has_message: Option<bool>, mode: Option<&str>| {
            tracer.trace(&Trace::Emit {
                decision,
                has_message,
                mode,
            });
            // A line that cannot be serialised (never, for strings) prints nothing: fail open.
            line.map_or(Outcome::Released, Outcome::Emitted)
        };
    let unknown = || {
        tracer.trace(&Trace::AnswerUnknownDecision {});
        Outcome::KeepPolling
    };
    match answer.decision.get() {
        Some("allow") => {
            if question {
                return released();
            }
            emitted(allow_line(r), "allow", None, None)
        }
        Some("allow_always") => {
            if question {
                return released();
            }
            let decision = if r.agent == Agent::Codex {
                "allow_always_degraded_to_allow"
            } else {
                "allow_always"
            };
            emitted(allow_always_line(r), decision, None, None)
        }
        Some("allow_mode") => {
            let Some(mode) = known_mode(answer.mode.get()) else {
                return unknown();
            };
            if question {
                return released();
            }
            let decision = if r.agent.allows_mode_switch() {
                "allow_mode"
            } else {
                "allow_mode_degraded_to_allow"
            };
            emitted(allow_mode_line(r, mode), decision, None, Some(mode))
        }
        Some("deny") => {
            let has_message = answer.message.get().is_some_and(|m| !js_trim(m).is_empty());
            emitted(
                deny_line(r.agent, answer.message.get()),
                "deny",
                Some(has_message),
                None,
            )
        }
        Some("answer") => {
            if let Some(line) = answer_line(r, answer) {
                emitted(Some(line), "answer", None, None)
            } else {
                tracer.trace(&Trace::Release {
                    reason: "answer-unmappable",
                    tool_name: Some(r.tool_name),
                    reads: None,
                });
                Outcome::Released
            }
        }
        _ => unknown(),
    }
}

/// The deny a phone Stop sends (Antigravity's `stopRequested`): the same line as a phone deny.
pub fn stop_deny_line(agent: Agent, reason: Option<&str>) -> Option<String> {
    deny_line(agent, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::clock::Clock;
    use crate::base::fsx::testdir::TestDir;
    use crate::base::json::{from_object_text, parse_object};
    use crate::base::trace::TraceFile;

    fn tracer(dir: &TestDir) -> Tracer {
        Tracer::new(TraceFile::new(dir.path().join("t.log")), Clock::real())
    }

    fn run(
        agent: Agent,
        tool: &str,
        input: &str,
        suggestions: Option<&str>,
        answer: &str,
    ) -> Outcome {
        let dir = TestDir::new("emit");
        let tool_input = parse_object(input).unwrap();
        let suggestions: Option<Value> = suggestions.map(|s| serde_json::from_str(s).unwrap());
        let mut scratch = None;
        let answer: PhoneAnswer<'_> = from_object_text(answer, &mut scratch).unwrap();
        decide(
            &Request {
                agent,
                tool_name: tool,
                tool_input: &tool_input,
                suggestions: suggestions.as_ref(),
            },
            &answer,
            &tracer(&dir),
        )
    }

    fn line(o: Outcome) -> String {
        match o {
            Outcome::Emitted(l) => l,
            other => panic!("{other:?}"),
        }
    }

    /// D84: only the phone's own answer shape is ever decided. Every key iOS seals is accepted; a blob this
    /// computer seals (here given a `decision` it does not carry today) is refused whatever else it holds.
    #[test]
    fn only_a_phone_shaped_answer_is_an_answer() {
        let phone = [
            r#"{"requestId":"r","decision":"allow","ts":1}"#,
            r#"{"requestId":"r","decision":"deny","message":"no","ts":1}"#,
            r#"{"requestId":"r","decision":"allow_mode","ts":1,"mode":"auto"}"#,
            r#"{"requestId":"r","decision":"answer","ts":1,"answers":["a"],"other":[null],"notes":["n"]}"#,
            "{}",
        ];
        for text in phone {
            let mut scratch = None;
            assert!(
                matches!(parse_phone_answer(text, &mut scratch), Ok(Some(_))),
                "{text}"
            );
        }
        let mac_sealed = [
            // A full-text upload (hold/run.rs FullTextSealed) carries the live hold's requestId.
            r#"{"sessionId":"s","what":"permission-detail","requestId":"r","content":"x","complete":true,"decision":"allow"}"#,
            // A session or attention blob.
            r#"{"status":"waiting","title":"t","machine":"m","label":"l","requestId":"r","decision":"allow","ts":1}"#,
            // One stray key is enough.
            r#"{"requestId":"r","decision":"allow","ts":1,"what":"plan"}"#,
            r#"{"requestId":"r","decision":"allow","status":"answered"}"#,
        ];
        for text in mac_sealed {
            let mut scratch = None;
            assert!(
                matches!(
                    parse_phone_answer(text, &mut scratch),
                    Err(AnswerError::Foreign)
                ),
                "{text}"
            );
        }
        let mut scratch = None;
        assert!(matches!(
            parse_phone_answer("null", &mut scratch),
            Err(AnswerError::Null)
        ));
        let mut scratch = None;
        assert!(matches!(parse_phone_answer("[1]", &mut scratch), Ok(None)));
    }

    #[test]
    fn frozen_lines() {
        let bash = r#"{"command":"rm -rf build"}"#;
        assert_eq!(
            line(run(
                Agent::Claude,
                "Bash",
                bash,
                None,
                r#"{"decision":"allow"}"#
            )),
            r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#
        );
        assert_eq!(
            line(run(
                Agent::Codex,
                "Bash",
                bash,
                None,
                r#"{"decision":"deny","message":"   "}"#
            )),
            r#"{"continue":true,"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"Denied from phone"}}}"#
        );
        assert_eq!(
            line(run(
                Agent::Claude,
                "ExitPlanMode",
                r#"{"plan":"p","n":1.5}"#,
                None,
                r#"{"decision":"allow_always"}"#
            )),
            r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow","updatedInput":{"plan":"p","n":1.5},"updatedPermissions":[{"type":"addRules","rules":[{"toolName":"ExitPlanMode"}],"behavior":"allow","destination":"session"}]}}}"#
        );
        assert_eq!(
            run(
                Agent::Claude,
                "Bash",
                bash,
                None,
                r#"{"decision":"allow_mode","mode":"yolo"}"#
            ),
            Outcome::KeepPolling
        );
        assert_eq!(
            run(
                Agent::Claude,
                "Bash",
                bash,
                None,
                r#"{"decision":"future"}"#
            ),
            Outcome::KeepPolling
        );
    }

    #[test]
    fn opencode_keeps_typed_text_apart_from_the_picks() {
        let input = r#"{"questions":[{"question":"Which?","multiSelect":true,"options":[{"label":"Red"},{"label":"Blue"}]},{"question":"Why?","options":[{"label":"C"}]}]}"#;
        let line = line(run(
            Agent::OpenCode,
            "question",
            input,
            None,
            r#"{"decision":"answer","answers":["Red",""],"other":["Blue, but darker","because, so"]}"#,
        ));
        assert!(
            line.contains(r#""answers":{"Which?":"Red","Why?":""},"typed":{"Which?":"Blue, but darker","Why?":"because, so"}"#),
            "{line}"
        );
    }

    #[test]
    fn answers_echo_the_input_with_original_labels() {
        let input = r#"{"questions":[{"question":"Which?","multiSelect":false,"options":[{"label":"A","preview":"PV"},{"label":"B"}]},{"question":"More?","options":[{"label":"C"}]}],"annotations":{"x":1}}"#;
        assert_eq!(
            line(run(
                Agent::Claude,
                "AskUserQuestion",
                input,
                None,
                r#"{"decision":"answer","answers":["A",""],"other":[null,"typed"],"notes":[null,"n"]}"#
            )),
            r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow","updatedInput":{"questions":[{"question":"Which?","multiSelect":false,"options":[{"label":"A","preview":"PV"},{"label":"B"}]},{"question":"More?","options":[{"label":"C"}]}],"annotations":{"x":1,"Which?":{"preview":"PV"},"More?":{"notes":"n"}},"answers":{"Which?":"A","More?":"typed"}}}}}"#
        );
        assert_eq!(
            run(
                Agent::Claude,
                "AskUserQuestion",
                input,
                None,
                r#"{"decision":"allow"}"#
            ),
            Outcome::Released
        );
        assert_eq!(
            run(
                Agent::Codex,
                "AskUserQuestion",
                input,
                None,
                r#"{"decision":"answer","answers":["A","C"],"notes":["n",null]}"#
            ),
            Outcome::Released
        );
        // A Claude MCP tool named `question` is not the answer channel: its Allow is honoured.
        assert!(matches!(
            run(
                Agent::Claude,
                "question",
                "{}",
                None,
                r#"{"decision":"allow"}"#
            ),
            Outcome::Emitted(_)
        ));
    }

    /// `spec/vectors/ledger-decision-line.json`: `emitDecision` per (agent, tool, toolInput, answer), the
    /// shown questions of a set with an option-less middle question, and `answerExtrasAccepted`.
    #[test]
    fn ledger_decision_line_vectors() {
        use crate::agents::AnswerExtras;
        use crate::crypto::vectors::{rows, str_at};
        use crate::hold::questions::{Caps, answer_extras_accepted, build_permission_questions};
        fn strs(v: &Value) -> Vec<&str> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect()
        }
        for r in rows("ledger-decision-line.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            if i.get("cap").is_some() {
                let cap = match &i["cap"] {
                    Value::Bool(true) => AnswerExtras::All,
                    Value::String(s) if s == "other" => AnswerExtras::OtherOnly,
                    _ => AnswerExtras::None,
                };
                assert_eq!(
                    Value::Bool(answer_extras_accepted(
                        cap,
                        &strs(&i["other"]),
                        &strs(&i["notes"])
                    )),
                    r["expected"],
                    "{name}"
                );
                continue;
            }
            let ti = parse_object(&i["toolInput"].to_string()).unwrap();
            if i.get("answer").is_none() {
                assert_eq!(
                    crate::base::json::to_js_json(&build_permission_questions(&ti, Caps::Wire))
                        .unwrap(),
                    r["expected"].to_string(),
                    "{name}"
                );
                continue;
            }
            let agent = Agent::parse(str_at(&r, "/input/agent")).unwrap();
            let outcome = run(
                agent,
                str_at(&r, "/input/toolName"),
                &i["toolInput"].to_string(),
                None,
                &i["answer"].to_string(),
            );
            let (kind, lines) = match outcome {
                Outcome::Emitted(l) => ("emitted", vec![l]),
                Outcome::Released => ("released", vec![]),
                Outcome::KeepPolling => ("keep-polling", vec![]),
            };
            assert_eq!(kind, str_at(&r, "/expected/outcome"), "{name}");
            assert_eq!(lines, strs(&r["expected"]["lines"]), "{name}");
        }
    }
}
