//! Muse Code without a running Muse: the state mapping, the cards, and the phone's answer in Muse's terms. Every
//! payload is invented; the shapes are Muse 1.5.5's.

use serde_json::{Value, json};

use super::approval::{card as fallback_card, decision};
use super::ask::{Held, Said, answers, approval_card, choices, question_card, said};
use super::hook::{MuseEvent, MuseInput, event_kind, owner_pid, plan};
use super::msp::{Approval, UserInput, command_id};
use crate::agents::owner::Ancestor;
use crate::base::clock::UnixMillis;
use crate::base::json::JsonObject;
use crate::base::procs::Pid;
use crate::session::record::Record;
use crate::wire::blob::Status;
use crate::wire::envelope::Op;

const NOW: UnixMillis = UnixMillis(1_800_000_100_000);

/// What `payload` does to `record`: `(op, status, turnStartedAt is now, turn)`.
fn planned(payload: &Value, record: Option<&Value>) -> Option<(Op, Status, bool, Option<String>)> {
    let text = payload.to_string();
    let mut scratch = None;
    let input = MuseInput::parse(&text, &mut scratch)?;
    let record = record.and_then(|r| Record::parse(&r.to_string()));
    let p = plan(event_kind(&input)?, &input, record.as_ref(), NOW)?;
    Some((
        p.plan.op,
        p.plan.status,
        p.turn_started_at == Some(NOW.to_seconds()),
        p.turn.map(str::to_owned),
    ))
}

fn event(name: &str, turn: &str) -> Value {
    json!({ "hook_event_name": name, "session_id": "s1", "turn_id": turn })
}

fn working(turn: &str) -> Value {
    json!({ "agent": "muse", "op": "update", "lastEvent": "working", "sentDone": false, "turnId": turn,
            "turnStartedAt": 1_800_000_000, "ts": NOW.0 - 20_000 })
}

fn done(turn: &str) -> Value {
    let mut r = working(turn);
    r["op"] = "done".into();
    r["lastEvent"] = "done".into();
    r["sentDone"] = true.into();
    r
}

#[test]
fn each_hook_event_and_the_row() {
    let row = working("t1");
    let t1 = Some("t1".to_owned());
    // Only a prompt makes a row, and a subagent's prompt is not one.
    assert_eq!(
        planned(&event("UserPromptSubmit", "t1"), None),
        Some((Op::Start, Status::Working, true, t1.clone()))
    );
    let mut child = event("UserPromptSubmit", "c1");
    child["agent_id"] = "a1".into();
    assert_eq!(planned(&child, None), None);
    assert_eq!(planned(&child, Some(&row)), None);
    for name in [
        "PostToolUse",
        "Notification",
        "Stop",
        "SessionEnd",
        "PreToolUse",
        "New",
    ] {
        assert_eq!(planned(&event(name, "t1"), None), None, "{name}");
    }
    // A message into the running turn keeps its clock; a new turn starts one.
    let again = planned(&event("UserPromptSubmit", "t1"), Some(&row));
    assert_eq!(
        again,
        Some((Op::Update, Status::Working, false, t1.clone()))
    );
    let next = planned(&event("UserPromptSubmit", "t2"), Some(&row));
    assert_eq!(
        next,
        Some((Op::Update, Status::Working, true, Some("t2".to_owned())))
    );
    for name in ["Stop", "StopFailure", "Interrupt"] {
        let got = planned(&event(name, "t1"), Some(&row));
        assert_eq!(
            got,
            Some((Op::Done, Status::Done, false, t1.clone())),
            "{name}"
        );
    }
    let end = planned(&event("SessionEnd", ""), Some(&row));
    assert_eq!(end, Some((Op::End, Status::Done, false, t1.clone())));
    // A question of a subagent's turn is still a person being waited for.
    let asks = planned(&event("Notification", "c1"), Some(&row));
    assert_eq!(asks, Some((Op::Update, Status::NeedsAttention, false, t1)));
}

