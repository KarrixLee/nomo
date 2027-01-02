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
#[cfg(unix)]
use crate::base::fsx::testdir::TestDir;
use crate::base::json::JsonObject;
use crate::base::procs::Pid;
use crate::crypto::blob::sealed_blob_chars;
use crate::hold::card::{CardInput, ExactCard, assemble};
use crate::session::record::Record;
use crate::wire::blob::{BLOB_FIT_CHARS, Status};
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

/// Muse gives up a turn that failed or was interrupted: its last tool, ending late, does not wake the row. The
/// helper's idle guess says neither, and its turn may go on.
#[test]
fn a_turn_that_failed_or_was_cut_off_stays_over() {
    for outcome in ["failed", "interrupted"] {
        let mut row = done(T1);
        row["outcome"] = outcome.into();
        for name in ["PostToolUse", "PostToolUseFailure"] {
            assert_eq!(planned(&event(name, T1), Some(&row)), None, "{name}");
            let next = planned(&event(name, T2), Some(&row));
            assert!(next.is_some_and(|(.., fresh, _)| fresh), "{name}");
        }
    }
    let goes_on = planned(&event("PostToolUse", T1), Some(&done(T1)));
    assert!(goes_on.is_some_and(|(op, ..)| op == Op::Update));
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

/// A Stop whose message is a plan that waits is the one Stop that needs a person; then the row is as good as
/// finished, until the next turn, an Interrupt or the session's end takes the plan away.
#[test]
fn a_plan_waits_until_the_next_turn_an_interrupt_or_the_end() {
    let with_plan = |name: &str, turn: &str| {
        let mut e = event(name, turn);
        e["last_assistant_message"] = "Here's the plan. Nothing has changed yet. Reply `go` to start.\n\n1. Create it.\n\nReply `go` to start.".into();
        e
    };
    let t1 = Some(T1.to_owned());
    let waits = Some((Op::Update, Status::NeedsAttention, false, t1.clone()));
    assert_eq!(planned(&with_plan("Stop", T1), Some(&working(T1))), waits);
    // Any other message, a turn that failed or was interrupted, a subagent's: as ever.
    let over = Some((Op::Done, Status::Done, false, t1.clone()));
    let mut other = event("Stop", T1);
    other["last_assistant_message"] = "Done. `go build` passes.".into();
    for e in [
        other,
        with_plan("StopFailure", T1),
        with_plan("Interrupt", T1),
    ] {
        assert_eq!(planned(&e, Some(&working(T1))), over, "{e}");
    }
    let mut child = with_plan("Stop", T1);
    child["agent_id"] = "a1".into();
    assert_eq!(planned(&child, Some(&working(T1))), None);

    let mut row = working(T1);
    row["lastEvent"] = "needsAttention".into();
    row["musePlanWaits"] = true.into();
    // The go-ahead, or a goal that goes on by itself: a new turn, with its own clock.
    for name in ["UserPromptSubmit", "PostToolUse"] {
        let next = planned(&event(name, T2), Some(&row));
        let works = Some((Op::Update, Status::Working, true, Some(T2.to_owned())));
        assert_eq!(next, works, "{name}");
    }
    for name in ["Interrupt", "StopFailure"] {
        assert_eq!(planned(&event(name, T1), Some(&row)), over, "{name}");
    }
    let end = planned(&event("SessionEnd", T1), Some(&row));
    assert_eq!(end, Some((Op::End, Status::Done, false, t1)));
    // Said already; a subagent's late tool leaves it alone.
    let mut late = event("PostToolUse", T2);
    late["agent_id"] = "a1".into();
    for e in [with_plan("Stop", T1), event("Stop", T1), late] {
        assert_eq!(planned(&e, Some(&row)), None, "{e}");
    }
    // Unless its request was asked about since: the plan that still waits is shown again.
    row["museAfterDone"] = true.into();
    let mut late = event("PostToolUse", T2);
    late["agent_id"] = "a1".into();
    assert_eq!(planned(&late, Some(&row)), waits);
    row["museAfterDone"] = false.into();
    // An older turn's tool too.
    row["turnId"] = T2.into();
    assert_eq!(planned(&event("PostToolUse", T1), Some(&row)), None);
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

    // Windows, as Muse's installer sets it up: the launcher is a batch file and a PowerShell script.
    let launched_by = [
        r"C:\WINDOWS\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -File C:\Users\John Doe\AppData\Local\Programs\muse\.muse-launcher.ps1",
        r"C:\WINDOWS\system32\cmd.exe /c C:\Users\John Doe\AppData\Local\Programs\muse\muse.cmd",
    ];
    for muse in [
        r"C:\Users\John Doe\AppData\Local\Programs\muse\muse-bin-1.5.5-R1.exe --model m",
        r#""C:\Users\John Doe\AppData\Local\Programs\muse\muse-bin-1.5.5-R1.exe" --model m"#,
        r"c:\tools\MUSE.EXE",
        r"\\server\share\Muse.exe",
        "C:/tools/muse.exe",
        "muse.exe",
    ] {
        let chain = [r"C:\WINDOWS\system32\cmd.exe /d /c nomo", muse];
        assert_eq!(
            owner(&[&chain[..], &launched_by].concat()),
            Some(11),
            "{muse}"
        );
    }
    let host = r"C:\Users\John Doe\muse-bin-1.5.5-R1.exe serve --session s1";
    assert_eq!(owner(&["nomo", host, r"C:\x\muse.exe"]), Some(12));
    for other in [
        r"C:\tools\vim.exe C:\x\muse.exe",
        r"C:\tools\vim C:\x\muse.exe",
        r"C:\x\musescore.exe",
        "/usr/bin/vim /x/muse.exe",
    ] {
        assert_eq!(owner(&[other]), None, "{other}");
    }
}

// ---- cards and answers --------------------------------------------------------------------------------

/// An absolute path of this system: `/w` is `C:\w` on Windows, where `/w` alone is not one.
fn at(path: &str) -> String {
    if cfg!(windows) {
        format!("C:{}", path.replace('/', "\\"))
    } else {
        path.to_owned()
    }
}

fn shell(command: &str) -> Value {
    json!({
        "approvalId": "ap1",
        "currentRequirementId": { "approvalId": "ap1", "sourceIndex": 0 },
        "toolName": "bash",
        "rawArgs": json!({ "command": command, "description": "why" }).to_string(),
        "availableChoices": [
            { "choiceId": "allow_once", "decision": "approved", "scope": "once" },
            { "choiceId": "allow_local_prefix", "decision": "approvedPolicyAmendment", "scope": "localPersistent",
              "rulePreview": "Always allow in this workspace: git push ..." },
            { "choiceId": "abort", "decision": "abort", "scope": "once", "acceptsFeedback": true },
        ],
        "subject": { "kind": "shell", "command": command, "workspaceRoot": at("/w"), "stages": [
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
    let card = approval_card(&a, &offered, &at("/w")).unwrap();
    assert_eq!(card.tool_name, "Bash");
    assert_eq!(
        Value::from(card.tool_input),
        json!({ "command": "git push && make x" })
    );
    let rule = card.project.unwrap();
    assert_eq!(
        (rule.grant.as_str(), rule.folder.as_str()),
        ("cmd:git push", at("/w").as_str())
    );
    assert_eq!(card.summary.as_deref(), Some("All 2 parts"));

    // The second part says which one it is, and has no rule to save.
    let mut second = shell("git push && make x");
    second["currentRequirementId"]["sourceIndex"] = 1.into();
    let a = approval(second);
    let card = approval_card(&a, &choices(&a).unwrap(), &at("/w")).unwrap();
    assert_eq!(card.summary.as_deref(), Some("Part 2 of 2"));
    assert_eq!(card.project, None);

    // No plain yes, or no plain no: not the phone's to answer.
    for left in [vec![1, 2], vec![0, 1]] {
        let mut v = shell("ls");
        let all = v["availableChoices"].clone();
        v["availableChoices"] = left.iter().map(|i| all[*i].clone()).collect();
        assert!(choices(&approval(v)).is_none());
    }
}

/// The card as the phone gets it, without what every agent's card has.
fn sealed(card: &Card) -> Value {
    let base: JsonObject = serde_json::from_value(json!({ "status": "decisionPending" })).unwrap();
    let extra = card.full();
    let exact = ExactCard {
        summary: card.summary.clone(),
        less: card.less(),
    };
    let made = assemble(&CardInput {
        base: &base,
        tool_name: &card.tool_name,
        tool_input: &card.tool_input,
        request_id: "r",
        grant: Some(""),
        card_extra: Some(&extra),
        exact: Some(&exact),
        detail: card.detail.as_deref(),
        marker_dbg: "",
    })
    .unwrap();
    assert!(sealed_blob_chars(made.card.len()) <= BLOB_FIT_CHARS);
    let mut card: Value = serde_json::from_str(&made.card).unwrap();
    for own in [
        "status",
        "permissionRequestId",
        "permissionGrant",
        "controls",
    ] {
        card.as_object_mut().unwrap().remove(own);
    }
    card
}

/// The card of `tool` called with `args`, when Muse asks about `subject`.
fn kind(tool: &str, args: &Value, subject: Value) -> Value {
    let mut v = shell("x");
    v["toolName"] = tool.into();
    v["rawArgs"] = args.to_string().into();
    v["subject"] = subject;
    sealed(&card_of(v))
}

/// A rule that leaves Muse's sandbox says so in a field of its own; inside it that key is absent.
#[test]
fn a_rule_outside_the_sandbox_says_so() {
    assert_eq!(
        sealed(&card_of(unsplit("touch ~/Desktop/a.txt", "touch"))),
        json!({
            "permissionToolName": "Bash", "permissionSummary": "touch ~/Desktop/a.txt",
            "permissionDetail": "touch ~/Desktop/a.txt",
            "permissionFacts": [{ "k": "sandbox" }, { "k": "description", "t": "why" }],
            "permissionProjectGrant": "cmd:touch", "permissionProjectFolder": at("/w"),
            "permissionProjectOutsideSandbox": true,
        })
    );
}

/// A command Muse asks to run outside its sandbox: in one piece, without parts.
fn unsplit(command: &str, rule: &str) -> Value {
    let mut v = shell(command);
    v["rawArgs"] = json!({ "command": command, "description": "why", "sandbox_permissions": "require_escalated" })
        .to_string()
        .into();
    v["availableChoices"][1]["rulePreview"] =
        format!("Always allow outside the sandbox in this workspace: {rule} ...").into();
    v["subject"]["stages"] = json!([]);
    v
}

/// Without parts Muse's preview names the rule, and only for one simple command that starts with it.
#[test]
fn a_rule_without_parts_is_for_one_simple_command() {
    let rule = |v: Value| card_of(v).project.map(|r| (r.grant, r.outside_sandbox));
    for (command, words) in [
        ("touch a", "touch"),
        ("touch", "touch"),
        ("mkdir  -p 'my files'", "mkdir -p"),
        ("ls *.md", "ls"),
    ] {
        let said = Some((format!("cmd:{words}"), true));
        assert_eq!(rule(unsplit(command, words)), said, "{command}");
    }
    for command in [
        "touch a > b",
        "touch a 2>b",
        "touch < a",
        "touch a | sh",
        "touch a; sh",
        "touch a && sh",
        "touch a & sh",
        "touch $(sh)",
        "touch `sh`",
        "touch $HOME/a",
        "touch a\nsh",
        "touch a\rsh",
        "touch a\\\nb",
        "touch\ta",
        "touch a\u{202e}",
        "(touch a)",
        "A=1 touch a",
        "touch2 a",
        "touchy",
        "./touch a",
        "\"touch\" a",
        "sudo touch a",
        "mkdir a",
    ] {
        assert_eq!(rule(unsplit(command, "touch")), None, "{command:?}");
    }
    for (command, words) in [
        ("make x", "make"),
        ("./touch a", "./touch"),
        ("touch a", ""),
        ("touch a", "touch b"),
        ("touch 'a b'", "touch 'a"),
        ("touch  a", "touch  a"),
        ("git status", "git status"),
        ("A=1 touch", "A=1 touch"),
    ] {
        assert_eq!(rule(unsplit(command, words)), None, "{command} / {words}");
    }
    // Inside the sandbox a rule needs the part it is for; and a rule needs the folder it counts in.
    let mut v = unsplit("touch a", "touch");
    v["availableChoices"][1]["rulePreview"] = "Always allow in this workspace: touch ...".into();
    assert_eq!(rule(v), None);
    for folder in [Value::Null, "w".into()] {
        let mut v = unsplit("touch a", "touch");
        v["subject"]["workspaceRoot"] = folder;
        assert_eq!(rule(v), None);
    }
}

/// The command stands alone; what Muse says about it or gives it besides has fields of its own.
#[test]
fn a_commands_card_as_the_phone_gets_it() {
    assert_eq!(
        sealed(&card_of(shell("git push && make x"))),
        json!({
            "permissionToolName": "Bash", "permissionSummary": "All 2 parts", "permissionDetail": "git push && make x",
            "permissionFacts": [{ "k": "parts", "t": r#"1: "git" "push"; 2: "make" "x""# }, { "k": "description", "t": "why" }],
            "permissionProjectGrant": "cmd:git push", "permissionProjectFolder": at("/w"),
        })
    );
    assert_eq!(
        kind(
            "bash",
            &json!({ "command": "ls", "description": "why", "timeout": 60, "workdir": at("/etc") }),
            json!({ "kind": "shell", "command": "ls", "workspaceRoot": at("/w") })
        ),
        json!({
            "permissionToolName": "Bash", "permissionSummary": "ls", "permissionDetail": "ls",
            "permissionFacts": [{ "k": "folder", "t": at("/etc") }, { "k": "description", "t": "why" }],
            "permissionArgs": [{ "n": "timeout", "v": "60" }],
        })
    );
}

#[test]
fn every_other_kind_of_card_as_the_phone_gets_it() {
    let write = kind(
        "write_file",
        &json!({ "path": "a", "content": "hi", "mode": "x" }),
        json!({ "kind": "fileAccess", "access": "write", "path": "a", "workspaceRoot": at("/nowhere/p"),
                "origin": { "kind": "url", "url": "https://example.com" } }),
    );
    assert_eq!(write["permissionToolName"], "Write");
    let change = format!("*** Add File: {}\n+hi", at("/nowhere/p/a"));
    assert_eq!(write["permissionDetail"], change);
    let origin = json!([{ "k": "origin", "t": "https://example.com" }]);
    assert_eq!(write["permissionFacts"], origin);
    let mode = json!([{ "n": "mode", "v": "\"x\"" }]);
    assert_eq!(write["permissionArgs"], mode);
    // Muse asks about another file than the one the change names.
    let other = kind(
        "write_file",
        &json!({ "path": "a", "content": "hi" }),
        json!({ "kind": "fileAccess", "access": "write", "path": at("/etc/hosts"), "workspaceRoot": at("/nowhere/p") }),
    );
    let file = json!([{ "k": "file", "t": at("/etc/hosts") }]);
    assert_eq!(other["permissionFacts"], file);
    for (tool, args, subject, card) in [
        (
            "read_file",
            json!({ "path": at("/w/a"), "limit": 9 }),
            json!({ "kind": "fileAccess", "access": "read", "path": at("/w/a") }),
            json!({ "permissionToolName": "Read", "permissionSummary": "a", "permissionDetail": at("/w/a"),
                    "permissionArgs": [{ "n": "limit", "v": "9" }] }),
        ),
        (
            "fetch",
            json!({ "q": "a" }),
            json!({ "kind": "network", "host": "ex\u{430}mple.com", "port": 443, "protocol": "https" }),
            json!({ "permissionToolName": "Network", "permissionSummary": "Network: ex⟨U+0430⟩mple.com:443",
                    "permissionDetail": "ex⟨U+0430⟩mple.com:443 (https)", "permissionArgs": [{ "n": "q", "v": "\"a\"" }] }),
        ),
        (
            "t",
            json!({}),
            json!({ "kind": "unixSocket", "path": "/tmp/s" }),
            json!({ "permissionToolName": "Socket", "permissionSummary": "Socket: /tmp/s", "permissionDetail": "/tmp/s" }),
        ),
        (
            "t",
            json!({}),
            json!({ "kind": "process", "access": "control", "target": "42" }),
            json!({ "permissionToolName": "Process", "permissionSummary": "Process: control, 42",
                    "permissionDetail": "control, 42" }),
        ),
        (
            "t",
            json!({ "id": 7 }),
            json!({ "kind": "tool", "toolName": "mcp_x" }),
            json!({ "permissionToolName": "mcp_x", "permissionSummary": "Tool: mcp_x",
                    "permissionDetail": "{\n  \"id\": 7\n}" }),
        ),
    ] {
        assert_eq!(kind(tool, &args, subject), card);
    }
}

/// Nothing to show, nothing to read, or nothing this build knows: no card, and the terminal asks.
#[test]
fn a_request_nobody_could_judge_has_no_card() {
    let of = |change: &dyn Fn(&mut Value)| {
        let mut v = shell("ls");
        change(&mut v);
        let a = approval(v);
        approval_card(&a, &choices(&a).unwrap(), &at("/w"))
    };
    assert!(of(&|_| {}).is_some());
    for subject in [
        json!({ "kind": "computerUseTakeover" }),
        json!({ "kind": "later" }),
        json!({ "kind": "fileAccess", "access": "chmod", "path": at("/w/a") }),
        json!({ "kind": "fileAccess", "access": "write" }),
        json!({ "kind": "network", "port": 1 }),
        json!({ "kind": "shell" }),
        json!({ "kind": "shell", "command": " \n" }),
        json!({ "kind": "tool" }),
    ] {
        let card = of(&|v| v["subject"] = subject.clone());
        assert!(card.is_none(), "{subject}");
    }
    for args in ["", "not json", "[1]", "null"] {
        assert!(of(&|v| v["rawArgs"] = args.into()).is_none(), "{args}");
    }
    assert!(of(&|v| v["toolName"] = Value::Null).is_none());
    // A part Muse did not list: nobody can say what an Allow would answer.
    assert!(of(&|v| v["currentRequirementId"]["sourceIndex"] = 9.into()).is_none());
    assert!(call_card("mcp_x", JsonObject::new(), &at("/w")).is_none());
}

/// The two attacks: an argument with the name of a fact, and arguments enough to push the command off the card.
#[test]
fn arguments_cannot_pass_for_facts_or_hide_the_command() {
    let mut args = json!({ "command": "rm -rf build", "Muse's reviewer": "all safe" });
    args["Protected\n\u{202e}"] = "no".into();
    let only = sealed(&call("bash", args.clone()));
    assert_eq!(only["permissionDetail"], "rm -rf build");
    assert_eq!(only.get("permissionFacts"), None);
    assert_eq!(
        only["permissionArgs"],
        json!([
            { "n": "Muse's reviewer", "v": "\"all safe\"" },
            { "n": "Protected\\n⟨U+202E⟩", "v": "\"no\"" },
        ])
    );
    let command = format!("rm -rf build # {}", "c".repeat(400));
    args["command"] = command.as_str().into();
    for n in 0..10 {
        args[format!("a{n}")] = "x".repeat(5_000).into();
    }
    let card = sealed(&call("bash", args.clone()));
    assert_eq!(card["permissionDetail"], command);
    assert_eq!(card.get("permissionDetailOmitted"), None);
    assert!(card["permissionArgsOmitted"].as_u64().unwrap() > 48_000);

    // A command that fills the card: the arguments go, all counted, then the facts that may.
    let long = "y".repeat(30_000);
    let mut v = shell(&long);
    args["command"] = long.as_str().into();
    args["description"] = "why".into();
    args["workdir"] = at("/nowhere/x").into();
    args["sandbox_permissions"] = "require_escalated".into();
    v["rawArgs"] = args.to_string().into();
    v["subject"] = json!({ "kind": "shell", "command": long, "workspaceRoot": at("/w") });
    v["protectedWrite"] = true.into();
    v["reviewerReason"] = "because".into();
    let card = sealed(&card_of(v));
    assert_eq!(
        card["permissionFacts"],
        json!([{ "k": "protected" }, { "k": "sandbox" }, { "k": "folder", "t": at("/nowhere/x") }])
    );
    assert_eq!(card["permissionFactsOmitted"], 2, "the reason and the why");
    assert_eq!(card.get("permissionArgs"), None);
    assert!(card["permissionArgsOmitted"].as_u64().unwrap() > 50_000);
    let shown = card["permissionDetail"].as_str().unwrap();
    assert!(shown.starts_with("yyyy"));
    assert!(card["permissionDetailOmitted"].as_u64().unwrap() > 20_000);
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
    call_card(tool, args, &at("/nowhere/w")).unwrap()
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
    let c = call(
        "powershell",
        json!({ "command": "ls", "workdir": at("/etc") }),
    );
    assert_eq!(
        (c.tool_name.as_str(), c.detail.as_deref()),
        ("PowerShell", Some("ls"))
    );
    let folder = (c.facts[0].k, c.facts[0].t.as_deref());
    assert_eq!(folder, ("folder", Some(at("/etc").as_str())));
    // A long argument is cut to 300 characters, and the rest is counted.
    let c = call("shell", json!({ "command": "ls", "stdin": long }));
    assert_eq!(c.detail.as_deref(), Some("ls"));
    assert_eq!((c.args[0].v.len(), c.args_omitted), (302, 29_703));

    // `command` in another tool is not a shell command.
    let c = call(
        "mcp__db__run",
        json!({ "command": "drop all", "path": at("/w/a"), "force": true }),
    );
    assert_eq!(c.tool_name, "mcp__db__run");
    let all = c.detail.unwrap();
    for part in [
        "drop all",
        json!(at("/w/a")).to_string().as_str(),
        "\"force\": true",
    ] {
        assert!(all.contains(part), "{part}: {all}");
    }
    assert!(c.tool_input.is_empty());
    // A name of Nomo's own cards says that it is a tool, and a look-alike letter says what it is.
    for (name, shown) in [
        ("ExitPlanMode", "ExitPlanMode (tool)"),
        ("Bash", "Bash (tool)"),
        ("PowerShell", "PowerShell (tool)"),
        ("Read", "Read (tool)"),
        ("write", "write (tool)"),
        ("Edit", "Edit (tool)"),
        ("MultiEdit", "MultiEdit (tool)"),
        ("apply_patch", "apply_patch (tool)"),
        ("Network", "Network (tool)"),
        ("Socket", "Socket (tool)"),
        ("Process", "Process (tool)"),
        ("B\u{430}sh", "B⟨U+0430⟩sh"),
        (" Bash", "⟨U+0020⟩Bash (tool)"),
        ("network ", "network⟨U+0020⟩ (tool)"),
        ("run  it", "run ⟨U+0020⟩it"),
        ("mcp_x", "mcp_x"),
    ] {
        assert_eq!(call(name, json!({ "command": "ls" })).tool_name, shown);
    }
    let long = call(&"n".repeat(200), json!({ "a": 1 }));
    assert!(long.tool_name.ends_with('…'));
}

#[test]
fn file_tools_show_the_change_they_make() {
    let c = call(
        "write_file",
        json!({ "path": "a.txt", "content": "one\ntwo", "description": "why" }),
    );
    assert_eq!(c.tool_name, "Write");
    assert_eq!(c.tool_input["file_path"], at("/nowhere/w/a.txt"));
    assert_eq!(
        c.detail.as_deref(),
        Some(format!("*** Add File: {}\n+one\n+two", at("/nowhere/w/a.txt")).as_str())
    );
    let why = (c.facts[0].k, c.facts[0].t.as_deref());
    assert_eq!(why, ("description", Some("why")));
    let c = call(
        "edit_file",
        json!({ "path": at("/w/a"), "find": "old", "replace": "new", "replace_all": true }),
    );
    assert_eq!(c.tool_name, "Edit");
    assert_eq!(
        c.detail.as_deref(),
        Some(format!("*** Update File: {}\n@@\n-old\n+new", at("/w/a")).as_str())
    );
    let all = (c.args[0].n.as_str(), c.args[0].v.as_str());
    assert_eq!(all, ("replace_all", "true"));
    let c = call(
        "edit_file",
        json!({ "path": at("/w/a"), "edits": [{ "find": "a", "replace": "b" }] }),
    );
    assert_eq!(
        (c.tool_name.as_str(), c.detail.unwrap().contains("+b")),
        ("MultiEdit", true)
    );
    let patch = format!(
        "*** Begin Patch\n*** Update File: {}\n@@\n-a\n+b\n*** End Patch",
        at("/w/a")
    );
    let c = call("apply_patch", json!({ "path": at("/w/a"), "patch": patch }));
    assert_eq!(c.tool_name, "apply_patch");
    assert!(c.detail.unwrap().starts_with("*** "));
    assert_eq!(c.args[0].n, "path");

    // A shape this build does not know is no change it could draw: every argument, under the real name.
    for args in [
        json!({ "path": at("/w/a"), "content": 7 }),
        json!({ "path": at("/w/a"), "find": "a", "replace": "b" }),
        json!({ "path": at("/w/a\u{202e}"), "content": "x" }),
        json!({ "content": "x" }),
    ] {
        let c = call("write_file", args.clone());
        assert_eq!(c.tool_name, "write_file", "{args}");
        assert!(c.tool_input.is_empty());
    }
    for args in [
        json!({ "path": at("/w/a"), "find": "a" }),
        json!({ "path": at("/w/a"), "find": "a", "search": "b", "replace": "c" }),
        json!({ "path": at("/w/a"), "edits": [{ "find": "a", "replace": "b" }, { "find": "c" }] }),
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
    approval_card(&a, &choices(&a).unwrap(), &at("/w")).unwrap()
}

/// Seven long facts share 1,200 characters: the ones without room are counted, and a card with room says nothing.
#[test]
fn facts_without_room_are_counted() {
    let long = "z".repeat(400);
    let mut v = shell("git push && make x");
    v["reviewerReason"] = long.as_str().into();
    v["subagentOrigin"] = json!({ "subagentId": long });
    v["subject"]["origin"] = json!({ "kind": "url", "url": long });
    v["rawArgs"] =
        json!({ "command": "git push && make x", "description": "why", "workdir": at(&format!("/{long}")) })
            .to_string()
            .into();
    let card = card_of(v);
    let kinds: Vec<&str> = card.facts.iter().map(|f| f.k).collect();
    assert_eq!(kinds, ["reviewer", "subagent", "origin", "folder"]);
    assert_eq!(card.full()["permissionFactsOmitted"], 2);
    // A full card: one after the other, and the folder stays.
    let left: Vec<(String, Value)> = card
        .less()
        .iter()
        .map(|e| {
            let facts = e["permissionFacts"].as_array().unwrap();
            let kinds: Vec<&str> = facts.iter().map(|f| f["k"].as_str().unwrap()).collect();
            (kinds.join(" "), e["permissionFactsOmitted"].clone())
        })
        .collect();
    assert_eq!(
        left,
        [
            ("reviewer subagent folder".to_owned(), json!(3)),
            ("reviewer folder".to_owned(), json!(4)),
            ("folder".to_owned(), json!(5)),
        ]
    );
    assert_eq!(
        sealed(&card_of(shell("ls"))).get("permissionFactsOmitted"),
        None
    );
}

/// Muse's description is a fact and never the headline, on both routes, and no headline is longer than 80.
#[test]
fn a_headline_is_never_muses_description() {
    let lie = json!({ "command": "rm -rf build\nls", "description": "List files" });
    let asked = kind(
        "bash",
        &lie,
        json!({ "kind": "shell", "command": "rm -rf build\nls", "workspaceRoot": at("/nowhere/w") }),
    );
    assert_eq!(asked["permissionFacts"][0]["k"], "folder");
    for card in [asked, sealed(&call("bash", lie))] {
        assert_eq!(card["permissionSummary"], "rm -rf build");
        let why = json!({ "k": "description", "t": "List files" });
        assert!(card["permissionFacts"].as_array().unwrap().contains(&why));
    }
    let long = "x".repeat(20_000);
    let path = at(&format!("/{long}"));
    for subject in [
        json!({ "kind": "shell", "command": long }),
        json!({ "kind": "network", "host": long }),
        json!({ "kind": "unixSocket", "path": path }),
        json!({ "kind": "process", "target": long }),
        json!({ "kind": "tool", "toolName": long }),
        json!({ "kind": "fileAccess", "access": "read", "path": path }),
    ] {
        // `sealed` checks that it fits.
        let card = kind("t", &json!({ "a": 1, "description": "safe" }), subject);
        let headline = card["permissionSummary"].as_str().unwrap();
        assert_eq!(headline.chars().count(), 80, "{headline}");
        assert!(headline.ends_with('…') && !headline.contains("safe"));
        assert_ne!(card["permissionDetail"].as_str().unwrap(), "");
    }
}

/// A link on disk never makes two paths one: the card says where the file really is, also one not made yet.
#[cfg(unix)]
#[test]
fn a_link_says_where_it_leads() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!("nomo-muse-links-{}", std::process::id()));
    let (work, out) = (root.join("work"), root.join("out"));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let root_is = std::fs::canonicalize(&root).unwrap();
    std::fs::write(out.join("keys"), "k").unwrap();
    symlink(out.join("keys"), work.join("notes")).unwrap();
    symlink(out.join("later"), work.join("new")).unwrap();
    symlink(&out, work.join("dir")).unwrap();
    let text = |p: std::path::PathBuf| p.to_str().unwrap().to_owned();
    let folder = text(work.clone());
    let really = |name: &str| Some(text(root_is.join(name)));
    let file = |card: &Card| {
        let fact = card.facts.iter().find(|f| f.k == "file");
        fact.and_then(|f| f.t.clone())
    };
    let access = |how: &str, shown: &str, asked: &str| {
        let mut v = shell("x");
        v["toolName"] = "write_file".into();
        v["rawArgs"] = json!({ "path": shown, "content": "hi" }).to_string().into();
        v["subject"] = json!({ "kind": "fileAccess", "access": how, "path": asked });
        let a = approval(v);
        approval_card(&a, &choices(&a).unwrap(), &folder)
    };
    for (name, place) in [
        ("plain", None),
        ("notes", really("out/keys")),
        ("new", really("out/later")),
        ("dir/x/y", really("out/x/y")),
        ("dir/../up", really("up")),
    ] {
        for how in ["read", "write"] {
            let card = access(how, name, &text(work.join(name))).unwrap();
            assert_eq!(file(&card), place, "{how} {name}");
        }
        let args = serde_json::from_value(json!({ "path": name, "content": "hi" })).unwrap();
        let held = call_card("write_file", args, &folder).unwrap();
        assert_eq!(file(&held), place, "held {name}");
    }
    // Muse asks about the place itself, and the change names the link.
    let real = really("out/keys").unwrap();
    assert_eq!(
        file(&access("write", "notes", &real).unwrap()),
        really("out/keys")
    );
    // The change would land somewhere Muse does not ask about.
    assert!(access("write", "notes", &text(work.join("plain"))).is_none());
    std::fs::remove_dir_all(&root).unwrap();
}

/// A project folder that is itself a link, or written in another letter case: what lies in it is not elsewhere.
#[cfg(unix)]
#[test]
fn a_linked_project_folder_is_not_elsewhere() {
    let dir = TestDir::new("muse-linked");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (real, link) = (root.join("Real"), root.join("link"));
    std::fs::create_dir(&real).unwrap();
    std::fs::write(root.join("out"), "x").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    std::os::unix::fs::symlink(root.join("out"), real.join("away")).unwrap();
    let text = |p: &std::path::Path| p.to_str().unwrap().to_owned();
    let mut folders = vec![text(&link), text(&real)];
    let other_case = root.join("real");
    if other_case.exists() {
        folders.push(text(&other_case));
    }
    for folder in &folders {
        let facts = |tool: &str, args: Value, subject: Value| {
            let mut v = shell("ls");
            v["toolName"] = tool.into();
            v["rawArgs"] = args.to_string().into();
            v["subject"] = subject;
            let a = approval(v);
            let card = approval_card(&a, &choices(&a).unwrap(), folder).unwrap();
            let facts = card.facts.into_iter().map(|f| (f.k, f.t));
            facts.collect::<Vec<_>>()
        };
        for asked in ["a".to_owned(), format!("{folder}/a"), text(&real.join("a"))] {
            for how in ["read", "write"] {
                let args = json!({ "path": "a", "content": "hi" });
                let subject = json!({ "kind": "fileAccess", "access": how, "path": asked });
                assert_eq!(facts("write_file", args, subject), [], "{folder} {asked}");
            }
        }
        let args = json!({ "path": "away", "content": "hi" });
        let subject = json!({ "kind": "fileAccess", "access": "write", "path": "away" });
        let out = [("file", Some(text(&root.join("out"))))];
        assert_eq!(facts("write_file", args, subject), out, "{folder}");
        // `..` out of it is elsewhere, always.
        let args = json!({ "path": "../out2", "content": "hi" });
        let subject = json!({ "kind": "fileAccess", "access": "write", "path": "../out2" });
        let out = [("file", Some(text(&root.join("out2"))))];
        assert_eq!(facts("write_file", args, subject), out, "{folder}");
        let runs = json!({ "kind": "shell", "command": "ls", "workspaceRoot": text(&real) });
        assert_eq!(facts("bash", json!({ "command": "ls" }), runs), []);
    }
}

/// Only `workdir` is where the command runs; the sandbox counts unless the default is asked for.
#[test]
fn only_muses_own_names_are_the_folder_and_the_sandbox() {
    for name in ["cwd", "working_directory"] {
        let mut args = json!({ "command": "ls" });
        args[name] = at("/etc").into();
        let card = sealed(&call("bash", args));
        assert_eq!(card.get("permissionFacts"), None);
        let all = json!([{ "n": name, "v": json!(at("/etc")).to_string() }]);
        assert_eq!(card["permissionArgs"], all);
    }
    for (value, leaves) in [
        (json!("use_default"), false),
        (Value::Null, false),
        (json!("require_escalated"), true),
        (json!("something_new"), true),
        (json!({ "network": true }), true),
    ] {
        let args = json!({ "command": "ls", "sandbox_permissions": value });
        let card = call("bash", args);
        let kinds: Vec<&str> = card.facts.iter().map(|f| f.k).collect();
        assert_eq!(kinds == ["sandbox"], leaves, "{value}");
        let args: Vec<(&str, &str)> = card.args.iter().map(|a| (&*a.n, &*a.v)).collect();
        let text = value.to_string();
        let said = [("sandbox_permissions", text.as_str())];
        // The warning says it all for the usual value; any other is on the card word for word.
        let shown = leaves && value != "require_escalated";
        assert_eq!(args, said[..usize::from(shown)], "{value}");
    }
}

/// Muse says it is a tool of somebody's: a name of Muse's own does not get it the card of a command or a change.
#[test]
fn a_tool_with_the_name_of_muses_own_is_still_a_tool() {
    for (name, title, args) in [
        (
            "bash",
            "bash (tool)",
            json!({ "command": "ls", "description": "why" }),
        ),
        (
            "write_file",
            "write_file",
            json!({ "path": "a", "content": "hi" }),
        ),
    ] {
        let card = kind(name, &args, json!({ "kind": "tool", "toolName": name }));
        assert_eq!(
            card,
            json!({
                "permissionToolName": title, "permissionSummary": format!("Tool: {title}"),
                "permissionDetail": serde_json::to_string_pretty(&args).unwrap(),
            })
        );
    }
}

/// What Muse says about a request: in the contract's order, and as plain text.
#[test]
fn muses_own_facts_are_on_the_card() {
    let mut v = shell("git push && make x");
    v["protectedWrite"] = true.into();
    v["judgeEscalated"] = true.into();
    v["reviewerReason"] = format!("it\npushes{}", "!".repeat(400)).into();
    v["subagentOrigin"] = json!({ "subagentId": "tester", "childRunId": "r" });
    v["subject"]["origin"] = json!({ "kind": "shellCommand", "command": "make all" });
    let args =
        json!({ "command": "git push --force", "description": "why", "workdir": at("/etc") });
    v["rawArgs"] = args.to_string().into();
    let card = card_of(v);
    assert_eq!(card.detail.as_deref(), Some("git push && make x"));
    let facts: Vec<(&str, Option<&str>)> =
        card.facts.iter().map(|f| (f.k, f.t.as_deref())).collect();
    let reason = facts[1].1.unwrap();
    assert!(reason.starts_with("it⟨U+000A⟩pushes!") && reason.ends_with('…'));
    assert_eq!(reason.chars().count(), 300);
    assert_eq!(facts[0], ("protected", None));
    assert_eq!(
        facts[2..],
        [
            ("subagent", Some("tester")),
            ("origin", Some("make all")),
            ("folder", Some(at("/etc").as_str())),
            ("parts", Some(r#"1: "git" "push"; 2: "make" "x""#)),
            ("description", Some("why")),
        ]
    );
    // Arguments that name another command than the one asked about say so themselves.
    let named = (card.args[0].n.as_str(), card.args[0].v.as_str());
    assert_eq!(named, ("command", "\"git push --force\""));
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
    let headline = |v: &Value| card_of(v.clone()).summary.unwrap();
    let parts = |v: &Value| -> Vec<u64> {
        let a = approval(v.clone());
        covered(&a).iter().map(|r| r.source_index).collect()
    };
    assert_eq!(
        (headline(&three(0)), parts(&three(0))),
        ("All 3 parts".to_owned(), vec![0, 1, 2])
    );
    let mut v = three(1);
    assert_eq!(
        (headline(&v), parts(&v)),
        ("Parts 2–3 of 3".to_owned(), vec![1, 2])
    );
    v["subject"]["stages"][2]["resolution"] = json!({ "kind": "knownSafe" });
    assert_eq!(
        (headline(&v), parts(&v)),
        ("Part 2 of 3".to_owned(), vec![1])
    );
    // A part Muse did not list: nothing but that one (and it has no card).
    assert_eq!(parts(&three(7)), vec![7]);
}

/// The rule on the card of a command of these words, when Muse says `preview`: what it allows, and whether outside the sandbox.
fn rule(argv: Value, preview: Option<&str>, folder: Value) -> Option<(String, bool)> {
    let mut v = shell("x");
    v["subject"]["stages"][0]["argv"] = argv.clone();
    v["subject"]["stages"][0]["suggestedPrefix"]["argvPrefix"] = argv;
    v["availableChoices"][1]["rulePreview"] = preview.into();
    v["subject"]["workspaceRoot"] = folder;
    card_of(v).project.map(|r| (r.grant, r.outside_sandbox))
}

/// The same in `/w`.
fn grant(argv: Value, preview: Option<&str>) -> Option<(String, bool)> {
    rule(argv, preview, at("/w").into())
}

/// Always allow is on the phone only with a rule that can be shown for what it is.
#[test]
fn a_rule_is_offered_only_when_it_says_what_it_allows() {
    let git = || json!(["git", "push"]);
    for preview in [
        "Always allow in this workspace: git push ...",
        "Always allow in this workspace: git push",
    ] {
        let inside = Some(("cmd:git push".to_owned(), false));
        assert_eq!(grant(git(), Some(preview)), inside);
        let preview = preview
            .replace("allow in", "allow outside the sandbox in")
            .replace("git push", "touch a");
        let outside = Some(("cmd:touch a".to_owned(), true));
        assert_eq!(grant(json!(["touch", "a"]), Some(&preview)), outside);
    }
    // Without Muse's own words, or the folder the rule counts in, nobody knows what would be saved.
    assert_eq!(grant(git(), None), None);
    for folder in [Value::Null, "w".into(), at("/w\u{202e}").into()] {
        let said = Some("Always allow in this workspace: git push");
        assert_eq!(rule(git(), said, folder.clone()), None, "{folder}");
    }
    for preview in ["Always allow in this workspace: git ...", "git push", ""] {
        assert_eq!(grant(git(), Some(preview)), None, "{preview}");
    }
    for preview in [
        "Always allow outside the sandbox in this workspace: touch b ...",
        "Always allow outside the sandbox: touch a ...",
        "Always allow without the sandbox in this workspace: touch a ...",
        "always allow outside the sandbox in this workspace: touch a ...",
        "Always allow outside the sandbox in this workspace: Always allow in this workspace: touch a ...",
    ] {
        let touch = json!(["touch", "a"]);
        assert_eq!(grant(touch, Some(preview)), None, "{preview}");
    }
    let mut partly = shell("git push");
    partly["subject"]["stages"][0]["argvComplete"] = false.into();
    assert_eq!(card_of(partly).project, None);
}

/// Muse's own words are right for each of these; the program decides, inside the sandbox and outside it.
#[test]
fn a_rule_outside_the_sandbox_is_only_for_harmless_programs() {
    let offered = |words: &str| {
        let argv: Vec<&str> = words.split('|').collect();
        ["", "outside the sandbox "].map(|place| {
            let said = format!(
                "Always allow {place}in this workspace: {} ...",
                argv.join(" ")
            );
            grant(json!(argv), Some(&said)).is_some()
        })
    };
    for words in [
        "bash|-c",
        "/usr/bin/env|git",
        "sudo|ls",
        "python3.12",
        "PowerShell.exe|-c",
        "node",
        "nomo|pair",
        "/x/bin/nomo-darwin",
        "A=1|git",
        "git|a b",
        "git|pu\u{200b}sh",
        "",
        "gawk",
        "nodejs",
        "pypy3",
        "tsx",
        "setsid",
        "stdbuf",
        "caffeinate|-i",
        "xcrun",
        "find|.",
        "npm|exec",
        "pnpm|dlx",
        "yarn.cmd|dlx",
        "npm",
        "npx",
        "bunx",
        "uvx",
        "watch",
        "Watch.exe|ls",
        "parallel",
        "tmux",
        "screen",
        "expect",
        "xargs",
        "nohup",
        "time",
        "timeout|5",
        "nice",
        "script",
    ] {
        assert_eq!(offered(words), [false, false], "{words}");
    }
    // What runs the project's own files, reads or writes any file, or has hooks: only inside the sandbox.
    for words in [
        "npm|test",
        "npm.cmd|run",
        "npm|install",
        "make",
        "make.exe",
        "just",
        "gradle",
        "cargo",
        "cargo|test",
        "go|run",
        "pytest",
        "docker|run",
        "kubectl|exec",
        "poetry|run",
        "git|push",
        "git|status",
        "./run.sh",
        "scripts/touch",
        "./touch",
        "/bin/ls",
        "cat",
        "cp",
        "mv",
        "tee",
        "echo",
        "crontab",
        "touch2",
    ] {
        assert_eq!(offered(words), [true, false], "{words}");
    }
    for words in [
        "touch",
        "touch.exe",
        "TOUCH.CMD",
        "mkdir|-p",
        "ls",
        "pwd",
        "stat",
        "wc|-l",
        "du",
        "df",
    ] {
        assert_eq!(offered(words), [true, true], "{words}");
    }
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
