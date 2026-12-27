//! One planned OpenCode frame, turned into the effects a hook produces, in a hook's order (the TypeScript
//! plugin's `send` and `postOcEvent`): seal the envelope, start the plan's full-text upload, write the
//! session record BEFORE anything is sent (`donePending` stamped pessimistically), check the helper,
//! stamp `last-hook-opencode`, POST, and only on a confirmed 2xx clear the done debt.
//!
//! THE POST IS DIRECT, NOT THE OUTBOX, exactly as the plugin's was: OpenCode's frames are a handful per
//! turn from a resident process, and the plugin's reducer must learn at once whether the phone saw a frame
//! (it retracts its identical-frame skip on a failure). Headers are the hook's, `x-cc-approvals` included.
//! A non-2xx is not triaged here (no gone strikes): the pairing is shared, and the hooks and the helper
//! own that lifecycle. A free pairing sends nothing and counts as delivered.

use std::borrow::Cow;
use std::sync::Arc;

use crate::agents::Agent;
use crate::agents::antigravity::inbox::{read_receipts, replies_object};
use crate::base::clock::{Clock, UnixMillis};
use crate::base::config::Config;
use crate::base::fsx;
use crate::base::json::{JsonObject, LenientStr};
use crate::base::paths::StatePaths;
use crate::base::tier;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::hook::plan::{HookEvent, OpPlan};
use crate::hook::run::{FullTextKind, start_full_text_upload};
use crate::hook::{HookInput, SealedFrame, seal_frame};
use crate::session::folder::FolderIdentity;
use crate::session::record::{
    Origin, Record, SessionOrigin, Track, mark_done_delivered_at, track_session_at,
};
use crate::session::{ConversationId, SessionId};
use crate::wire::blob::full_text_for_record;
use crate::wire::envelope::Op;
use crate::wire::relay::{self, Auth, RelayClient, Role};

use super::proto::{Extra, Frame, RequestNo, Send, SendAnswer};
use super::{Bridge, answer_text, write_line};

impl Bridge {
    /// Serve `send`: everything up to the POST here, on the loop (file writes and kernel calls, all
    /// short); the POST and what follows it on a task that answers when done.
    pub(super) fn send(&mut self, id: RequestNo, request: Send) {
        let refused = SendAnswer {
            id,
            delivered: false,
            sealed: false,
        };
        let Send { dir, frame, extra } = request;
        let Bridge {
            session,
            folders,
            paths,
            seams,
            ..
        } = self;
        let Some(session) = session.as_ref() else {
            write_line(&refused);
            return;
        };
        // Another agent's row under this id is never taken over (NOM-266, NOM-282): refused before anything is
        // sealed, uploaded or sent. `track_session_at` refuses the write too, but by then the frame was on its way.
        if Record::read(&paths.sessions_dir(), &frame.session)
            .is_some_and(|r| r.agent() != Some(Agent::OpenCode))
        {
            write_line(&refused);
            return;
        }
        let config = &session.config;
        let now = seams.clock.now();
        let extra = extra.map(|extra| extra_keys(&extra, paths, &frame.session, now));
        let folder = super::folder_of(folders, dir.as_deref());
        // There is no hook payload on this path — the frame IS the payload — so the input carries only
        // what the blob needs from one: the session id and the cwd the folder identity is pinned to.
        let input = HookInput {
            session_id: LenientStr(Some(Cow::Borrowed(frame.session.as_str()))),
            cwd: LenientStr(folder.cwd.as_deref().map(Cow::Borrowed)),
            ..HookInput::default()
        };
        let event = hook_event(
            &input,
            &session.machine,
            &frame,
            folder,
            extra.as_ref(),
            now,
        );
        // An unsealable frame reaches the phone exactly as little as a failed POST does.
        let Ok(Some(sealed)) = seal_frame(&event, &config.e2e_key) else {
            write_line(&refused);
            return;
        };
        // The WHOLE todo list, capped, parked on the record even when it fitted the blob: the only copy of
        // an OpenCode plan any frame the helper or the LAN feed REBUILDS has. The upload is gated on
        // something having been cut, and started before the event POST, joined after it.
        let plan_full = full_text_for_record(frame.plan.as_deref(), None);
        let upload = start_full_text_upload(
            paths,
            config,
            seams.clock,
            frame.session.as_str(),
            FullTextKind::Plan,
            full_text_for_record(
                frame.plan.as_deref(),
                sealed.frame.blob.fitted_plan.as_deref(),
            )
            .as_deref(),
            None,
        );
        let _ = track_session_at(
            &paths.sessions_dir(),
            &frame.session,
            &record(
                session,
                &frame,
                &sealed,
                plan_full.as_deref(),
                dir.as_deref(),
                seams.clock,
            ),
        );
        // The only on-disk proof this resident plugin is loaded and producing frames (`nomo status`).
        let stamp = paths.last_hook(Agent::OpenCode);
        let post = Post {
            paths: paths.clone(),
            clock: seams.clock,
            config: Arc::clone(config),
            session: frame.session,
            op: frame.op,
            envelope_json: sealed.envelope_json,
        };
        self.ensure_helper_trusted(now);
        let _ = fsx::atomic_write(&stamp, now.0.to_string().as_bytes(), None);
        let Some(client) = self.relay_client() else {
            write_line(&refused);
            return;
        };
        self.spawn_answer(async move {
            let delivered = post.deliver(&client).await;
            if let Some(upload) = upload {
                let _ = tokio::task::spawn_blocking(move || upload.join()).await;
            }
            answer_text(&SendAnswer {
                id,
                delivered,
                sealed: true,
            })
        });
    }
}