/// After Stop, Muse runs its goal reminder as a turn of its own in the same session: tools, then a Stop.
#[test]
fn the_goal_reminder_never_wakes_a_finished_row() {
    let row = done("t1");
    for name in ["PostToolUse", "Stop", "Interrupt"] {
        assert_eq!(
            planned(&event(name, "reminder"), Some(&row)),
            None,
            "{name}"
        );
    }
    assert_eq!(planned(&event("PostToolUse", ""), Some(&row)), None);
    // Nor may its Stop end the next real turn.
    assert_eq!(
        planned(&event("Stop", "reminder"), Some(&working("t2"))),
        None
    );
    assert_eq!(
        planned(&event("PostToolUse", "reminder"), Some(&working("t2"))),
        None
    );
    // A subagent's late tool leaves a finished row alone; the same turn going on does not.
    let mut child = event("PostToolUse", "c1");
    child["agent_id"] = "a1".into();
    assert_eq!(planned(&child, Some(&row)), None);
    assert!(planned(&child, Some(&working("t2"))).is_some());
    assert!(planned(&event("PostToolUse", "t1"), Some(&row)).is_some());
    child["hook_event_name"] = "Stop".into();
    assert_eq!(planned(&child, Some(&working("t2"))), None);
}

#[test]
fn keep_alives_are_rare_but_an_answer_shows_at_once() {
    let mut row = working("t1");
    row["ts"] = (NOW.0 - 1000).into();
    assert_eq!(planned(&event("PostToolUse", "t1"), Some(&row)), None);
    row["lastEvent"] = "needsAttention".into();
    assert!(planned(&event("PostToolUse", "t1"), Some(&row)).is_some());
}

/// A session id becomes a file name and an argument of `muse`.
#[test]
fn hostile_payloads_name_no_session() {
    for id in ["../x", "--yolo", "", "a/b", "a b"] {
        let text = json!({ "hook_event_name": "Stop", "session_id": id }).to_string();
        let mut scratch = None;
        assert!(
            MuseInput::parse(&text, &mut scratch)
                .unwrap()
                .session()
                .is_none(),
            "{id}"
        );
    }
    let mut scratch = None;
    assert!(MuseInput::parse("[1]", &mut scratch).is_none());
}

#[test]
fn the_owner_is_the_terminals_muse_not_its_host() {
    let chain = |commands: &[&str]| -> Vec<Ancestor> {
        commands
            .iter()
            .zip(10..)
            .map(|(c, pid)| Ancestor {
                pid: Pid(pid),
                command: Some((*c).to_owned()),
            })
            .collect()
    };
    let owner = |commands: &[&str]| owner_pid(&chain(commands)).map(|p| p.0);
    let host = "/Users/x/.local/share/muse/muse-bin-1.5.5 serve --session s1";
    assert_eq!(
        owner(&["/bin/sh -c x", host, "muse --model m", "-zsh"]),
        Some(12)
    );
    assert_eq!(owner(&["/bin/sh -c x", host, "/sbin/launchd"]), Some(11));
    assert_eq!(owner(&["/bin/sh -c x", "/opt/bin/muse", "-zsh"]), Some(11));
    assert_eq!(owner(&["/bin/sh -c x", "/opt/bin/musescore", "-zsh"]), None);
}

// ---- cards and answers --------------------------------------------------------------------------------

fn shell(command: &str) -> Value {
    json!({
        "approvalId": "ap1",
        "currentRequirementId": { "approvalId": "ap1", "sourceIndex": 0 },
        "rawArgs": json!({ "command": command, "description": "why" }).to_string(),
        "availableChoices": [
            { "choiceId": "allow_once", "decision": "approved", "scope": "once" },
            { "choiceId": "allow_local_prefix", "decision": "approvedPolicyAmendment", "scope": "localPersistent" },
            { "choiceId": "abort", "decision": "abort", "scope": "once", "acceptsFeedback": true },
        ],
        "subject": { "kind": "shell", "command": command, "stages": [
            { "requirementId": { "approvalId": "ap1", "sourceIndex": 0 }, "argv": ["git", "push"],
              "suggestedPrefix": { "argvPrefix": ["git", "push"] } },
            { "requirementId": { "approvalId": "ap1", "sourceIndex": 1 }, "argv": ["make", "x"] },
        ] },
    })
}

