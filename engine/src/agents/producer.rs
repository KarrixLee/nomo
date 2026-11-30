//! The tail every non-Claude producer shares (Cursor, Devin, Antigravity: each `run*Hook` in
//! `core/{cursor,devin,antigravity}.ts` after its own plan): seal an ALLOW-LISTED input through the
//! pipeline's `seal_frame`, write the record before anything is sent, trace a create/retire, then
//! `ensure_helper` once and `send_hook_frame`. The plan, title, owner and every agent rule stay in the
//! agent's module; this is only the order of the shared pieces (plan 3.5 steps 7–10).

use serde::Serialize;

use super::Agent;
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::Config;
use crate::base::json::{JsonObject, LenientStr};
use crate::base::procs::Pid;
use crate::base::version::PLUGIN_VERSION;
use crate::helper::ownership::ensure_helper;
use crate::hook::plan::{HookEvent, OpPlan};
use crate::hook::{HookEnv, HookInput, seal_frame};
use crate::outbox::deliver::{SendEnv, SendMeta, send_hook_frame};
use crate::session::SessionId;
use crate::session::record::{Origin, Record, SessionOrigin, Track, track_session_at};
use crate::wire::envelope::{Op, next_envelope_ts};

/// One frame a producer has fully decided.
#[derive(Debug)]
pub struct Frame<'a> {
    pub agent: Agent,
    pub session: &'a SessionId,
    pub plan: OpPlan,
    /// The row as read before this event (`None`: this event creates it).
    pub record: Option<&'a Record>,
    /// The allow-listed blob input: the folder, and the event name only where the blob's detail needs it
    /// (Devin's `PostToolUse` seals "thinking"). Never the payload itself.
    pub cwd: Option<&'a str>,
    pub hook_event_name: Option<&'a str>,
    pub machine: &'a str,
    pub title: Option<&'a str>,
    pub model: Option<&'a str>,
    pub started_at: UnixMillis,
    pub turn_started_at: Option<UnixSeconds>,
    pub turn_id: Option<&'a str>,
    pub transcript: &'a str,
    pub pid: Pid,
    /// The origin event name written on create (and named in every frame's `event`, see [`send`]).
    pub origin_event: &'a str,
    /// The frame's `event` for the hand-over: `None` = the ROW's origin event for every frame (Cursor,
    /// Antigravity); Devin names the current event.
    pub send_event: Option<&'a str>,
    /// Append-last blob keys (Antigravity's `surface` and `replies`).
    pub extra: Option<&'a JsonObject>,
}

#[derive(Serialize)]
struct CreateTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    hook_event_name: &'a str,
    origin: &'a serde_json::Value,
}

#[derive(Serialize)]
struct RetireTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    reason: &'static str,
}

/// The record's origin: the stored one, else `{hook_event_name, cwd?, ppid}`.
fn origin_value(frame: &Frame<'_>, ppid: Pid) -> Option<serde_json::Value> {
    if let Some(existing) = frame.record.and_then(Record::origin) {
        return Some(existing.clone());
    }
    serde_json::to_value(SessionOrigin {
        hook_event_name: frame.origin_event,
        source: None,
        agent_id: None,
        agent_type: None,
        cwd: frame.cwd,
        ppid: ppid.0,
        ppid_command: None,
    })
    .ok()
}

/// The session trace: a `create` for a new row, a `retire` for an end.
fn trace_row(
    env: &HookEnv,
    frame: &Frame<'_>,
    origin: Option<&serde_json::Value>,
    origin_event: &str,
) {
    let now = env.seams.clock.now();
    if frame.record.is_none() {
        if let Some(o) = origin {
            env.trace.write(
                now,
                &CreateTrace {
                    event: "create",
                    session_id: frame.session.as_str(),
                    agent: frame.agent.as_str(),
                    hook_event_name: origin_event,
                    origin: o,
                },
            );
        }
    } else if frame.plan.op == Op::End {
        env.trace.write(
            now,
            &RetireTrace {
                event: "retire",
                session_id: frame.session.as_str(),
                agent: frame.agent.as_str(),
                reason: "hook op:end",
            },
        );
    }
}

/// What [`emit`] did, for the caller's own follow-ups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Emitted {
    /// Nothing went out (the frame could not be sealed).
    Nothing,
    Sent,
}

/// Seal, record, trace, hand over. `after_record` runs right behind the record write, before the trace
/// and the hand-over (Cursor patches its own keys there). Never fails.
pub fn emit(
    env: &HookEnv,
    config: &Config,
    frame: &Frame<'_>,
    after_record: impl FnOnce(),
) -> Emitted {
    let clock = env.seams.clock;
    let now = clock.now();
    // The envelope ts never at or below the last one this session sealed.
    let envelope_ts = next_envelope_ts(frame.record.and_then(Record::last_env_ts), now);
    let input = HookInput {
        session_id: LenientStr(Some(frame.session.as_str().into())),
        cwd: LenientStr(frame.cwd.map(Into::into)),
        hook_event_name: LenientStr(frame.hook_event_name.map(Into::into)),
        ..HookInput::default()
    };
    let event = HookEvent {
        input: &input,
        agent: frame.agent,
        machine: frame.machine,
        title: frame.title,
        now: envelope_ts,
        sent_done: false,
        started_at: Some(frame.started_at),
        turn_started_at: frame.turn_started_at,
        pin: frame.record.map(Record::folder_pin),
        model: frame.model,
        plan_override: Some(frame.plan),
        attention_override: None,
        proposed_plan: None,
        dbg_override: None,
        detail_override: None,
        extra: frame.extra,
    };
    let Ok(Some(sealed)) = seal_frame(&event, &config.e2e_key) else {
        return Emitted::Nothing;
    };
    let origin = origin_value(frame, env.hook_pid);
    // Best effort: a record that could not be written is traced by nobody, as in TypeScript.
    let _ = track_session_at(
        &env.paths.sessions_dir(),
        frame.session,
        &Track {
            pid: frame.pid,
            machine: frame.machine,
            folder: &sealed.frame.folder,
            now: clock.now(),
            transcript: frame.transcript,
            op: frame.plan.op,
            prio: frame.plan.prio,
            status: frame.plan.status,
            blob: Some(&sealed.sealed),
            agent: frame.agent,
            plugin_version: PLUGIN_VERSION,
            session_started_at: Some(frame.started_at),
            turn_started_at: frame.turn_started_at,
            turn_id: frame.turn_id,
            title: frame.title,
            pairing_id: Some(config.pairing_id.as_str()),
            model: frame.model,
            pending_plan_picker: false,
            plan_picker_verification_pending: false,
            dbg: None,
            origin: origin.as_ref().map(Origin::Existing),
            attention_kind: None,
            plan_full: None,
            awaiting_prompt: false,
            last_env_ts: Some(envelope_ts),
        },
    );
    after_record();
    // The frame's `event` is the ROW's origin event for every later frame, not the current one.
    let origin_event = origin
        .as_ref()
        .and_then(|o| o.get("hook_event_name"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    trace_row(env, frame, origin.as_ref(), origin_event);
    let helper = ensure_helper(&env.paths.watchdog_pid(), env.seams.skip_helper);
    let _ = send_hook_frame(
        &SendEnv {
            paths: &env.paths,
            seams: &env.seams,
            trace: &env.trace,
            uid: env.outbox_uid(),
        },
        config,
        &sealed.envelope(),
        &SendMeta {
            agent: frame.agent.as_str(),
            event: frame.send_event.unwrap_or(origin_event),
            helper: Some(&helper),
            queue_behind_session: false,
            stderr: false,
        },
        || {},
    );
    Emitted::Sent
}
