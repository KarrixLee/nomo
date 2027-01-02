//! Muse Code's status hook: reading its payload, the state mapping, the owning process, the frame. It prints
//! nothing, always exits 0 and swallows every error.
//!
//! ```text
//!   Muse hook event                    → row status on the phone
//!   SessionStart                       not registered (only a prompt creates a row)
//!   UserPromptSubmit                   start (no row yet) / update · working; asks Muse whether this session
//!                                      can be attached to (ATTACH_KEY)
//!   PostToolUse / PostToolUseFailure   update · working, keep-alive ≤ every 15 s; clears a needs-attention
//!                                      row at once, unless ask.rs is at work on it (a tool beside it may end
//!                                      while Muse still waits); opens a turn nobody typed (see below)
//!   Notification                       ask.rs: the phone answers; needs-attention when it cannot
//!   PermissionRequest                  approval.rs: nothing, or the fallback hold
//!   Stop / StopFailure / Interrupt     done (`outcome`: absent / failed / interrupted; a limit or a refused
//!                                      sign-in adds its `stopCode`); a Stop whose message is a plan that
//!                                      waits for a go-ahead: needs-attention, with the plan
//!   SessionEnd                         end (row retired)
//! ```
//!
//! A GOAL (`/goal`) goes on by itself after a Stop: each of its turns has a new `turn_id`, fires no
//! `UserPromptSubmit` and ends with an ordinary Stop. So the first tool of a LATER turn opens it: the row works
//! again and takes that turn's id. Turn ids are v7 UUIDs, which sort by time, so an event of an older turn that
//! comes late changes nothing. A turn of a goal in which no tool runs is never seen starting.
//!
//! THE GOAL REMINDER runs between them under the same session id, with a later turn id and no `agent_id`. It
//! is known by its one tool, [`GOAL_REMINDER_TOOL`], and dropped. A subagent's events carry `agent_id`.
//!
//! A REQUEST AFTER STOP (a subagent that is still running) raises the yellow hand on a finished row;
//! [`AFTER_DONE_KEY`] remembers that, and the row is finished again once the request is over. Every frame of a
//! turn writes the record anew, without that note: a turn that began meanwhile is left alone. A turn that ends
//! while a request waits gets the same note ([`beside_a_request`]).
//!
//! A WAITING PLAN ([`PLAN_WAITS_KEY`]) is the end of its turn in everything but the phone's word for it: what
//! holds for a finished row holds for it too. The next frame of any kind takes it off the phone.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::msp::Muse;
use super::waiting_plan::waiting_plan;
use super::{AFTER_DONE_KEY, ATTACH_KEY, PLAN_SHOWN_KEY, PLAN_WAITS_KEY};
use crate::agents::antigravity::inbox;
use crate::agents::cursor::{KEEPALIVE_MS, UNKNOWN_OWNER_PID};
use crate::agents::owner::{Ancestor, ancestor_chain, argv0};
use crate::agents::{Agent, app_gate, hook_safe_id, producer};
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::{Config, load_config};
use crate::base::fsx;
use crate::base::json::{JsonObject, LenientStr};
use crate::base::paths::EnvLookup;
use crate::base::procs::Pid;
use crate::base::program::find_muse;
use crate::helper::ownership::ensure_helper;
use crate::hook::guards::session_hold_is_live;
use crate::hook::plan::OpPlan;
use crate::hook::{HookEnv, stamp_liveness};
use crate::session::marker::muse_ask_lock_path;
use crate::session::record::{Failure, FieldValue, Outcome, Record, record_path, turn_keys};
use crate::session::{ConversationId, SessionId};
use crate::wire::blob::{Status, full_text_for_record};
use crate::wire::envelope::{Op, Prio};

/// The one tool of the turn Muse runs by itself to ask whether a goal should go on.
pub const GOAL_REMINDER_TOOL: &str = "submit_reminder_decision";

