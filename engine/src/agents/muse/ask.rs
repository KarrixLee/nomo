//! Muse Code waits for a person: its Notification hook runs this, in the background (`async`), for as long as
//! the request is open. It attaches to the live session, reads what is pending, puts it on the phone as the
//! card the app already knows, and sends the phone's answer back for exactly that request. The dialog stays on
//! screen in the terminal the whole time: whoever answers first wins, and the other side's copy clears.
//!
//! WHAT MAY BE ANSWERED: a kind of request this build knows, with the choices Muse itself offered for it. An
//! unknown kind (and Computer Use's takeover, which needs eyes on the screen) only raises the yellow hand.
//!
//! A REQUEST THE PHONE DOES NOT GET (one of those, approvals paused, a free pairing, no network): the row says
//! "needs you", and the connection stays, waiting for Muse's own word that the request is over. Nothing is
//! asked again and again meanwhile. Then the row works, or is finished, again.
//!
//! IF ANYTHING HERE FAILS, the dialog in the terminal is untouched and the row says "needs you". The next
//! request tries to attach again.

use std::collections::HashSet;
use std::fs::{File, OpenOptions, TryLockError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::card::{Card, Choices, approval_card, choices, covered};
use super::hook::{self, MuseInput};
use super::msp::{self, Approval, Connection, Decided, MspError, Muse, Requirement, UserInput};
use super::question::{answers, question_card};
use crate::agents::Agent;
use crate::agents::cursor::UNKNOWN_OWNER_PID;
use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonObject, from_object_text, to_js_json};
use crate::base::jsstr::utf16_prefix;
use crate::base::program::find_muse;
use crate::hold::card::ExactCard;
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

/// A deny's note to the model, at most (Muse's own limit).
const FEEDBACK_MAX: usize = 500;
/// The text the hold puts in a deny the user wrote nothing for.
const NO_NOTE: &str = "Denied from phone";
/// Stages of one command answered by one Allow, at most.
const STAGES_MAX: usize = 32;
/// Looks at the list one process takes, a card each or a piece of news.
const ROUNDS_MAX: usize = 4096;
/// Answers in a row that Muse did not take before the terminal has the request alone.
const REFUSED_MAX: usize = 3;
/// How long the news behind a refused answer may take.
const REFUSED_NEWS: Duration = Duration::from_millis(300);
/// Another process that is just leaving frees the session within this.
const LOCK_TRIES: usize = 20;
const LOCK_PAUSE: Duration = Duration::from_millis(150);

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
                .map(|m| utf16_prefix(&m, FEEDBACK_MAX).into_owned()),
        ),
        "allow" => match (decision.input, decision.permissions) {
            (Some(input), _) if input.contains_key("answers") => Said::Answers(input),
            (_, Some(_)) => Said::Always,
            _ => Said::Allow,
        },
        _ => return None,
    })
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

/// Put `card` on the phone and wait, until `deadline_at` at most: then the card is taken back. `gone` is asked
/// about once a round.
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
    let extra = card.full();
    let mut line = None;
    let mut left = false;
    let mut late = false;
    let mut not_asked = false;
    let clock = env.seams.clock;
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
            // The hold's own deadline would leave the card on the phone.
            deadline_at: None,
            abandoned: Some(&mut || {
                late = late || clock.now() >= deadline_at;
                left = left || gone();
                late || left
            }),
            stop: None,
            // Muse has no allow for the session alone; its one lasting allow is the project's, above.
            grant: Some(String::new()),
            detail: card.detail.clone(),
            card_extra: Some(extra),
            exact: Some(ExactCard {
                // Cloned: the hold owns its texts, and the same card may be asked about again.
                summary: card.summary.clone(),
                less: card.less(),
            }),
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

/// The same command and the same parts: an Allow given for it still stands.
fn same_command(a: &Approval, b: &Approval) -> bool {
    a.id == b.id
        && a.raw_args == b.raw_args
        && a.subject.command == b.subject.command
        && a.subject.workspace_root == b.subject.workspace_root
        && a.subject.stages.len() == b.subject.stages.len()
        && a.subject
            .stages
            .iter()
            .zip(&b.subject.stages)
            .all(|(x, y)| x.requirement == y.requirement && x.argv == y.argv)
}

