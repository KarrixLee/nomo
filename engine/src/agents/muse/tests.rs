//! Muse Code without a running Muse: the state mapping, the cards, and the phone's answer in Muse's terms. Every
//! payload is invented; the shapes are Muse 1.5.5's.

use serde_json::{Value, json};

use super::approval::decision;
use super::ask::{Held, Said, said};
use super::card::{Card, approval_card, call_card, choices, covered};
use super::hook::{MuseEvent, MuseInput, event_kind, later_turn, owner_pid, plan};
use super::msp::{Approval, UserInput, command_id};
use super::question::{answers, question_card};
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

// Turn ids as Muse makes them (v7 UUIDs): the time first.
const T1: &str = "01a2d3a1-7991-7672-906d-1a39106e9b37";
const T2: &str = "01a2d3a1-80f6-79a0-ba9e-3b93fd11ea2a";
const T3: &str = "01a2d3a1-90f6-7000-8000-000000000000";

/// A goal goes on by itself after a Stop: a later turn nobody typed works, and ends, like any other.
#[test]
fn a_goals_own_turn_opens_with_its_first_tool_and_ends_with_its_stop() {
    for (a, b, want) in [
        (T2, T1, true),
        (T1, T2, false),
        (T1, T1, false),
        ("t2", "t1", false),
        (T2, "t1", false),
        (&T2.to_uppercase(), T1, false),
        (&T2.replace("-79", "-49"), T1, false),
    ] {
        assert_eq!(later_turn(a, b), want, "{a} after {b}");
    }
    let t2 = Some(T2.to_owned());
    for (name, row) in [
        ("PostToolUse", done(T1)),
        ("PostToolUseFailure", done(T1)),
        ("PostToolUse", working(T1)),
    ] {
        let opened = planned(&event(name, T2), Some(&row));
        assert_eq!(
            opened,
            Some((Op::Update, Status::Working, true, t2.clone())),
            "{name}"
        );
    }
    for name in ["Stop", "Interrupt", "StopFailure"] {
        let ends = Some((Op::Done, Status::Done, false, t2.clone()));
        assert_eq!(
            planned(&event(name, T2), Some(&working(T2))),
            ends,
            "{name}"
        );
        // Its tools were never seen: the later turn is over all the same.
        assert_eq!(
            planned(&event(name, T2), Some(&working(T1))),
            ends,
            "{name}"
        );
        // Late, from the turn before: this one goes on.
        assert_eq!(
            planned(&event(name, T1), Some(&working(T2))),
            None,
            "{name}"
        );
        assert_eq!(planned(&event(name, T2), Some(&done(T1))), None, "{name}");
    }
    for row in [working(T2), done(T2)] {
        assert_eq!(planned(&event("PostToolUse", T1), Some(&row)), None);
    }
}

/// Between a goal's turns Muse asks itself whether to go on: a later turn id, no `agent_id`, one tool.
#[test]
fn the_goal_reminder_changes_nothing() {
    for name in ["PostToolUse", "PostToolUseFailure", "Stop"] {
        let mut reminder = event(name, T3);
        reminder["tool_name"] = "submit_reminder_decision".into();
        for row in [done(T1), working(T2)] {
            assert_eq!(planned(&reminder, Some(&row)), None, "{name}");
        }
    }
}

#[test]
fn a_subagent_or_a_turn_nobody_can_place_leaves_the_row_alone() {
    let row = done("t1");
    for name in ["PostToolUse", "Stop", "Interrupt"] {
        assert_eq!(planned(&event(name, "other"), Some(&row)), None, "{name}");
        assert_eq!(
            planned(&event(name, "other"), Some(&working("t2"))),
            None,
            "{name}"
        );
    }
    assert_eq!(planned(&event("PostToolUse", ""), Some(&row)), None);
    // A subagent's late tool leaves a finished row alone, later turn or not; the same turn going on does not.
    let mut child = event("PostToolUse", T3);
    child["agent_id"] = "a1".into();
    assert_eq!(planned(&child, Some(&row)), None);
    assert_eq!(planned(&child, Some(&done(T1))), None);
    assert!(planned(&child, Some(&working("t2"))).is_some());
    assert!(planned(&event("PostToolUse", "t1"), Some(&row)).is_some());
    child["hook_event_name"] = "Stop".into();
    assert_eq!(planned(&child, Some(&working("t2"))), None);
    assert_eq!(planned(&child, Some(&working(T1))), None);
}