/// The fields of a Muse hook payload Nomo reads (lenient, borrowed).
#[derive(Default, Deserialize)]
pub struct MuseInput<'a> {
    #[serde(borrow, default)]
    pub hook_event_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub session_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub turn_id: LenientStr<'a>,
    /// Present only on a subagent's own events.
    #[serde(borrow, default)]
    pub agent_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub cwd: LenientStr<'a>,
    #[serde(borrow, default)]
    pub model: LenientStr<'a>,
    #[serde(borrow, default)]
    pub prompt: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_input: Option<&'a RawValue>,
    /// Why a `StopFailure` ended the turn: a closed code, compared and never shown.
    #[serde(borrow, default)]
    pub error: LenientStr<'a>,
    /// What Muse said last, on a `Stop`. Only a plan that waits for an answer is used ([`waiting_plan`]).
    #[serde(borrow, default)]
    pub last_assistant_message: LenientStr<'a>,
}

/// The prompt, the tool's input and Muse's message are user content: `Debug` says only whether they are there.
impl std::fmt::Debug for MuseInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuseInput")
            .field("hook_event_name", &self.hook_event_name.get())
            .field("session_id", &self.session_id.get())
            .field("turn_id", &self.turn_id.get())
            .field("tool_name", &self.tool_name.get())
            .field("tool_input", &self.tool_input.map(|_| "<redacted>"))
            .field("prompt", &self.prompt.get().map(|_| "<redacted>"))
            .field(
                "last_assistant_message",
                &self.last_assistant_message.get().map(|_| "<redacted>"),
            )
            .finish_non_exhaustive()
    }
}

impl<'a> MuseInput<'a> {
    /// Parse hook stdin. Not a JSON object → `None`.
    pub fn parse(stdin: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        crate::base::json::from_object_text(stdin, scratch)
    }

    /// The session id when it has the conservative shape (it becomes a file name and an argument of `muse`).
    pub fn session(&self) -> Option<SessionId> {
        self.session_id
            .non_empty()
            .filter(|id| !id.starts_with('-'))
            .and_then(hook_safe_id)
    }

    pub fn subagent(&self) -> bool {
        self.agent_id.non_empty().is_some()
    }

    /// The plan this turn ended with, when it waits for a go-ahead.
    pub fn waiting_plan(&self) -> Option<&str> {
        self.last_assistant_message.get().and_then(waiting_plan)
    }
}

/// What a Muse hook event means to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuseEvent {
    Prompt,
    Tool,
    /// Muse waits for a person and nobody can be asked on the phone.
    Attention,
    Stop,
    Failed,
    Interrupted,
    End,
}

/// Classify one payload; anything unrecognised is ignored, never guessed into a state.
pub fn event_kind(input: &MuseInput<'_>) -> Option<MuseEvent> {
    Some(match input.hook_event_name.non_empty()? {
        "UserPromptSubmit" => MuseEvent::Prompt,
        "PostToolUse" | "PostToolUseFailure" => MuseEvent::Tool,
        "Notification" => MuseEvent::Attention,
        "Stop" => MuseEvent::Stop,
        "StopFailure" => MuseEvent::Failed,
        "Interrupt" => MuseEvent::Interrupted,
        "SessionEnd" => MuseEvent::End,
        _ => return None,
    })
}

/// What one event does to the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusePlan<'a> {
    pub plan: OpPlan,
    /// Epoch SECONDS: re-stamped by a new turn's prompt, else the cached anchor.
    pub turn_started_at: Option<UnixSeconds>,
    /// The turn the row is about: the last prompt's, or the later one a goal went on with.
    pub turn: Option<&'a str>,
}

/// Did turn `a` begin after turn `b`? Only for two v7 UUIDs (the time first); anything else says nothing.
pub fn later_turn(a: &str, b: &str) -> bool {
    let v7 = |id: &str| {
        id.len() == 36
            && id.bytes().enumerate().all(|(at, c)| match at {
                8 | 13 | 18 | 23 => c == b'-',
                14 => c == b'7',
                _ => c.is_ascii_digit() || matches!(c, b'a'..=b'f'),
            })
    };
    v7(a) && v7(b) && a > b
}

