//! Muse Code waits for a person: its Notification hook runs this, in the background (`async`), for as long as
//! the request is open. It attaches to the live session, reads what is pending, puts it on the phone as the
//! card the app already knows, and sends the phone's answer back for exactly that request. The dialog stays on
//! screen in the terminal the whole time: whoever answers first wins, and the other side's copy clears.
//!
//! WHAT MAY BE ANSWERED: a kind of request this build knows, with the choices Muse itself offered for it. An
//! unknown kind (and Computer Use's takeover, which needs eyes on the screen) only raises the yellow hand.
//!
//! IF ANYTHING HERE FAILS, the dialog in the terminal is untouched and the row says "needs you". A failed
//! attach also turns this session over to the fallback hold for its next requests (`approval.rs`).

use std::fs::{File, OpenOptions};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::hook::{self, MuseEvent, MuseInput, Ready};
use super::msp::{
    self, Approval, Connection, Decided, MspError, Question, QuestionAnswer, UserInput,
};
use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonObject, LenientStr, from_object_text, to_js_json};
use crate::base::jsstr::{utf16_len, utf16_prefix};
use crate::base::program::find_program;
use crate::hold::grant::grant_entry;
use crate::hold::run::{HoldCall, HoldEnv, Stdin, random_uuid, run_hold, trace_exit_event};
use crate::hook::HookEnv;
use crate::session::SessionId;
use crate::session::marker::muse_ask_lock_path;
use crate::session::record::Record;

/// The hook's `timeout` (the longest every Nomo approval hook gets), when a hold stops polling, and when the
/// process leaves whatever it is doing: each strictly inside the one before.
pub const ASK_TIMEOUT_S: u32 = 86_400;
pub const HOLD_DEADLINE_MS: u32 = (ASK_TIMEOUT_S - 600) * 1000;
pub const ENTRY_CAP_MS: u32 = (ASK_TIMEOUT_S - 300) * 1000;

/// Muse's own limits for a typed answer and a note, in characters.
const ANSWER_TEXT_MAX: usize = 500;
/// A deny's note to the model.
const FEEDBACK_MAX: usize = 500;
/// The text the hold puts in a deny the user wrote nothing for.
const NO_NOTE: &str = "Denied from phone";
/// Stages of one command answered by one Allow, at most.
const STAGES_MAX: usize = 32;
/// Requests one process puts on the phone, one after the other.
const ROUNDS_MAX: usize = 256;
/// The detail of a card that is not a shell command.
const DETAIL_MAX: usize = 4000;

/// The card for one pending request, in the shape the shared hold builds cards from.
#[derive(Clone, PartialEq)]
pub struct Card {
    pub tool_name: String,
    pub tool_input: JsonObject,
    pub detail: Option<String>,
    /// What Always allow would save for this project (`permissionProjectGrant`).
    pub project_grant: Option<String>,
    /// What the phone may offer beside the answer.
    pub controls: Value,
}

/// It holds the request's own text: `Debug` names only the tool.
impl std::fmt::Debug for Card {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card")
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

/// The choices of one approval the phone can make. Never one Muse did not offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    pub allow: String,
    pub deny: String,
    pub deny_takes_note: bool,
    pub always: Option<String>,
}

/// `None` when Muse offers no plain yes or no plain no: then the phone is not asked.
pub fn choices(approval: &Approval) -> Option<Choices> {
    let find = |decisions: &[&str], scope: &str, note: bool| {
        approval.choices.iter().find(|c| {
            decisions.contains(&c.decision.as_str())
                && c.scope == scope
                && (!note || c.accepts_feedback)
        })
    };
    let allow = find(&["approved"], "once", false)?;
    let no = ["denied", "abort"];
    let deny = find(&no, "once", true).or_else(|| find(&no, "once", false))?;
    Some(Choices {
        allow: allow.id.clone(),
        deny: deny.id.clone(),
        deny_takes_note: deny.accepts_feedback,
        always: find(&["approvedPolicyAmendment"], "localPersistent", false).map(|c| c.id.clone()),
    })
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(o) => o,
        _ => JsonObject::new(),
    }
}

fn clip(text: &str, max: usize) -> String {
    utf16_prefix(text, max).into_owned()
}

/// The stage an answer would be for, and how many there are (`(1, 1)` for a plain command).
fn stage_of(approval: &Approval) -> (usize, usize) {
    let stages = &approval.subject.stages;
    let at = stages
        .iter()
        .position(|s| s.requirement == approval.requirement)
        .unwrap_or(0);
    (at + 1, stages.len().max(1))
}