/// A subagent asks after the turn's Stop: once its request is over the row is finished again.
#[test]
fn a_request_after_stop_gives_the_finished_row_back() {
    let mut row = working(T1);
    row["lastEvent"] = "needsAttention".into();
    row["museAfterDone"] = true.into();
    let mut child = event("PostToolUse", T2);
    child["agent_id"] = "a1".into();
    assert_eq!(
        planned(&child, Some(&row)),
        Some((Op::Done, Status::Done, false, Some(T1.to_owned())))
    );
    // Its own word for it, also when the hold left the record "done": the phone still shows the card.
    for mut left in [row.clone(), done(T1)] {
        left["museAfterDone"] = true.into();
        assert_eq!(
            planned(&event("Stop", T1), Some(&left)),
            Some((Op::Done, Status::Done, false, Some(T1.to_owned())))
        );
    }
    // The next real turn works, whoever opens it.
    for name in ["UserPromptSubmit", "PostToolUse"] {
        let next = planned(&event(name, T2), Some(&row));
        assert_eq!(
            next,
            Some((Op::Update, Status::Working, true, Some(T2.to_owned()))),
            "{name}"
        );
    }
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
    let card = approval_card(&a, &offered, "/w").unwrap();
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
    let card = approval_card(&a, &choices(&a).unwrap(), "/w").unwrap();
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
        approval_card(&a, &choices(&a).unwrap(), "/w").map(|c| (c.tool_name, c.detail))
    };
    // Whatever it is about, the call behind it is on the card in full.
    let args = "{\n  \"command\": \"x\",\n  \"description\": \"why\"\n}";
    let card = |t: &str, d: &str| Some((t.to_owned(), Some(format!("{d}\n\n{args}"))));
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
    assert_eq!(
        of(json!({ "kind": "tool", "toolName": "mcp_x" })),
        Some(("mcp_x".to_owned(), Some(args.to_owned())))
    );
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
}

fn call(tool: &str, args: Value) -> Card {
    let args: JsonObject = serde_json::from_value(args).unwrap();
    call_card(tool, &args, "/nowhere/w")
}