/// The state mapping, pure. ONLY A PROMPT CREATES A ROW.
pub fn plan<'a>(
    event: MuseEvent,
    input: &'a MuseInput<'a>,
    record: Option<&'a Record>,
    now: UnixMillis,
) -> Option<MusePlan<'a>> {
    let op_plan = |op, prio, status| OpPlan { op, prio, status };
    let working = op_plan(Op::Update, Prio::Normal, Status::Working);
    let named = input.turn_id.non_empty();
    if input.tool_name.get() == Some(GOAL_REMINDER_TOOL) {
        return None;
    }
    let Some(record) = record else {
        return (event == MuseEvent::Prompt && !input.subagent()).then_some(MusePlan {
            plan: op_plan(Op::Start, Prio::Normal, Status::Working),
            turn_started_at: Some(now.to_seconds()),
            turn: named,
        });
    };
    let turn = record.turn_id().filter(|t| !t.is_empty());
    let cached = record.turn_started_at();
    let done = is_done(record);
    let plan_waits = record.flag(PLAN_WAITS_KEY);
    // Either side unnamed: nothing says it is another turn.
    let another_turn = matches!((named, turn), (Some(a), Some(b)) if a != b);
    let later = matches!((named, turn), (Some(a), Some(b)) if later_turn(a, b));
    let carried = |plan| {
        Some(MusePlan {
            plan,
            turn_started_at: cached,
            turn,
        })
    };
    let finished = || {
        // A subagent's stop is not the turn's; a second Stop for a turn already reported done adds nothing
        // (unless a card went up over it: the phone shows that one, whatever the record says).
        // A waiting plan is still taken back by an Interrupt, a failure, or a later turn's end.
        let told = done
            && !record.done_pending()
            && !record.flag(AFTER_DONE_KEY)
            && !(plan_waits && (later || event != MuseEvent::Stop));
        if input.subagent() || (another_turn && !later) || told {
            return None;
        }
        Some(MusePlan {
            plan: if event == MuseEvent::Stop && input.waiting_plan().is_some() {
                op_plan(Op::Update, Prio::High, Status::NeedsAttention)
            } else {
                op_plan(Op::Done, Prio::Normal, Status::Done)
            },
            turn_started_at: cached,
            // A later turn in which no tool ran is over all the same.
            turn: if later { named } else { turn },
        })
    };
    match event {
        MuseEvent::Prompt if input.subagent() => None,
        // A message put into the running turn names that same turn: its clock goes on.
        MuseEvent::Prompt => Some(MusePlan {
            plan: working,
            turn_started_at: if done || another_turn || cached.is_none() {
                Some(now.to_seconds())
            } else {
                cached
            },
            turn: named.or(turn),
        }),
        MuseEvent::Tool if later && !input.subagent() => Some(MusePlan {
            plan: working,
            turn_started_at: Some(now.to_seconds()),
            turn: named,
        }),
        MuseEvent::Tool => {
            // The subagent's request is over, and its turn was before it: with a plan that still waits, or not.
            if input.subagent() && (!done || plan_waits) && record.flag(AFTER_DONE_KEY) {
                return carried(if plan_waits {
                    op_plan(Op::Update, Prio::High, Status::NeedsAttention)
                } else {
                    op_plan(Op::Done, Prio::Normal, Status::Done)
                });
            }
            if done {
                // Muse gives a turn that failed or was interrupted up for good: this is a tool ending late.
                if record.outcome().is_some() {
                    return None;
                }
                // The same turn went on after all (the helper's idle guess); anything else is a straggler.
                return (!input.subagent() && named.is_some() && named == turn)
                    .then(|| carried(working))
                    .flatten();
            }
            if another_turn && !input.subagent() {
                return None;
            }
            if record.last_event() != Some("needsAttention")
                && record.ts().is_some_and(|ts| now.0 - ts.0 < KEEPALIVE_MS)
            {
                return None;
            }
            carried(working)
        }
        // Whatever turn it is, a person is being waited for right now.
        MuseEvent::Attention => carried(op_plan(Op::Update, Prio::High, Status::NeedsAttention)),
        MuseEvent::Stop | MuseEvent::Failed | MuseEvent::Interrupted => finished(),
        MuseEvent::End => carried(op_plan(Op::End, Prio::Normal, Status::Done)),
    }
}