/// The card for an approval, or `None` for a request the phone must not answer.
pub fn approval_card(approval: &Approval, offered: &Choices) -> Option<Card> {
    #[derive(Default, Deserialize)]
    struct Args<'a> {
        #[serde(borrow, default)]
        description: LenientStr<'a>,
    }
    let subject = &approval.subject;
    let text = |v: &Option<String>| v.as_deref().filter(|t| !t.is_empty()).map(str::to_owned);
    let (tool_name, tool_input, detail) = match subject.kind.as_str() {
        "shell" => {
            let command = text(&subject.command)?;
            let mut scratch = None;
            let args: Args<'_> =
                from_object_text(&approval.raw_args, &mut scratch).unwrap_or_default();
            let (at, of) = stage_of(approval);
            let mut input = JsonObject::new();
            input.insert("command".to_owned(), command.into());
            // Past the first part, say which one Muse asks about now (the terminal may have answered others).
            let part = (at > 1)
                .then(|| subject.stages.get(at - 1))
                .flatten()
                .map(|s| format!("Part {at} of {of}: {}", s.argv.join(" ")));
            if let Some(words) = part.or_else(|| args.description.non_empty().map(str::to_owned)) {
                input.insert("description".to_owned(), clip(&words, DETAIL_MAX).into());
            }
            ("Bash".to_owned(), input, None)
        }
        "fileAccess" => {
            let path = text(&subject.path)?;
            let tool = match subject.access.as_deref() {
                Some("read") => "Read",
                Some("write") => "Edit",
                _ => return None,
            };
            let detail = clip(&path, DETAIL_MAX);
            (
                tool.to_owned(),
                object(json!({ "file_path": path })),
                Some(detail),
            )
        }
        "network" => {
            let host = text(&subject.host)?;
            let port = subject.port.map_or_else(String::new, |p| format!(":{p}"));
            let protocol = text(&subject.protocol).map_or_else(String::new, |p| format!(" ({p})"));
            plain("Network", &format!("{host}{port}{protocol}"))
        }
        "unixSocket" => plain("Socket", &text(&subject.path)?),
        "process" => {
            let access = text(&subject.access).unwrap_or_else(|| "control".to_owned());
            plain("Process", &format!("{access} {}", text(&subject.target)?))
        }
        "tool" => {
            let name = text(&subject.tool_name)?;
            plain(&name, &approval.raw_args)
        }
        _ => return None,
    };
    // A saved rule is for the command part Muse named; without its words there is nothing honest to show.
    let (at, _) = stage_of(approval);
    let prefix = subject
        .stages
        .get(at - 1)
        .and_then(|s| s.suggested.as_ref())
        .map(|p| p.argv.join(" "))
        .filter(|p| !p.is_empty());
    let project_grant = match (&offered.always, prefix) {
        (Some(_), Some(prefix)) => Some(grant_entry("cmd", Some(&prefix))),
        _ => None,
    };
    Some(Card {
        tool_name,
        tool_input,
        detail,
        project_grant,
        controls: if offered.deny_takes_note {
            hook::controls(true)
        } else {
            json!(["reply", "interrupt"])
        },
    })
}

fn plain(tool: &str, detail: &str) -> (String, JsonObject, Option<String>) {
    (
        clip(tool, 80),
        JsonObject::new(),
        Some(clip(detail, DETAIL_MAX)),
    )
}

/// The card for a question: Claude Code's `AskUserQuestion`, which the app's picker already answers. `None`
/// when a phone answer could not be told apart (no question, or two with the same text).
pub fn question_card(asked: &UserInput) -> Option<Card> {
    let mut texts = std::collections::HashSet::new();
    if asked.questions.is_empty() || !asked.questions.iter().all(|q| texts.insert(&q.question)) {
        return None;
    }
    let questions: Vec<Value> = asked
        .questions
        .iter()
        .map(|q| {
            let options: Vec<Value> = q
                .options
                .iter()
                .map(|o| json!({ "label": o.label, "description": o.description.as_deref().unwrap_or("") }))
                .collect();
            json!({
                "question": q.question,
                "header": q.header,
                "options": options,
                "multiSelect": q.multiple(),
            })
        })
        .collect();
    Some(Card {
        tool_name: "AskUserQuestion".to_owned(),
        tool_input: object(json!({ "questions": questions })),
        detail: None,
        project_grant: None,
        controls: hook::controls(true),
    })
}