/// Send the phone's Allow, and go on through the parts the card said it covers (`covered`), no further.
fn allow(
    connection: &mut Connection,
    approval: &Approval,
    choice: &str,
    now: UnixMillis,
) -> Result<(), MspError> {
    let parts: Vec<&Requirement> = covered(approval);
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
        // Not the command the card showed, a part it did not name, or the same one again: the next card asks.
        if !same_command(approval, &next)
            || next.requirement == requirement
            || !parts.contains(&&next.requirement)
        {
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

/// Does Muse still offer the lasting choice the card was made from, word for word, for the same part of the same
/// command? The rule is saved for good, so the list is read again before it is chosen: a notice may be late.
fn still_offered(
    connection: &mut Connection,
    shown: &Approval,
    offered: &Choices,
) -> Result<(), MspError> {
    let pending = connection.pending()?.approvals;
    let now = pending
        .iter()
        .find(|a| a.id == shown.id)
        .ok_or(MspError::ALREADY_RESOLVED)?;
    let same = now.requirement == shown.requirement
        && same_command(shown, now)
        && choices(now).is_some_and(|c| c.always == offered.always);
    same.then_some(()).ok_or(MspError::Shape)
}

/// `rule`: did this card say what Always allow would save? Without that, Always is an Allow for this once.
fn answer_approval(
    connection: &mut Connection,
    approval: &Approval,
    offered: &Choices,
    rule: bool,
    said: &Said,
    now: UnixMillis,
) -> Result<(), MspError> {
    match (said, offered.always.as_ref().filter(|_| rule)) {
        (Said::Always, Some((always, _))) => {
            still_offered(connection, approval, offered)?;
            connection
                .decide(&approval.id, &approval.requirement, always, None, now.0)
                .map(|_| ())
        }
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

/// Does a `muse-ask` process have this session's requests right now? It says itself when nothing waits any more.
pub fn is_asking(env: &HookEnv, session: &SessionId) -> bool {
    OpenOptions::new()
        .write(true)
        .open(muse_ask_lock_path(&env.paths.sessions_dir(), session))
        .is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

/// One process per session has its requests on the phone. Held until dropped; `None`: another one has it, and
/// it hears of this request over its connection.
fn lock(env: &HookEnv, session: &SessionId) -> Option<File> {
    let path = muse_ask_lock_path(&env.paths.sessions_dir(), session);
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    let file = fsx::new_file_mode(&mut options, MODE_OWNER_ONLY)
        .ok()?
        .open(&path)
        .ok()?;
    // The one that has it may be on its way out, past its last look at the list.
    for _ in 0..LOCK_TRIES {
        if file.try_lock().is_ok() {
            return Some(file);
        }
        std::thread::sleep(LOCK_PAUSE);
    }
    None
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
    // A row is made by a prompt only.
    let Some(record) = hook::ready(env, &session).and_then(|r| r.record) else {
        return;
    };
    let now = env.seams.clock.now();
    if !hook::attaches(env) {
        // The fallback hold has a request on the phone (approval.rs), or its time is over: the terminal asks.
        if !crate::helper::nets::hold_prune::decision_hold_is_live(
            &env.paths.sessions_dir(),
            &session,
            now,
        ) {
            hook::needs_you(env, &input, &session, false);
        }
        return;
    }
    let Some(lock) = lock(env, &session) else {
        trace(env, &session, "already-asking", None);
        return;
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(now.0 + hold_deadline_ms as i64);
    let mut visit = Visit {
        env,
        lookup,
        session: &session,
        input: &input,
        parent_gone,
        deadline_at,
        terminal_only: HashSet::new(),
        refused: 0,
    };
    let end = visit.run(&record);
    match end {
        End::Clear => hook::after_request(env, &input, &session),
        End::NeedsYou => {
            let attach =
                hook::ready(env, &session).is_some_and(|r| hook::attach_known(r.record.as_ref()));
            hook::needs_you(env, &input, &session, attach);
        }
        End::NoAttach => hook::needs_you(env, &input, &session, false),
        End::Ended => {}
    }
    drop(lock);
    if matches!(end, End::Clear | End::Ended) {
        hook::say_noted_end(env, &input, &session);
    }
}

/// How the whole visit ended, for the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Nothing is waiting any more.
    Clear,
    /// Somebody still has to answer, in the terminal.
    NeedsYou,
    /// The session could not be attached to.
    NoAttach,
    /// The session is over: its `SessionEnd` hook (or the helper, for a Muse that is gone) retires the row.
    Ended,
}

/// One connection, from the first request to the last.
struct Visit<'a> {
    env: &'a HookEnv,
    lookup: &'a dyn Fn(&str) -> Option<String>,
    session: &'a SessionId,
    input: &'a MuseInput<'a>,
    parent_gone: &'a mut dyn FnMut() -> bool,
    deadline_at: UnixMillis,
    /// Requests the phone did not get, or whose answers Muse did not take. BOUND: one entry per round.
    terminal_only: HashSet<String>,
    /// Answers in a row that Muse did not take.
    refused: usize,
}

impl Visit<'_> {
    fn attach(&self, record: &Record) -> Option<Connection> {
        let (env, session) = (self.env, self.session);
        let Ok(program) = find_muse(&self.lookup) else {
            trace(env, session, "no-program", None);
            return None;
        };
        let muse = Muse {
            program: &program,
            folder: env.paths.root(),
        };
        if !msp::attachable(muse, session) {
            trace(env, session, "not-attachable", None);
            return None;
        }
        match Connection::open(muse, session, env.seams.clock.now().0) {
            Ok(connection) => {
                // The host of a session outlives its closed terminal, and would be waited on for a day.
                if let Some(pid) = record.pid().filter(|p| *p != UNKNOWN_OWNER_PID) {
                    connection.watch(pid);
                }
                hook::set_attach(env, session, true);
                Some(connection)
            }
            Err(e) => {
                trace(env, session, "attach-failed", Some(e));
                None
            }
        }
    }

    /// Attach, and answer request after request until none is left.
    fn run(&mut self, record: &Record) -> End {
        let Some(mut connection) = self.attach(record) else {
            return End::NoAttach;
        };
        for _ in 0..ROUNDS_MAX {
            let pending = match connection.pending() {
                Ok(p) => p,
                Err(MspError::Closed) => return End::Ended,
                Err(e) => {
                    trace(self.env, self.session, "list-failed", Some(e));
                    return End::NeedsYou;
                }
            };
            let waiting = pending.unknown + pending.approvals.len() + pending.questions.len();
            if waiting == 0 {
                return End::Clear;
            }
            let end = if let Some((request, card)) = self.first(&pending) {
                self.ask(&mut connection, &request, &card)
            } else {
                self.wait(&mut connection, pending_turn(&pending, self.session))
            };
            if let Some(end) = end {
                return end;
            }
        }
        End::NeedsYou
    }

    /// The first request the phone may answer, and its card.
    fn first<'p>(&self, pending: &'p msp::Pending) -> Option<(Request<'p>, Card)> {
        let folder = self.input.cwd.get().unwrap_or("");
        let approval = pending.approvals.iter().find_map(|a| {
            let offered = choices(a).filter(|_| !self.terminal_only.contains(&a.id))?;
            let card = approval_card(a, &offered, folder)?;
            Some((Request::Approval(a, offered), card))
        });
        approval.or_else(|| {
            pending.questions.iter().find_map(|q| {
                let card = question_card(q).filter(|_| !self.terminal_only.contains(&q.id))?;
                Some((Request::Question(q), card))
            })
        })
    }

    /// Everything that is left is the terminal's: say so, and wait for Muse's word that something changed.
    /// `turn`: the session's own turn that asks, which a goal may have begun without a word.
    fn wait(&mut self, connection: &mut Connection, turn: Option<&str>) -> Option<End> {
        hook::before_request(self.env, self.input, self.session, turn);
        hook::needs_you(self.env, self.input, self.session, true);
        let left = self.deadline_at.0 - self.env.seams.clock.now().0;
        let mut left = Duration::from_millis(u64::try_from(left).unwrap_or(0));
        trace(self.env, self.session, "left-to-the-terminal", None);
        loop {
            if (self.parent_gone)() {
                return Some(End::Ended);
            }
            let step = left.min(PARENT_CHECK);
            if connection.news(step) {
                break;
            }
            left -= step;
            if left.is_zero() {
                return Some(End::NeedsYou);
            }
        }
        connection.is_closed().then_some(End::Ended)
    }

    /// One card, and its answer. `None`: look at the list again.
    fn ask(
        &mut self,
        connection: &mut Connection,
        request: &Request<'_>,
        card: &Card,
    ) -> Option<End> {
        let (env, session) = (self.env, self.session);
        hook::before_request(env, self.input, session, request.own_turn(session));
        let folder = self.input.cwd.get().unwrap_or("");
        let parent_gone = &mut self.parent_gone;
        let held = hold(
            env,
            self.lookup,
            session,
            folder,
            card,
            self.deadline_at,
            &mut || parent_gone() || connection.gone(request.id(), request.approval()),
        );
        let said = match held {
            Held::Said(said) => said,
            Held::Gone if connection.is_closed() || parent_gone() => return Some(End::Ended),
            Held::Gone => {
                trace(env, session, "answered-in-the-terminal", None);
                return None;
            }
            Held::NotAsked | Held::NoAnswer => {
                self.terminal_only.insert(request.id().to_owned());
                return None;
            }
        };
        let now = env.seams.clock.now();
        let sent = match request {
            Request::Approval(a, offered) => {
                let rule = card.project.is_some();
                answer_approval(connection, a, offered, rule, &said, now)
            }
            Request::Question(q) => answer_question(connection, q, &said, now),
        };
        match sent {
            Ok(()) => {
                trace(env, session, "answered", None);
                self.refused = 0;
                return None;
            }
            Err(MspError::Closed) => return Some(End::Ended),
            Err(e) if e.settled() => trace(env, session, "answered-in-the-terminal", None),
            Err(e) => trace(env, session, "answer-failed", Some(e)),
        }
        // Somebody was faster, the request changed, or nobody knows: the list does. What is still in it gets a
        // new card, a few times.
        self.refused += 1;
        if self.refused > REFUSED_MAX {
            self.terminal_only.insert(request.id().to_owned());
            self.refused = 0;
        } else {
            connection.news(REFUSED_NEWS);
        }
        None
    }
}

/// How often a wait looks whether the Muse that asked is still there.
const PARENT_CHECK: Duration = Duration::from_secs(2);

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

    fn approval(&self) -> Option<&Approval> {
        match self {
            Request::Approval(a, _) => Some(a),
            Request::Question(_) => None,
        }
    }

    fn own_turn(&self, session: &SessionId) -> Option<&str> {
        match self {
            Request::Approval(a, _) => approval_turn(a),
            Request::Question(q) => question_turn(q, session),
        }
    }
}

/// The turn that asks, when Muse says so and it is not a subagent's.
fn approval_turn(asked: &Approval) -> Option<&str> {
    asked
        .turn
        .as_deref()
        .filter(|_| asked.subagent_origin.as_ref().is_none_or(Value::is_null))
}

/// The same for a question, which has no word about a subagent: it must name this very session as its owner.
fn question_turn<'a>(asked: &'a UserInput, session: &SessionId) -> Option<&'a str> {
    asked
        .turn
        .as_deref()
        .filter(|_| asked.session.as_deref() == Some(session.as_str()))
}

/// The session's own turn that is waiting, when one of the requests says so.
fn pending_turn<'a>(pending: &'a msp::Pending, session: &SessionId) -> Option<&'a str> {
    pending
        .approvals
        .iter()
        .find_map(approval_turn)
        .or_else(|| {
            pending
                .questions
                .iter()
                .find_map(|q| question_turn(q, session))
        })
}