fn approval(v: Value) -> Approval {
    serde_json::from_value(v).unwrap()
}

#[test]
fn an_approval_is_offered_only_with_muses_own_choices() {
    let a = approval(shell("git push && make x"));
    let offered = choices(&a).unwrap();
    assert_eq!(offered.allow, "allow_once");
    assert_eq!(
        (offered.deny.as_str(), offered.deny_takes_note),
        ("abort", true)
    );
    let card = approval_card(&a, &offered).unwrap();
    assert_eq!(card.tool_name, "Bash");
    assert_eq!(
        Value::from(card.tool_input),
        json!({ "command": "git push && make x", "description": "why" })
    );
    assert_eq!(card.project_grant.as_deref(), Some("cmd:git push"));

    // The second part says which one it is, and has no rule to save.
    let mut second = shell("git push && make x");
    second["currentRequirementId"]["sourceIndex"] = 1.into();
    let a = approval(second);
    let card = approval_card(&a, &choices(&a).unwrap()).unwrap();
    assert_eq!(
        card.tool_input.get("description"),
        Some(&json!("Part 2 of 2: make x"))
    );
    assert_eq!(card.project_grant, None);

    // No plain yes, or no plain no: not the phone's to answer.
    for left in [vec![1, 2], vec![0, 1]] {
        let mut v = shell("ls");
        let all = v["availableChoices"].clone();
        v["availableChoices"] = left.iter().map(|i| all[*i].clone()).collect();
        assert!(choices(&approval(v)).is_none());
    }
}

#[test]
fn every_known_kind_has_a_card_and_an_unknown_one_has_none() {
    let of = |subject: Value| {
        let mut v = shell("x");
        v["subject"] = subject;
        let a = approval(v);
        approval_card(&a, &choices(&a).unwrap()).map(|c| (c.tool_name, c.detail))
    };
    let card = |t: &str, d: &str| Some((t.to_owned(), Some(d.to_owned())));
    assert_eq!(
        of(json!({ "kind": "fileAccess", "access": "write", "path": "/w/a" })),
        card("Edit", "/w/a")
    );
    assert_eq!(
        of(json!({ "kind": "fileAccess", "access": "read", "path": "/w/a" })),
        card("Read", "/w/a")
    );
    assert_eq!(
        of(json!({ "kind": "network", "host": "example.com", "port": 443, "protocol": "https" })),
        card("Network", "example.com:443 (https)")
    );
    assert_eq!(
        of(json!({ "kind": "unixSocket", "path": "/tmp/s" })),
        card("Socket", "/tmp/s")
    );
    assert_eq!(
        of(json!({ "kind": "process", "access": "signal", "target": "42" })),
        card("Process", "signal 42")
    );
    assert!(of(json!({ "kind": "tool", "toolName": "mcp_x" })).is_some());
    for none in [
        json!({ "kind": "computerUseTakeover" }),
        json!({ "kind": "later" }),
        json!({ "kind": "fileAccess", "access": "chmod", "path": "/w/a" }),
        json!({ "kind": "shell" }),
    ] {
        assert_eq!(of(none.clone()), None, "{none}");
    }
}

fn asked() -> UserInput {
    serde_json::from_value(json!({
        "userInputId": "q1",
        "questions": [
            { "id": "a", "header": "DB", "question": "Which?", "selection": { "mode": "single" },
              "options": [{ "label": "SQLite", "description": "file" }, { "label": "Postgres" }] },
            { "id": "b", "question": "Extras?", "selection": { "mode": "multiple" },
              "options": [{ "label": "Logs" }, { "label": "Logs, rotated" }, { "label": "Tests" }] },
        ],
    }))
    .unwrap()
}

fn answered(a: &str, b: &str) -> Option<Value> {
    let input = json!({ "answers": { "Which?": a, "Extras?": b },
                        "annotations": { "Which?": { "notes": "small" } } });
    let input: JsonObject = serde_json::from_value(input).unwrap();
    answers(&asked(), &input).map(|v| serde_json::to_value(v).unwrap())
}