// ---- the phone's answer -------------------------------------------------------------------------------

/// What the phone said, out of the hold's one decision line.
#[derive(Clone, PartialEq)]
pub enum Said {
    Allow,
    Always,
    /// The note is the user's own words, or nothing.
    Deny(Option<String>),
    Answers(JsonObject),
}

impl std::fmt::Debug for Said {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Said::Allow => "Allow",
            Said::Always => "Always",
            Said::Deny(_) => "Deny",
            Said::Answers(_) => "Answers",
        })
    }
}

pub fn said(line: &str) -> Option<Said> {
    #[derive(Deserialize)]
    struct Line {
        #[serde(rename = "hookSpecificOutput")]
        output: Output,
    }
    #[derive(Deserialize)]
    struct Output {
        decision: Decision,
    }
    #[derive(Deserialize)]
    struct Decision {
        behavior: String,
        #[serde(default)]
        message: Option<String>,
        #[serde(rename = "updatedInput", default)]
        input: Option<JsonObject>,
        #[serde(rename = "updatedPermissions", default)]
        permissions: Option<serde::de::IgnoredAny>,
    }
    let mut scratch = None;
    let decision = from_object_text::<Line>(line, &mut scratch)?
        .output
        .decision;
    Some(match decision.behavior.as_str() {
        "deny" => Said::Deny(
            decision
                .message
                .filter(|m| m != NO_NOTE && !m.trim().is_empty())
                .map(|m| clip(&m, FEEDBACK_MAX)),
        ),
        "allow" => match (decision.input, decision.permissions) {
            (Some(input), _) if input.contains_key("answers") => Said::Answers(input),
            (_, Some(_)) => Said::Always,
            _ => Said::Allow,
        },
        _ => return None,
    })
}

/// The phone's answers as Muse takes them, or `None` when one of them cannot be said in Muse's terms: a partial
/// or a guessed answer is never sent.
pub fn answers(asked: &UserInput, input: &JsonObject) -> Option<Vec<QuestionAnswer>> {
    let given = input.get("answers")?.as_object()?;
    let notes = input.get("annotations").and_then(Value::as_object);
    asked
        .questions
        .iter()
        .map(|q| {
            let text = given.get(&q.question)?.as_str()?;
            let note = notes
                .and_then(|n| n.get(&q.question)?.get("notes")?.as_str())
                .filter(|n| !n.is_empty());
            one_answer(q, text, note)
        })
        .collect()
}

fn one_answer(q: &Question, text: &str, note: Option<&str>) -> Option<QuestionAnswer> {
    let fits = |t: &str| utf16_len(t) <= ANSWER_TEXT_MAX;
    if text.is_empty() || note.is_some_and(|n| !fits(n)) {
        return None;
    }
    let mut answer = QuestionAnswer {
        question_id: q.id.clone(),
        note: note.map(str::to_owned),
        ..QuestionAnswer::default()
    };
    let label = |t: &str| q.options.iter().find(|o| o.label == t);
    if !q.multiple() {
        match label(text) {
            Some(o) => answer.selected_label = Some(o.label.clone()),
            None if fits(text) => answer.free_text = Some(text.to_owned()),
            None => return None,
        }
        return Some(answer);
    }
    // The hold joins several picks with ", ". A label may hold a comma itself, so the longest one that fits is
    // taken each time; what is left over is the user's own words.
    let mut rest = text;
    while !rest.is_empty() {
        let next = q
            .options
            .iter()
            .filter(|o| !o.label.is_empty() && !answer.selected_labels.contains(&o.label))
            .filter_map(|o| {
                let after = rest.strip_prefix(o.label.as_str())?;
                if after.is_empty() {
                    Some((o, after))
                } else {
                    Some((o, after.strip_prefix(", ")?))
                }
            })
            .max_by_key(|(o, _)| o.label.len());
        let Some((option, after)) = next else {
            if !fits(rest) {
                return None;
            }
            answer.free_text = Some(rest.to_owned());
            break;
        };
        answer.selected_labels.push(option.label.clone());
        rest = after;
    }
    Some(answer)
}

// ---- one request, from the card to the answer ---------------------------------------------------------