/// The frame as the hook pipeline's event (`buildEnvelope`'s arguments): the plan is the frame's own, the
/// folder the instance's pinned one, the free-text sub-status the `detail` seam.
fn hook_event<'a>(
    input: &'a HookInput<'a>,
    machine: &'a str,
    frame: &'a Frame,
    folder: &'a FolderIdentity,
    extra: Option<&'a JsonObject>,
    now: UnixMillis,
) -> HookEvent<'a> {
    HookEvent {
        input,
        agent: Agent::OpenCode,
        machine,
        title: frame.title.as_deref(),
        now,
        sent_done: false,
        started_at: Some(frame.started_at),
        turn_started_at: frame.turn_started_at,
        pin: Some(folder.as_pin()),
        model: frame.model.as_deref(),
        plan_override: Some(OpPlan {
            op: frame.op,
            prio: frame.prio,
            status: frame.status,
        }),
        attention_override: None,
        proposed_plan: frame.plan.as_deref(),
        dbg_override: None,
        detail_override: frame.detail.as_deref(),
        extra,
    }
}

/// 2.x: the append-last keys in their wire order, then the session's reply receipts (`replies`) last.
fn extra_keys(
    extra: &Extra,
    paths: &StatePaths,
    session: &SessionId,
    now: UnixMillis,
) -> JsonObject {
    let mut obj = match serde_json::to_value(extra) {
        Ok(serde_json::Value::Object(obj)) => obj,
        _ => JsonObject::new(),
    };
    let receipts = ConversationId::parse(session.as_str()).map_or_else(Vec::new, |conv| {
        read_receipts(&paths.sessions_dir(), &conv, now)
    });
    if !receipts.is_empty() {
        obj.insert("replies".to_owned(), replies_object(&receipts).into());
    }
    obj
}

/// The session record this frame goes with (`trackSession`), written BEFORE the frame leaves.
fn record<'a>(
    session: &'a super::Session,
    frame: &'a Frame,
    sealed: &'a SealedFrame,
    plan_full: Option<&'a str>,
    dir: Option<&'a str>,
    clock: Clock,
) -> Track<'a> {
    Track {
        // THE OPENCODE SERVER's pid: the helper reaps the row within ~5 s of that process dying.
        pid: session.hello.pid,
        machine: &session.machine,
        folder: &sealed.frame.folder,
        now: clock.now(),
        // No transcript: OpenCode's history is SQLite, and every reader guards an empty path.
        transcript: "",
        op: frame.op,
        prio: frame.prio,
        status: frame.status,
        blob: Some(&sealed.sealed),
        agent: Agent::OpenCode,
        plugin_version: PLUGIN_VERSION,
        session_started_at: Some(frame.started_at),
        turn_started_at: frame.turn_started_at,
        turn_id: None,
        title: frame.title.as_deref(),
        model: frame.model.as_deref(),
        pairing_id: Some(session.config.pairing_id.as_str()),
        pending_plan_picker: false,
        plan_picker_verification_pending: false,
        dbg: None,
        origin: Some(Origin::New(SessionOrigin {
            hook_event_name: "opencode",
            source: None,
            agent_id: None,
            agent_type: None,
            cwd: dir,
            ppid: session.hello.ppid,
            ppid_command: None,
        })),
        attention_kind: None,
        plan_full,
        awaiting_prompt: false,
        last_env_ts: None,
        // OpenCode sends its own outcome, sealed in the blob the record keeps.
        outcome: None,
        approvals: None,
    }
}

/// The POST and its bookkeeping, owned by the task that runs it.
struct Post {
    paths: StatePaths,
    clock: Clock,
    config: Arc<Config>,
    session: SessionId,
    op: Op,
    envelope_json: String,
}

impl Post {
    /// `postOcEvent` + `markDoneDelivered`: whether the relay took the frame (or nothing is owed).
    async fn deliver(self, client: &RelayClient) -> bool {
        let sessions = self.paths.sessions_dir();
        if tier::is_free_mode(&self.paths, self.clock.now()) {
            if self.op == Op::Done {
                let _ = mark_done_delivered_at(&sessions, &self.session, None);
            }
            return true;
        }
        let request = relay::event_request(
            &self.config.url,
            Auth {
                pairing_id: &self.config.pairing_id,
                pc_secret: &self.config.pc_secret,
            },
            &PluginVersion::current(),
            tier::local_approvals(&self.paths),
            Role::Hook,
            self.envelope_json,
        );
        let Ok(response) = client.send(&request).await else {
            return false;
        };
        let signal = tier::tier_signal(response.status, || Some(response.body_text().into_owned()));
        tier::apply_tier(&self.paths, signal, self.clock.now());
        if !(200..300).contains(&response.status) {
            return false;
        }
        let _ = fsx::atomic_write(
            &self.paths.last_send(),
            self.clock.now().0.to_string().as_bytes(),
            None,
        );
        if self.op == Op::Done {
            let _ = mark_done_delivered_at(&sessions, &self.session, None);
        }
        true
    }
}
