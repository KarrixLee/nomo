//! The tail every non-Claude producer shares (Cursor, Devin, Antigravity: each `run*Hook` in
//! `core/{cursor,devin,antigravity}.ts` after its own plan): seal an ALLOW-LISTED input through the
//! pipeline's `seal_frame`, write the record before anything is sent, trace a create/retire, then
//! `ensure_helper` once and `send_hook_frame`. The plan, title, owner and every agent rule stay in the
//! agent's module; this is only the order of the shared pieces (plan 3.5 steps 7–10).

use std::path::Path;

use serde::Serialize;

use super::Agent;
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::Config;
use crate::base::json::{JsonObject, LenientStr};
use crate::base::procs::Pid;
use crate::base::version::PLUGIN_VERSION;
use crate::helper::ownership::ensure_helper;
use crate::hook::plan::{HookEvent, OpPlan};
use crate::hook::run::{FullTextKind, start_full_text_upload};
use crate::hook::{HookEnv, HookInput, SealedFrame, seal_frame};
use crate::outbox::deliver::{SendEnv, SendMeta, send_hook_frame};
use crate::session::SessionId;
use crate::session::record::{Origin, Outcome, Record, SessionOrigin, Track, track_session_at};
use crate::wire::blob::full_text_for_record;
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
    /// How a done ended, for the record (Muse Code); its blob keys are the caller's, in `extra`.
    pub outcome: Option<Outcome>,
    /// Append-last blob keys (Antigravity's `surface` and `replies`).
    pub extra: Option<&'a JsonObject>,
    /// A plan that waits for the person (Muse Code). Shortened to fit; the whole one is kept on the record and,
    /// when it was cut, uploaded sealed.
    pub proposed_plan: Option<&'a str>,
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

/// The row alone, in the folder `dir`: sealed and written as [`emit`] does, and nothing is sent. For an agent
/// the app cannot draw yet.
pub fn keep(
    env: &HookEnv,
    config: &Config,
    frame: &Frame<'_>,
    dir: &Path,
    after_record: impl FnOnce(),
) {
    if record(env, config, frame, dir).is_some() {
        after_record();
    }
}

/// Seal, record, trace, hand over. `after_record` runs right behind the record write, before the trace
/// and the hand-over (Cursor patches its own keys there). Never fails.
pub fn emit(
    env: &HookEnv,
    config: &Config,
    frame: &Frame<'_>,
    after_record: impl FnOnce(),
) -> Emitted {
    let Some((sealed, origin)) = record(env, config, frame, &env.paths.sessions_dir()) else {
        return Emitted::Nothing;
    };
    after_record();
    // Started before the hand-over, in parallel with it, and joined at the end.
    let upload = start_full_text_upload(
        &env.paths,
        config,
        env.seams.clock,
        frame.session.as_str(),
        FullTextKind::Plan,
        full_text_for_record(
            frame.proposed_plan,
            sealed.frame.blob.fitted_plan.as_deref(),
        )
        .as_deref(),
        None,
    );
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
    if let Some(upload) = upload {
        let _ = upload.join();
    }
    Emitted::Sent
}