/// The Claude-shaped event the shared hold reads.
#[derive(Serialize)]
struct HoldStdin<'a> {
    hook_event_name: &'static str,
    session_id: &'a str,
    cwd: &'a str,
    tool_name: &'a str,
    tool_input: &'a JsonObject,
}

/// How one card left the phone.
#[derive(Debug, PartialEq)]
pub enum Held {
    Said(Said),
    /// Answered elsewhere, or the session is over.
    Gone,
    /// Approvals are paused, or the pairing is free: the phone gets the plain "needs you".
    NotAsked,
    /// Anything else (the deadline, no network): the terminal's dialog decides.
    NoAnswer,
}

/// Put `card` on the phone and wait. `gone` is asked about once a round.
pub fn hold(
    env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    session: &SessionId,
    cwd: &str,
    card: &Card,
    deadline_at: UnixMillis,
    gone: &mut dyn FnMut() -> bool,
) -> Held {
    let Ok(stdin) = to_js_json(&HoldStdin {
        hook_event_name: "PermissionRequest",
        session_id: session.as_str(),
        cwd,
        tool_name: &card.tool_name,
        tool_input: &card.tool_input,
    }) else {
        return Held::NoAnswer;
    };
    let mut extra = JsonObject::new();
    if let Some(grant) = &card.project_grant {
        extra.insert("permissionProjectGrant".to_owned(), grant.as_str().into());
    }
    extra.insert("controls".to_owned(), card.controls.clone());
    let mut line = None;
    let mut left = false;
    let mut not_asked = false;
    let hold_env = HoldEnv {
        paths: env.paths.clone(),
        seams: env.seams.clone(),
        env: lookup,
    };
    run_hold(
        &mut HoldCall {
            agent: Agent::Muse,
            stdin: Stdin::Given(stdin),
            delegate: &mut || not_asked = true,
            emit: &mut |l| line = Some(l),
            deadline_at: Some(deadline_at),
            abandoned: Some(&mut || {
                left = left || gone();
                left
            }),
            stop: None,
            // Muse has no allow for the session alone; its one lasting allow is the project's, above.
            grant: Some(String::new()),
            detail: card.detail.clone(),
            card_extra: Some(extra),
            hold_id: None,
            request_id: random_uuid(),
            on_granted: None,
        },
        &hold_env,
    );
    trace_exit_event(&hold_env.paths, hold_env.seams.clock, 0);
    match line.as_deref().and_then(said) {
        Some(said) => Held::Said(said),
        None if left => Held::Gone,
        None if not_asked => Held::NotAsked,
        None => Held::NoAnswer,
    }
}

/// The same command and the same parts: an Allow for the whole command still stands.
fn same_command(a: &Approval, b: &Approval) -> bool {
    a.id == b.id
        && a.subject.command == b.subject.command
        && a.subject.stages.len() == b.subject.stages.len()
        && a.subject
            .stages
            .iter()
            .zip(&b.subject.stages)
            .all(|(x, y)| x.requirement == y.requirement && x.argv == y.argv)
}

/// Send the phone's Allow, and go on through the command's remaining parts: the card showed the whole command.
fn allow(
    connection: &mut Connection,
    approval: &Approval,
    choice: &str,
    now: UnixMillis,
) -> Result<(), MspError> {
    let mut requirement = approval.requirement.clone();
    let mut choice = choice.to_owned();
    for _ in 0..STAGES_MAX {
        match connection.decide(&approval.id, &requirement, &choice, None, now.0)? {
            Decided::Done => return Ok(()),
            Decided::NextStage => {}
        }
        let Some(next) = connection
            .pending()?
            .approvals
            .into_iter()
            .find(|a| a.id == approval.id)
        else {
            return Ok(());
        };
        // Not the command the card showed, or the same part again: the next card asks about it.
        if !same_command(approval, &next) || next.requirement == requirement {
            return Ok(());
        }
        let Some(offered) = choices(&next) else {
            return Ok(());
        };
        requirement = next.requirement;
        choice = offered.allow;
    }
    Ok(())
}

fn answer_approval(
    connection: &mut Connection,
    approval: &Approval,
    offered: &Choices,
    said: &Said,
    now: UnixMillis,
) -> Result<(), MspError> {
    match (said, &offered.always) {
        (Said::Always, Some(always)) => connection
            .decide(&approval.id, &approval.requirement, always, None, now.0)
            .map(|_| ()),
        (Said::Allow | Said::Always, _) => allow(connection, approval, &offered.allow, now),
        (Said::Deny(note), _) => connection
            .decide(
                &approval.id,
                &approval.requirement,
                &offered.deny,
                note.as_deref().filter(|_| offered.deny_takes_note),
                now.0,
            )
            .map(|_| ()),
        // An answer to a question is no answer to an approval.
        (Said::Answers(_), _) => Err(MspError::Shape),
    }
}