#[test]
fn a_question_and_its_answers_in_muses_terms() {
    let card = question_card(&asked()).unwrap();
    assert_eq!(card.tool_name, "AskUserQuestion");
    assert_eq!(card.tool_input["questions"][1]["multiSelect"], json!(true));
    assert_eq!(
        answered("Postgres", "Logs, rotated, Tests"),
        Some(json!([
            { "questionId": "a", "selectedLabel": "Postgres", "note": "small" },
            { "questionId": "b", "selectedLabels": ["Logs, rotated", "Tests"] },
        ]))
    );
    // Own words, alone and after picks.
    assert_eq!(
        answered("DuckDB", "Logs, and metrics"),
        Some(json!([
            { "questionId": "a", "freeText": "DuckDB", "note": "small" },
            { "questionId": "b", "selectedLabels": ["Logs"], "freeText": "and metrics" },
        ]))
    );
    // Never a partial answer: one missing, empty or over Muse's limit stops all of it.
    assert_eq!(answered("", "Logs"), None);
    assert_eq!(answered(&"x".repeat(501), "Logs"), None);
    let only_one: JsonObject =
        serde_json::from_value(json!({ "answers": { "Which?": "SQLite" } })).unwrap();
    assert!(answers(&asked(), &only_one).is_none());
    // Two questions with the same text could be answered the wrong way round.
    let mut twins = asked();
    twins.questions[1].question = "Which?".to_owned();
    assert!(question_card(&twins).is_none());
}

#[test]
fn what_the_phone_said() {
    let line = |d: Value| json!({ "hookSpecificOutput": { "decision": d } }).to_string();
    assert_eq!(
        said(&line(json!({ "behavior": "allow" }))),
        Some(Said::Allow)
    );
    assert_eq!(
        said(&line(
            json!({ "behavior": "allow", "updatedPermissions": [{}] })
        )),
        Some(Said::Always)
    );
    assert_eq!(
        said(&line(
            json!({ "behavior": "deny", "message": "Denied from phone" })
        )),
        Some(Said::Deny(None))
    );
    assert_eq!(
        said(&line(json!({ "behavior": "deny", "message": "use rg" }))),
        Some(Said::Deny(Some("use rg".to_owned())))
    );
    assert_eq!(said(&line(json!({ "behavior": "maybe" }))), None);
    assert_eq!(said("nonsense"), None);
}

/// The fallback's line for Muse, and nothing at all unless the phone really said yes or no.
#[test]
fn the_fallback_says_yes_no_or_nothing() {
    assert_eq!(
        decision(&Held::Said(Said::Allow)),
        r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#
    );
    assert_eq!(
        decision(&Held::Said(Said::Deny(Some("no".to_owned())))),
        r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"no"}}}"#
    );
    for held in [
        Held::Gone,
        Held::NotAsked,
        Held::NoAnswer,
        Held::Said(Said::Answers(JsonObject::new())),
    ] {
        assert_eq!(decision(&held), "", "{held:?}");
    }
    let input = |v: Value| serde_json::from_value::<JsonObject>(v).unwrap();
    let c = fallback_card("bash", input(json!({ "command": "ls" })));
    assert_eq!((c.tool_name.as_str(), c.detail), ("Bash", None));
    let c = fallback_card(
        "write_file",
        input(json!({ "file_path": "/w/a", "content": "secret" })),
    );
    assert_eq!(
        (c.tool_name.as_str(), c.detail.as_deref()),
        ("write_file", Some("/w/a"))
    );
}

#[test]
fn command_ids_are_v7_uuids_of_their_time() {
    let id = command_id(0x0123_4567_89ab).unwrap();
    assert!(id.starts_with("01234567-89ab-7"), "{id}");
    assert_eq!(id.len(), 36);
    assert!(matches!(id.as_bytes()[19], b'8'..=b'b'), "{id}");
    assert_ne!(Some(id), command_id(0x0123_4567_89ab));
}

#[test]
fn the_fallback_event_is_not_a_state() {
    let text = event("PermissionRequest", "t1").to_string();
    let mut scratch = None;
    assert_eq!(
        event_kind(&MuseInput::parse(&text, &mut scratch).unwrap()),
        None
    );
    assert_ne!(MuseEvent::Stop, MuseEvent::Failed);
}