/// A card names the real tool, and has all of the request: nothing is cut here, the shared fit counts.
#[test]
fn a_calls_card_hides_nothing() {
    let long = "x".repeat(30_000);
    let c = call(
        "bash",
        json!({ "command": long, "description": "why", "yield_time_ms": 5 }),
    );
    assert_eq!(c.tool_name, "Bash");
    assert_eq!(c.detail.as_deref(), Some(long.as_str()));
    let c = call("powershell", json!({ "command": "ls", "workdir": "/etc" }));
    assert_eq!(
        (c.tool_name.as_str(), c.detail.as_deref()),
        ("PowerShell", Some("workdir: /etc\n\nls"))
    );
    // A long argument stands after the command, whole.
    let c = call("shell", json!({ "command": "ls", "stdin": long }));
    assert_eq!(c.detail, Some(format!("ls\n\nstdin: {long}")));

    // `command` in another tool is not a shell command.
    let c = call(
        "mcp__db__run",
        json!({ "command": "drop all", "path": "/w/a", "force": true }),
    );
    assert_eq!(c.tool_name, "mcp__db__run");
    let all = c.detail.unwrap();
    for part in ["drop all", "/w/a", "\"force\": true"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    assert!(c.tool_input.is_empty());
    // A name that would be drawn as Claude Code's own card says that it is a tool.
    assert_eq!(
        call("ExitPlanMode", json!({})).tool_name,
        "ExitPlanMode (tool)"
    );
    assert!(call(&"n".repeat(200), json!({})).tool_name.ends_with('…'));
}

#[test]
fn file_tools_show_the_change_they_make() {
    let c = call(
        "write_file",
        json!({ "path": "a.txt", "content": "one\ntwo", "description": "why" }),
    );
    assert_eq!(c.tool_name, "Write");
    assert_eq!(c.tool_input["file_path"], "/nowhere/w/a.txt");
    assert_eq!(
        c.detail.as_deref(),
        Some("description: why\n\n*** Add File: /nowhere/w/a.txt\n+one\n+two")
    );
    let c = call(
        "edit_file",
        json!({ "path": "/w/a", "find": "old", "replace": "new", "replace_all": true }),
    );
    assert_eq!(c.tool_name, "Edit");
    assert_eq!(
        c.detail.as_deref(),
        Some("replace_all: true\n\n*** Update File: /w/a\n@@\n-old\n+new")
    );
    let c = call(
        "edit_file",
        json!({ "path": "/w/a", "edits": [{ "find": "a", "replace": "b" }] }),
    );
    assert_eq!(
        (c.tool_name.as_str(), c.detail.unwrap().contains("+b")),
        ("MultiEdit", true)
    );
    let patch = "*** Begin Patch\n*** Update File: /w/a\n@@\n-a\n+b\n*** End Patch";
    let c = call("apply_patch", json!({ "path": "/w/a", "patch": patch }));
    assert_eq!(c.tool_name, "apply_patch");
    assert!(c.detail.unwrap().starts_with("path: /w/a\n\n*** "));

    // A shape this build does not know is no change it could draw: every argument, under the real name.
    for args in [
        json!({ "path": "/w/a", "content": 7 }),
        json!({ "path": "/w/a", "find": "a", "replace": "b" }),
        json!({ "path": "/w/a\u{202e}", "content": "x" }),
        json!({ "content": "x" }),
    ] {
        let c = call("write_file", args.clone());
        assert_eq!(c.tool_name, "write_file", "{args}");
        assert!(c.tool_input.is_empty());
    }
    for args in [
        json!({ "path": "/w/a", "find": "a" }),
        json!({ "path": "/w/a", "find": "a", "search": "b", "replace": "c" }),
        json!({ "path": "/w/a", "edits": [{ "find": "a", "replace": "b" }, { "find": "c" }] }),
    ] {
        assert_eq!(
            call("edit_file", args.clone()).tool_name,
            "edit_file",
            "{args}"
        );
    }
}

fn card_of(v: Value) -> Card {
    let a = approval(v);
    approval_card(&a, &choices(&a).unwrap(), "/w").unwrap()
}

/// What Muse says about a request stands before the command, a line each, and as plain text.
#[test]
fn muses_own_facts_are_on_the_card() {
    let mut v = shell("git push");
    v["protectedWrite"] = true.into();
    v["judgeEscalated"] = true.into();
    v["reviewerReason"] = "it\npushes".into();
    v["subagentOrigin"] = json!({ "subagentId": "tester", "childRunId": "r" });
    v["rawArgs"] = json!({ "command": "git push", "description": "why", "workdir": "/etc" })
        .to_string()
        .into();
    let card = card_of(v.clone());
    assert_eq!(
        card.detail.as_deref(),
        Some(
            "Protected: this changes a file Muse guards\nMuse's reviewer: it⟨U+000A⟩pushes\n\
             Asked by a subagent: tester\nworkdir: /etc\n\ngit push"
        )
    );
    assert_eq!(card.tool_input["command"], "git push");
    // Arguments that name another command than the one asked about.
    v["rawArgs"] = json!({ "command": "git push --force" }).to_string().into();
    let other = card_of(v.clone()).detail.unwrap();
    assert!(
        other.contains("command in the arguments: git push --force"),
        "{other}"
    );
    v["rawArgs"] = "not json".into();
    assert!(
        card_of(v.clone())
            .detail
            .unwrap()
            .contains("arguments: not json")
    );

    v["toolName"] = "write_file".into();
    v["rawArgs"] = json!({ "path": "a", "content": "hi" }).to_string().into();
    v["subject"] = json!({ "kind": "fileAccess", "access": "write", "path": "a", "workspaceRoot": "/nowhere/p",
                           "origin": { "kind": "url", "url": "https://example.com" } });
    let card = card_of(v);
    assert_eq!(card.tool_name, "Write");
    let detail = card.detail.unwrap();
    assert!(
        detail.contains(
            "Comes from: https://example.com\nFile: a\n\n*** Add File: /nowhere/p/a\n+hi"
        ),
        "{detail}"
    );
}

fn three(at: u64) -> Value {
    let mut v = shell("a && b && c");
    let stage = |i: u64, word: &str| json!({ "requirementId": { "approvalId": "ap1", "sourceIndex": i }, "argv": [word] });
    v["subject"]["stages"] = json!([stage(0, "a"), stage(1, "b"), stage(2, "c")]);
    v["currentRequirementId"]["sourceIndex"] = at.into();
    v
}

/// A later part's headline names every part its Allow answers, and the Allow answers no other.
#[test]
fn a_later_parts_card_says_what_it_covers() {
    let headline = |v: &Value| card_of(v.clone()).tool_input.get("description").cloned();
    let parts = |v: &Value| -> Vec<u64> {
        let a = approval(v.clone());
        covered(&a).iter().map(|r| r.source_index).collect()
    };
    assert_eq!(
        (headline(&three(0)), parts(&three(0))),
        (Some(json!("why")), vec![0, 1, 2])
    );
    let mut v = three(1);
    assert_eq!(
        (headline(&v), parts(&v)),
        (Some(json!("Parts 2–3 of 3: b; c")), vec![1, 2])
    );
    v["subject"]["stages"][2]["resolution"] = json!({ "kind": "knownSafe" });
    assert_eq!(
        (headline(&v), parts(&v)),
        (Some(json!("Part 2 of 3: b")), vec![1])
    );
    // A part Muse did not list: nothing but that one, and no rule.
    let v = three(7);
    assert_eq!(
        (headline(&v), parts(&v)),
        (Some(json!("One part of this command")), vec![7])
    );
}

/// Always allow is on the phone only with a rule that can be shown for what it is.
#[test]
fn a_rule_is_offered_only_when_it_says_what_it_allows() {
    let grant = |argv: Value, preview: Option<&str>| {
        let mut v = shell("x");
        v["subject"]["stages"][0]["argv"] = argv.clone();
        v["subject"]["stages"][0]["suggestedPrefix"]["argvPrefix"] = argv;
        if let Some(p) = preview {
            v["availableChoices"][1]["rulePreview"] = p.into();
        }
        card_of(v).project_grant
    };
    let git = || json!(["git", "push"]);
    for preview in [
        None,
        Some("Always allow in this workspace: git push ..."),
        Some("Always allow in this workspace: git push"),
    ] {
        assert_eq!(grant(git(), preview).as_deref(), Some("cmd:git push"));
    }
    for preview in [
        "Always allow in this workspace: git ...",
        "Always allow outside the sandbox in this workspace: git push ...",
        "git push",
        "",
    ] {
        assert_eq!(grant(git(), Some(preview)), None, "{preview}");
    }
    for argv in [
        json!(["bash", "-c"]),
        json!(["/usr/bin/env", "git"]),
        json!(["sudo", "ls"]),
        json!(["python3.12"]),
        json!(["PowerShell.exe", "-c"]),
        json!(["node"]),
        json!(["nomo", "pair"]),
        json!(["/x/bin/nomo-darwin"]),
        json!(["A=1", "git"]),
        json!(["git", "a b"]),
        json!(["git", "pu\u{200b}sh"]),
        json!([]),
    ] {
        assert_eq!(grant(argv.clone(), None), None, "{argv}");
    }
    let mut partly = shell("git push");
    partly["subject"]["stages"][0]["argvComplete"] = false.into();
    assert_eq!(card_of(partly).project_grant, None);
    let mut unknown = shell("git push");
    unknown["currentRequirementId"]["sourceIndex"] = 9.into();
    assert_eq!(card_of(unknown).project_grant, None);
}

/// Labels with commas: the one way to read the answer, or no answer. Muse's own limits on the number of picks.
#[test]
fn an_unclear_multi_choice_answer_is_no_answer() {
    let ask = |labels: &[&str], more: Value| -> UserInput {
        let options: Vec<Value> = labels.iter().map(|l| json!({ "label": l })).collect();
        let mut selection = json!({ "mode": "multiple" });
        for (k, v) in more.as_object().unwrap() {
            selection[k] = v.clone();
        }
        serde_json::from_value(json!({ "userInputId": "q", "questions": [
            { "id": "a", "question": "Which?", "options": options, "selection": selection }] }))
        .unwrap()
    };
    let say = |asked: &UserInput, text: &str| {
        let shown = question_card(asked).unwrap().tool_input["questions"][0]["question"].clone();
        let mut given = JsonObject::new();
        given.insert(
            "answers".to_owned(),
            json!({ shown.as_str().unwrap(): text }),
        );
        answers(asked, &given).map(|a| (a[0].selected_labels.clone(), a[0].free_text.clone()))
    };
    let both = ask(&["A", "B", "A, B"], json!({}));
    assert_eq!(say(&both, "A, B"), None, "two picks, or the third");
    assert_eq!(say(&both, "B").unwrap().0, ["B"]);
    let long = ask(&["Logs", "Logs, rotated"], json!({}));
    assert_eq!(say(&long, "Logs, rotated, foo"), None);
    assert_eq!(say(&long, "Logs, rotated").unwrap().0, ["Logs, rotated"]);

    let two = ask(
        &["A", "B", "C"],
        json!({ "minSelections": 2, "maxSelections": 2 }),
    );
    assert_eq!(
        question_card(&two).unwrap().tool_input["questions"][0]["question"],
        "Which? (pick 2)"
    );
    assert_eq!(say(&two, "A"), None);
    assert_eq!(say(&two, "A, B, C"), None);
    assert_eq!(say(&two, "A, C").unwrap().0, ["A", "C"]);

    // Hidden characters are written out, and the answer still finds its option. Two that read alike do not.
    let odd = ask(&["A\u{200b}", "B"], json!({}));
    assert_eq!(say(&odd, "A⟨U+200B⟩").unwrap().0, ["A\u{200b}"]);
    assert!(question_card(&ask(&["A", "A"], json!({}))).is_none());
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