fn answer_question(
    connection: &mut Connection,
    asked: &UserInput,
    said: &Said,
    now: UnixMillis,
) -> Result<(), MspError> {
    match said {
        Said::Answers(input) => {
            let answers = answers(asked, input).ok_or(MspError::Shape)?;
            connection.answer(&asked.id, Some(&answers), None, now.0)
        }
        Said::Deny(note) => connection.answer(&asked.id, None, note.as_deref(), now.0),
        // A bare yes is no answer to a question.
        Said::Allow | Said::Always => Err(MspError::Shape),
    }
}

// ---- the hook -----------------------------------------------------------------------------------------

/// One process per session has its requests on the phone. Held until dropped; `None`: another one has it, and
/// it reads the whole list again before it leaves.
fn lock(env: &HookEnv, session: &SessionId) -> Option<File> {
    let path = muse_ask_lock_path(&env.paths.sessions_dir(), session);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    let file = fsx::new_file_mode(&mut options, MODE_OWNER_ONLY)
        .ok()?
        .open(&path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// How the whole visit ended, for the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visit {
    /// Nothing is waiting any more.
    Clear,
    /// Somebody still has to answer, in the terminal.
    NeedsYou,
    /// The session could not be attached to.
    NoAttach,
    /// The session is over: its `SessionEnd` hook retires the row.
    Ended,
}

#[derive(Serialize)]
struct AskTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    result: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'a str>,
}

fn trace(env: &HookEnv, session: &SessionId, result: &str, why: Option<MspError>) {
    env.trace.write(
        env.seams.clock.now(),
        &AskTrace {
            event: "muse-ask",
            session_id: session.as_str(),
            agent: Agent::Muse.as_str(),
            result,
            why: why.map(MspError::as_str),
        },
    );
}

/// `muse-ask`: one Notification, from Muse waiting to nobody waiting. Prints nothing.
pub fn run_ask(
    env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    raw: &str,
    parent_gone: &mut dyn FnMut() -> bool,
    hold_deadline_ms: f64,
) {
    let mut scratch = None;
    let Some(input) = MuseInput::parse(raw, &mut scratch) else {
        return;
    };
    crate::hook::stamp_liveness(env, Agent::Muse);
    // A kind this build does not know still means Muse is waiting: the list says for what.
    if input.hook_event_name.get() != Some("Notification") {
        return;
    }
    let Some(session) = input.session() else {
        return;
    };
    let Some(before) = hook::ready(env, &session) else {
        return;
    };
    // A row is made by a prompt only.
    let Some(record) = before.record.as_ref() else {
        return;
    };
    let now = env.seams.clock.now();
    if !hook::attach_known(Some(record)) {
        // The fallback hold has this request (approval.rs), or its time is over: then the terminal asks.
        if !crate::helper::nets::hold_prune::decision_hold_is_live(
            &env.paths.sessions_dir(),
            &session,
            now,
        ) {
            hook::emit(env, &before, &input, &session, MuseEvent::Attention, false);
        }
        return;
    }
    let Some(_lock) = lock(env, &session) else {
        trace(env, &session, "already-asking", None);
        return;
    };
    let was_done = record.last_event() == Some("done");
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(now.0 + hold_deadline_ms as i64);
    let (visit, asked) = visit(
        env,
        lookup,
        &session,
        input.cwd.get().unwrap_or(""),
        parent_gone,
        deadline_at,
    );
    // The row as it is now: the holds (and maybe other hooks) have written it since.
    let Some(after) = hook::ready(env, &session) else {
        return;
    };
    let event = match visit {
        Visit::NeedsYou => MuseEvent::Attention,
        Visit::NoAttach => {
            hook::set_attach(&env.paths.sessions_dir(), &session, false);
            MuseEvent::Attention
        }
        // A request of a finished turn's subagent: the row goes back to finished, not to working.
        Visit::Clear if asked && was_done => MuseEvent::Stop,
        Visit::Clear | Visit::Ended => return,
    };
    settle(env, &after, &input, &session, event, visit);
}