/// The session's owner out of the hook's ancestor chain (nearest first): the `muse` in the terminal. A session
/// that can be attached to runs in a host (`muse… serve …`) started by it, and that host may outlive its
/// closed terminal, so the host's own parent is taken when it is a `muse` too.
///
/// On Windows Muse's launcher is `muse.cmd`, which runs PowerShell, which runs `muse-bin-<version>.exe`
/// (Muse's installer, January 2027). That last one is the session, and the other two only wait for it.
pub fn owner_pid(chain: &[Ancestor]) -> Option<Pid> {
    let (at, args) = chain
        .iter()
        .enumerate()
        .find_map(|(at, a)| Some((at, muse_args(a.command.as_deref()?)?)))?;
    let host = args.split_whitespace().next() == Some("serve");
    let terminal = chain
        .get(at + 1)
        .filter(|a| host && a.command.as_deref().and_then(muse_args).is_some());
    terminal.or(chain.get(at)).map(|a| a.pid)
}

/// The arguments of a `muse` command line; `None` for another program.
fn muse_args(command: &str) -> Option<&str> {
    let (program, args) = program_and_args(command.trim_start());
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    (name == "muse" || name.starts_with("muse-bin")).then_some(args)
}

/// A command line's program and the rest. On Windows its path may have spaces in it, with or without quotes
/// around it (`C:\Users\John Doe\…\muse.exe serve`): then it ends at its `.exe`.
fn program_and_args(command: &str) -> (&str, &str) {
    for quote in ['"', '\''] {
        if let Some(parts) = command
            .strip_prefix(quote)
            .and_then(|c| c.split_once(quote))
        {
            return parts;
        }
    }
    let first = argv0(command);
    let windows = first.get(1..3) == Some(":\\") || first.starts_with("\\\\");
    let whole = command
        .to_ascii_lowercase()
        .match_indices(".exe")
        .map(|(at, exe)| at + exe.len())
        .find(|end| {
            command
                .get(*end..)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
        .and_then(|end| command.split_at_checked(end))
        // `C:\vim C:\muse.exe` is two paths.
        .filter(|(program, _)| {
            windows && !program.contains(" \\\\") && program.matches(':').count() < 2
        });
    whole.unwrap_or_else(|| command.split_at(first.len()))
}

/// What the phone may offer on this session. A reply and an Interrupt need a session that can be attached to.
pub fn controls(attach: bool) -> serde_json::Value {
    if attach {
        serde_json::json!(["reply", "interrupt", "denyNote"])
    } else {
        serde_json::json!(["denyNote"])
    }
}

/// `muse attach` exists on macOS and Linux only. Elsewhere a request is answered through the held
/// `PermissionRequest` hook (`approval.rs`), and nowhere else. (`NOMO_TEST_PLATFORM=win32`: a case that plays
/// Windows on another system.)
pub fn attaches(env: &HookEnv) -> bool {
    cfg!(unix) && env.seams.test_platform.as_deref() != Some("win32")
}

/// Can this row's Muse be attached to, as far as the last look at it knows?
pub fn attach_known(record: Option<&Record>) -> bool {
    record.is_some_and(|r| r.flag(ATTACH_KEY))
}

/// A paired computer, an app that can draw Muse, and a row that is not another agent's.
pub struct Ready {
    pub config: Config,
    pub record: Option<Record>,
    /// The app can draw this row. If not, it is kept in `sessions-waiting/` and nothing is sent: it counts in
    /// "coding now", and appears once the app says that it knows Muse (`helper/waiting.rs`).
    shown: bool,
}

impl std::fmt::Debug for Ready {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ready")
            .field("record", &self.record.is_some())
            .finish_non_exhaustive()
    }
}

/// The gates every Muse hook passes before it does anything for the phone.
pub fn ready(env: &HookEnv, session: &SessionId) -> Option<Ready> {
    row(env, session).filter(|r| r.shown)
}

/// [`ready`], and for a row the app cannot draw yet too.
fn row(env: &HookEnv, session: &SessionId) -> Option<Ready> {
    let config = load_config(&env.paths)?;
    let shown = app_gate::open(&env.paths, &config.pairing_id, Agent::Muse);
    if !shown {
        // The phone says so in a command, which only a running helper can receive.
        let _ = ensure_helper(&env.paths.watchdog_pid(), env.seams.skip_helper);
    }
    let (sessions, waiting) = (env.paths.sessions_dir(), env.paths.sessions_waiting_dir());
    let (own, other) = if shown {
        (sessions, waiting)
    } else {
        (waiting, sessions)
    };
    // In the other folder until the helper's next look at the two.
    let record = Record::read(&own, session).or_else(|| Record::read(&other, session));
    if record
        .as_ref()
        .is_some_and(|r| r.agent_literal() != Some(Agent::Muse.as_str()))
    {
        return None;
    }
    Some(Ready {
        config,
        record,
        shown,
    })
}

/// One hook invocation, start to finish.
pub fn run_hook(env: &HookEnv, lookup: &impl EnvLookup, raw: &str) {
    let mut scratch = None;
    let Some(input) = MuseInput::parse(raw, &mut scratch) else {
        return;
    };
    stamp_liveness(env, Agent::Muse);
    let (Some(event), Some(session)) = (event_kind(&input), input.session()) else {
        return;
    };
    let sessions = env.paths.sessions_dir();
    if event == MuseEvent::End {
        fsx::remove_if_present(&muse_ask_lock_path(&sessions, &session));
    }
    let ready = row(env, &session);
    if event == MuseEvent::End {
        // Whatever the app knows: an ended session must not come back out of it (`helper/waiting.rs`).
        fsx::remove_if_present(&record_path(&env.paths.sessions_waiting_dir(), &session));
    }
    let Some(ready) = ready else {
        return;
    };
    if event == MuseEvent::End && !ready.shown {
        // Not moved yet since the app last knew Muse. Nothing may be sent about it now.
        if Record::read(&sessions, &session)
            .is_some_and(|r| r.agent_literal() == Some(Agent::Muse.as_str()))
        {
            fsx::remove_if_present(&record_path(&sessions, &session));
        }
        return;
    }
    if beside_a_request(env, &ready, &input, &session, event) {
        return;
    }
    // Asked once per prompt, while Muse is not waiting for a tool: this turn's requests then know who answers.
    let attach = if event == MuseEvent::Prompt && !input.subagent() {
        can_attach(env, lookup, &session)
    } else {
        attach_known(ready.record.as_ref())
    };
    emit(env, &ready, &input, &session, event, attach);
}

/// Is a request of this session being handled, on the phone or as "needs you"? The process that has it says itself
/// when nothing waits any more ([`after_request`]).
fn has_request(env: &HookEnv, session: &SessionId) -> bool {
    super::ask::is_asking(env, session) || card_is_up(env, session)
}

fn card_is_up(env: &HookEnv, session: &SessionId) -> bool {
    session_hold_is_live(&env.paths.sessions_dir(), session, env.seams.clock.now())
}

/// Muse waits for a person while something else happens: another tool or a subagent's ends, a message joins the
/// running turn, or a turn ends with a subagent's request still open (the row's own turn, or a later one a goal
/// went on with, whose tools were held back too). None of it may be said now: any frame that is not the card's
/// own takes the card off the phone. A turn's end is noted, and said after the request.
/// An Interrupt, a failure, a new turn's prompt and the session's end are never held back: they end the request.
fn beside_a_request(
    env: &HookEnv,
    ready: &Ready,
    input: &MuseInput<'_>,
    session: &SessionId,
    event: MuseEvent,
) -> bool {
    let rows_turn = ready.record.as_ref().and_then(Record::turn_id);
    let named = input.turn_id.get().filter(|_| !input.subagent());
    let own_turn = named.is_some() && named == rows_turn;
    let ends = named
        .filter(|_| input.tool_name.get() != Some(GOAL_REMINDER_TOOL))
        .filter(|t| own_turn || rows_turn.is_some_and(|own| later_turn(t, own)));
    match event {
        MuseEvent::Tool => has_request(env, session),
        MuseEvent::Prompt => own_turn && has_request(env, session),
        MuseEvent::Stop => ends.is_some_and(|turn| {
            has_request(env, session) && {
                let sessions = env.paths.sessions_dir();
                note_end(&sessions, session, turn, input.waiting_plan());
                // Over in this very moment, and perhaps before the note: then it is said here.
                has_request(env, session)
            }
        }),
        _ => false,
    }
}

/// Does Muse's host offer to be attached to, for this session?
fn can_attach(env: &HookEnv, lookup: &impl EnvLookup, session: &SessionId) -> bool {
    attaches(env)
        && find_muse(lookup).is_ok_and(|program| {
            let muse = Muse {
                program: &program,
                folder: env.paths.root(),
            };
            super::msp::attachable(muse, session)
        })
}

/// Plan `event` against the row, and send its frame.
pub fn emit(
    env: &HookEnv,
    ready: &Ready,
    input: &MuseInput<'_>,
    session: &SessionId,
    event: MuseEvent,
    attach: bool,
) {
    let now = env.seams.clock.now();
    let record = ready.record.as_ref();
    let Some(plan) = plan(event, input, record, now) else {
        return;
    };
    let sessions = env.paths.sessions_dir();
    let machine = env.machine(ready.config.machine_name.as_deref());
    let own_title = input
        .prompt
        .get()
        .and_then(crate::agents::title::display_title_from_user_text);
    let title = record
        .and_then(Record::title)
        .filter(|t| !t.is_empty())
        .or(own_title.as_deref());
    let pid = record.and_then(Record::pid).unwrap_or_else(|| {
        owner_pid(&ancestor_chain(env))
            .filter(|p| crate::base::procs::alive(*p))
            .unwrap_or(UNKNOWN_OWNER_PID)
    });
    let name = input.hook_event_name.non_empty().unwrap_or("");
    let outcome = outcome(event, input);
    // A closed session takes no message: its last frame says so, and the next `start` says what works again.
    let reachable = attach && event != MuseEvent::End;
    let extra = extra_keys(&sessions, session, outcome, reachable, now);
    let after_done = event == MuseEvent::Attention
        && record.is_some_and(|r| is_done(r) || r.flag(AFTER_DONE_KEY));
    let earlier_plan = record.and_then(noted_plan);
    let waiting_plan = match event {
        MuseEvent::Stop => input.waiting_plan(),
        MuseEvent::Tool => earlier_plan,
        _ => None,
    }
    .filter(|_| plan.plan.status == Status::NeedsAttention);
    // A request is asked about while a plan waits: the plan is kept for after it.
    let kept_plan = earlier_plan.filter(|_| event == MuseEvent::Attention);
    let frame = producer::Frame {
        agent: Agent::Muse,
        session,
        plan: plan.plan,
        record,
        cwd: input.cwd.non_empty(),
        hook_event_name: Some(name),
        machine: &machine,
        title,
        model: input.model.non_empty().or(record.and_then(Record::model)),
        started_at: record.and_then(Record::session_started_at).unwrap_or(now),
        turn_started_at: plan.turn_started_at,
        turn_id: plan.turn,
        transcript: "",
        pid,
        origin_event: name,
        send_event: Some(name),
        outcome,
        extra: Some(&extra),
        proposed_plan: waiting_plan,
    };
    let notes = [
        (ATTACH_KEY, attach),
        (AFTER_DONE_KEY, after_done),
        (PLAN_WAITS_KEY, waiting_plan.is_some()),
        (PLAN_SHOWN_KEY, waiting_plan.is_some()),
    ];
    let after = |dir: &std::path::Path| {
        set_notes(dir, session, &notes);
        if kept_plan.is_some() {
            keep_plan(dir, session, kept_plan);
        }
        if plan.plan.op == Op::Start {
            turn_is_open(dir, session);
        }
    };
    if ready.shown {
        producer::emit(env, &ready.config, &frame, || after(&sessions));
    } else {
        let waiting = env.paths.sessions_waiting_dir();
        producer::keep(env, &ready.config, &frame, &waiting, || after(&waiting));
    }
}

/// Is the row's turn over? Also when it ended with a plan that waits.
fn is_done(record: &Record) -> bool {
    record.op() == Some(Op::Done)
        || record.last_event() == Some("done")
        || record.flag(PLAN_WAITS_KEY)
}

/// Keep (or withdraw) this row's own notes, which the frame just written knows nothing of.
fn set_notes(sessions: &std::path::Path, session: &SessionId, notes: &[(&str, bool)]) {
    let Some(mut record) = Record::read(sessions, session) else {
        return;
    };
    let mut changed = false;
    for (key, value) in notes {
        if record.flag(key) != *value {
            record.set_value(key, (*value).into());
            changed = true;
        }
    }
    if changed {
        // Best effort: without them the phone offers less, and a finished row may read "working" for a while.
        let _ = record.write(sessions, session);
    }
}

/// The whole plan that waits, as the row's record keeps it.
fn noted_plan(record: &Record) -> Option<&str> {
    record.plan_full().filter(|_| record.flag(PLAN_WAITS_KEY))
}

/// Note the plan that waits, or that none does any more.
fn note_plan(record: &mut Record, plan: Option<&str>) {
    let plan = full_text_for_record(plan, None);
    record.patch(&[
        (PLAN_WAITS_KEY, FieldValue::Bool(plan.is_some())),
        (
            "planFull",
            plan.as_deref().map_or(FieldValue::Absent, FieldValue::Text),
        ),
    ]);
}

fn keep_plan(dir: &std::path::Path, session: &SessionId, plan: Option<&str>) {
    if let Some(mut record) = Record::read(dir, session) {
        note_plan(&mut record, plan);
        // Best effort: without it the row reads "done" after the request.
        let _ = record.write(dir, session);
    }
}

/// `turn` ended while a request waits: the row is about it from now on, and is finished after the request. The
/// `plan` it ended with is kept for then ([`say`]), and an earlier turn's waits no more.
fn note_end(sessions: &std::path::Path, session: &SessionId, turn: &str, plan: Option<&str>) {
    if let Some(mut record) = Record::read(sessions, session) {
        record.set_value("turnId", turn.into());
        record.set_value(AFTER_DONE_KEY, true.into());
        note_plan(&mut record, plan);
        // Best effort: without it the row works until the helper's idle guess.
        let _ = record.write(sessions, session);
    }
}

/// A new row reads "just opened", but Muse's begins with a prompt: its turn runs, and counts in "coding now".
fn turn_is_open(dir: &std::path::Path, session: &SessionId) {
    if let Some(mut record) = Record::read(dir, session) {
        record.set_value("lastEvent", "working".into());
        // Best effort: without it the row counts from its first tool on.
        let _ = record.write(dir, session);
    }
}

/// What the last try to attach found.
pub fn set_attach(env: &HookEnv, session: &SessionId, attach: bool) {
    set_notes(&env.paths.sessions_dir(), session, &[(ATTACH_KEY, attach)]);
}

// ---- around one request (ask.rs, approval.rs) ---------------------------------------------------------

/// The row's own event, as the hook itself would say it: about the row's turn, or about `turn`.
fn say(
    env: &HookEnv,
    ready: &Ready,
    input: &MuseInput<'_>,
    session: &SessionId,
    event: MuseEvent,
    turn: Option<&str>,
) {
    let name = match event {
        MuseEvent::Stop => "Stop",
        MuseEvent::Attention => "Notification",
        _ => "PostToolUse",
    };
    let turn = turn.or_else(|| ready.record.as_ref().and_then(Record::turn_id));
    let plan = ready
        .record
        .as_ref()
        .filter(|_| event == MuseEvent::Stop)
        .and_then(noted_plan);
    let own = MuseInput {
        hook_event_name: LenientStr(Some(name.into())),
        turn_id: LenientStr(turn.map(Into::into)),
        cwd: LenientStr(input.cwd.get().map(Into::into)),
        model: LenientStr(input.model.get().map(Into::into)),
        last_assistant_message: LenientStr(plan.map(Into::into)),
        ..MuseInput::default()
    };
    let attach = attach_known(ready.record.as_ref());
    emit(env, ready, &own, session, event, attach);
}

/// Before a card goes up. `turn`: the turn that asks, when it is the session's own and not a subagent's; one
/// that began after the row's is opened first. A row that is finished all the same is noted as such.
pub fn before_request(
    env: &HookEnv,
    input: &MuseInput<'_>,
    session: &SessionId,
    turn: Option<&str>,
) {
    let Some(ready) = ready(env, session) else {
        return;
    };
    let Some(record) = ready.record.as_ref() else {
        return;
    };
    let later = turn.filter(|t| record.turn_id().is_some_and(|own| later_turn(t, own)));
    if later.is_some() {
        say(env, &ready, input, session, MuseEvent::Tool, later);
    } else if is_done(record) {
        set_notes(
            &env.paths.sessions_dir(),
            session,
            &[(AFTER_DONE_KEY, true)],
        );
    }
}

/// Nothing waits for a person any more: a finished row is finished again, a yellow one works.
pub fn after_request(env: &HookEnv, input: &MuseInput<'_>, session: &SessionId) {
    // Another request of the session has its card up (two hooks at once on Windows): that one's end says it.
    if card_is_up(env, session) {
        return;
    }
    let Some(ready) = ready(env, session) else {
        return;
    };
    let Some(record) = ready.record.as_ref() else {
        return;
    };
    let event = if record.flag(AFTER_DONE_KEY) {
        MuseEvent::Stop
    } else if record.last_event() == Some("needsAttention") && !record.flag(PLAN_SHOWN_KEY) {
        MuseEvent::Tool
    } else {
        return;
    };
    say(env, &ready, input, session, event, None);
}

/// The turn ended just as the last request did, too late for [`after_request`]: say it, unless the next request is
/// being handled already.
pub fn say_noted_end(env: &HookEnv, input: &MuseInput<'_>, session: &SessionId) {
    let noted = || {
        ready(env, session)
            .and_then(|r| r.record)
            .is_some_and(|r| r.flag(AFTER_DONE_KEY))
    };
    if noted() && !has_request(env, session) {
        after_request(env, input, session);
    }
}

/// Somebody has to answer in the terminal. Said once, and again only when the phone's buttons change
/// (`attach`: can this session be attached to?).
pub fn needs_you(env: &HookEnv, input: &MuseInput<'_>, session: &SessionId, attach: bool) {
    let Some(before) = ready(env, session) else {
        return;
    };
    let Some(record) = before.record.as_ref() else {
        return;
    };
    let known = attach_known(Some(record));
    // "Needs you" about a plan says nothing of a request that comes after it.
    let said = record.last_event() == Some("needsAttention") && !record.flag(PLAN_SHOWN_KEY);
    if said && known == attach {
        return;
    }
    if known != attach {
        set_attach(env, session, attach);
    }
    if let Some(now) = ready(env, session) {
        say(env, &now, input, session, MuseEvent::Attention, None);
    }
}

/// How the turn ended, when it did not just finish.
fn outcome(event: MuseEvent, input: &MuseInput<'_>) -> Option<Outcome> {
    match event {
        MuseEvent::Failed => Some(Outcome::Failed(Failure::of_code(input.error.get()))),
        MuseEvent::Interrupted => Some(Outcome::Interrupted),
        _ => None,
    }
}

/// The append-last blob keys: how the turn ended, what the phone may do, what became of its messages.
fn extra_keys(
    sessions: &std::path::Path,
    session: &SessionId,
    outcome: Option<Outcome>,
    attach: bool,
    now: UnixMillis,
) -> JsonObject {
    let mut extra = turn_keys(outcome, None);
    extra.insert("controls".to_owned(), controls(attach));
    if let Some(conv) = ConversationId::parse(session.as_str()) {
        let replies = inbox::replies_object(&inbox::read_receipts(sessions, &conv, now));
        if !replies.is_empty() {
            extra.insert("replies".to_owned(), replies.into());
        }
    }
    extra
}