/// Seal one frame and write its row into `dir`. Returns the sealed frame and the row's origin.
fn record(
    env: &HookEnv,
    config: &Config,
    frame: &Frame<'_>,
    dir: &Path,
) -> Option<(SealedFrame, Option<serde_json::Value>)> {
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
        proposed_plan: frame.proposed_plan,
        dbg_override: None,
        detail_override: None,
        extra: frame.extra,
    };
    let sealed = seal_frame(&event, &config.e2e_key).ok().flatten()?;
    let origin = origin_value(frame, env.hook_pid);
    // Best effort: a record that could not be written is traced by nobody, as in TypeScript.
    let _ = track_session_at(
        dir,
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
            plan_full: full_text_for_record(frame.proposed_plan, None).as_deref(),
            awaiting_prompt: false,
            last_env_ts: Some(envelope_ts),
            outcome: frame.outcome,
            approvals: None,
        },
    );
    Some((sealed, origin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::config::{PairingId, PcSecret};
    use crate::base::fsx::testdir::TestDir;
    use crate::crypto::SymmetricKey;
    use crate::wire::blob::Status;
    use crate::wire::envelope::Prio;
    use serde_json::Value;

    /// A paired hook in a temp dir: the outbox forced on (the frame lands on disk, never on a network) and
    /// the helper never spawned.
    struct Rig {
        dir: TestDir,
        env: HookEnv,
        config: Config,
    }

    impl Rig {
        fn new(tag: &str) -> Self {
            let dir = TestDir::new(tag);
            let root = dir.path().to_string_lossy().into_owned();
            let lookup = |k: &str| match k {
                "NOMO_CC_DIR" => Some(root.clone()),
                "NOMO_OUTBOX" => Some("force".to_owned()),
                "NOMO_SKIP_WATCHDOG" => Some("1".to_owned()),
                _ => None,
            };
            let env = HookEnv::from_env(&lookup, Pid(std::process::id()));
            std::fs::create_dir_all(env.paths.sessions_dir()).unwrap();
            let config = Config {
                url: "http://127.0.0.1:9".to_owned(),
                pairing_id: PairingId::parse("0123456789abcdef0123456789abcdef").unwrap(),
                pc_secret: PcSecret::new("secret"),
                e2e_key: SymmetricKey::from_array([1; 32]),
                machine_name: None,
            };
            Rig { dir, env, config }
        }

        /// One Devin frame for `d1` over `record`, emitted.
        fn emit(&self, op: Op, record: Option<&Record>, event: &str) -> Emitted {
            let session = SessionId::parse("d1").unwrap();
            let frame = Frame {
                agent: Agent::Devin,
                session: &session,
                plan: OpPlan {
                    op,
                    prio: Prio::Normal,
                    status: if op == Op::End {
                        Status::Done
                    } else {
                        Status::Working
                    },
                },
                record,
                cwd: Some("/tmp/proj"),
                hook_event_name: Some(event),
                machine: "mac",
                title: Some("t"),
                model: None,
                started_at: UnixMillis(1_000),
                turn_started_at: None,
                turn_id: Some("p1"),
                transcript: "",
                pid: Pid(std::process::id()),
                origin_event: event,
                send_event: Some(event),
                outcome: None,
                extra: None,
                proposed_plan: None,
            };
            emit(&self.env, &self.config, &frame, || {})
        }

        fn record(&self) -> Record {
            Record::read(
                &self.env.paths.sessions_dir(),
                &SessionId::parse("d1").unwrap(),
            )
            .unwrap()
        }

        /// The session trace's `create`/`retire` lines.
        fn row_lines(&self) -> Vec<Value> {
            std::fs::read_to_string(self.env.paths.session_trace())
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|l| matches!(l["event"].as_str(), Some("create" | "retire")))
                .collect()
        }

        /// The envelope of every outbox frame for `op`.
        fn outbox_bodies(&self, op: &str) -> Vec<Value> {
            let mut bodies = Vec::new();
            for entry in std::fs::read_dir(self.env.paths.outbox_dir()).unwrap() {
                let path = entry.unwrap().path();
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if frame["op"] == op {
                    bodies.push(frame["body"].clone());
                }
            }
            bodies
        }
    }

    /// AG-199: the envelope ts is `nextEnvelopeTs(record, now)` (never at or below the last ts this session
    /// sealed), and that ONE value is both the sealed envelope's `ts` and the record's `lastEnvTs`.
    #[test]
    fn the_envelope_ts_and_the_records_last_env_ts_are_one_value() {
        let rig = Rig::new("producer-env-ts");
        assert_eq!(rig.emit(Op::Start, None, "UserPromptSubmit"), Emitted::Sent);
        // A last sealed ts ahead of the clock: the next frame must go strictly above it, not at `now`.
        let mut ahead = rig.record();
        let last = rig.env.seams.clock.now().0 + 600_000;
        ahead.set_value("lastEnvTs", last.into());
        assert_eq!(
            rig.emit(Op::Update, Some(&ahead), "PostToolUse"),
            Emitted::Sent
        );
        let bodies = rig.outbox_bodies("update");
        assert_eq!(bodies.len(), 1, "{}", rig.dir.path().display());
        assert_eq!(bodies[0]["ts"], last + 1, "the envelope ts");
        assert_eq!(
            rig.record().last_env_ts(),
            Some(UnixMillis(last + 1)),
            "the record's lastEnvTs"
        );
    }

    /// AG-309: the session trace gets a `create` (with the origin) for a new row and a `retire` with
    /// reason `hook op:end` for an end; a frame over an existing row that is not an end writes neither.
    #[test]
    fn create_and_retire_are_traced() {
        let rig = Rig::new("producer-trace");
        rig.emit(Op::Start, None, "UserPromptSubmit");
        let created = rig.row_lines();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["event"], "create");
        assert_eq!(created[0]["sessionId"], "d1");
        assert_eq!(created[0]["agent"], "devin");
        assert_eq!(created[0]["hook_event_name"], "UserPromptSubmit");
        assert_eq!(
            created[0]["origin"],
            serde_json::json!({"hook_event_name": "UserPromptSubmit", "cwd": "/tmp/proj", "ppid": std::process::id()})
        );
        rig.emit(Op::Update, Some(&rig.record()), "PostToolUse");
        assert_eq!(rig.row_lines().len(), 1, "an update traces no row change");
        rig.emit(Op::End, Some(&rig.record()), "SessionEnd");
        let lines = rig.row_lines();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            serde_json::json!({
                "ts": lines[1]["ts"], "pid": lines[1]["pid"],
                "event": "retire", "sessionId": "d1", "agent": "devin", "reason": "hook op:end",
            })
        );
    }
}