/// The row's last word after the visit, as the hook itself would say it.
fn settle(
    env: &HookEnv,
    ready: &Ready,
    input: &MuseInput<'_>,
    session: &SessionId,
    event: MuseEvent,
    visit: Visit,
) {
    // The Notification names whichever turn asked; the row's own turn is the one to finish.
    let turn = ready.record.as_ref().and_then(Record::turn_id);
    let own = MuseInput {
        hook_event_name: LenientStr(Some(
            if event == MuseEvent::Stop {
                "Stop"
            } else {
                "Notification"
            }
            .into(),
        )),
        turn_id: LenientStr(turn.map(Into::into)),
        cwd: LenientStr(input.cwd.get().map(Into::into)),
        model: LenientStr(input.model.get().map(Into::into)),
        ..MuseInput::default()
    };
    hook::emit(
        env,
        ready,
        &own,
        session,
        event,
        visit != Visit::NoAttach && hook::attach_known(ready.record.as_ref()),
    );
}

/// Attach, and answer request after request until none is left. The second value: was anything asked?
fn visit(
    env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    session: &SessionId,
    cwd: &str,
    parent_gone: &mut dyn FnMut() -> bool,
    deadline_at: UnixMillis,
) -> (Visit, bool) {
    let clock = env.seams.clock;
    let Ok(program) = find_program("muse", &lookup) else {
        trace(env, session, "no-program", None);
        return (Visit::NoAttach, false);
    };
    if !msp::attachable(&program, session) {
        trace(env, session, "not-attachable", None);
        return (Visit::NoAttach, false);
    }
    let mut connection = match Connection::open(&program, session, clock.now().0) {
        Ok(c) => c,
        Err(e) => {
            trace(env, session, "attach-failed", Some(e));
            return (Visit::NoAttach, false);
        }
    };
    let mut asked = false;
    for _ in 0..ROUNDS_MAX {
        let pending = match connection.pending() {
            Ok(p) => p,
            Err(MspError::Closed) => return (Visit::Ended, asked),
            Err(e) => {
                trace(env, session, "list-failed", Some(e));
                return (Visit::NeedsYou, asked);
            }
        };
        let first = pending
            .approvals
            .iter()
            .find_map(|a| {
                let offered = choices(a)?;
                let card = approval_card(a, &offered)?;
                Some((Request::Approval(a, offered), card))
            })
            .or_else(|| {
                pending
                    .questions
                    .iter()
                    .find_map(|q| Some((Request::Question(q), question_card(q)?)))
            });
        let Some((request, card)) = first else {
            let left = pending.unknown + pending.approvals.len() + pending.questions.len();
            let visit = if left == 0 {
                Visit::Clear
            } else {
                trace(env, session, "not-for-the-phone", None);
                Visit::NeedsYou
            };
            return (visit, asked);
        };
        asked = true;
        let held = hold(env, lookup, session, cwd, &card, deadline_at, &mut || {
            parent_gone() || connection.gone(request.id())
        });
        let said = match held {
            Held::Said(said) => said,
            Held::Gone if connection.is_closed() => return (Visit::Ended, asked),
            Held::Gone if parent_gone() => return (Visit::Ended, asked),
            Held::Gone => {
                trace(env, session, "answered-in-the-terminal", None);
                continue;
            }
            Held::NotAsked | Held::NoAnswer => return (Visit::NeedsYou, asked),
        };
        let now = clock.now();
        let sent = match &request {
            Request::Approval(a, offered) => {
                answer_approval(&mut connection, a, offered, &said, now)
            }
            Request::Question(q) => answer_question(&mut connection, q, &said, now),
        };
        match sent {
            Ok(()) => trace(env, session, "answered", None),
            Err(MspError::ALREADY_RESOLVED) => {
                trace(env, session, "answered-in-the-terminal", None);
            }
            Err(e) => {
                trace(env, session, "answer-failed", Some(e));
                return (Visit::NeedsYou, asked);
            }
        }
    }
    (Visit::NeedsYou, asked)
}

/// The request whose card is on the phone. Its id is the only one the answer can reach.
enum Request<'a> {
    Approval(&'a Approval, Choices),
    Question(&'a UserInput),
}

impl Request<'_> {
    fn id(&self) -> &str {
        match self {
            Request::Approval(a, _) => &a.id,
            Request::Question(q) => &q.id,
        }
    }
}
