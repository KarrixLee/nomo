//! The Codex notify backstop (`entries/codex-notify.ts`): Codex's `notify` channel runs a program with ONE
//! trailing JSON argument on turn completion, a separate and stable channel that still fires when the
//! lifecycle hooks do not (openai/codex#16430, #30835). An `agent-turn-complete` becomes a Stop through
//! the same composer, record writer and seal the hooks use.
//!
//! DEDUPE: a record showing a sent Stop (or a Plan completion delegated to the helper) means the hooks
//! work for this turn, and the backstop stays silent; with NO record (the hooks never fired) it still
//! sends a best-effort completion. Like the hooks: nothing on stdout, exit 0, a 2-second network ceiling.
//!
//! Current behaviour copied on purpose (facts "Traps" 13): `ts` is the raw clock (not the rising
//! envelope stamp), the upload is always direct (no outbox), and it takes no part in gone strikes,
//! `updatePending` or the teardown line.

use std::borrow::Cow;
use std::time::Duration;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::plan::{HookEvent, OpPlan};
use super::run::{session_origin, trace_plan_picker};
use super::{HookEnv, HookInput, seal_frame};
use crate::agents::Agent;
use crate::agents::codex::plan_picker::{self, PickerState};
use crate::agents::codex::rollout::{self, is_skill_invocation};
use crate::agents::title::clean_prompt_title;
use crate::base::config::load_config;
use crate::base::fsx;
use crate::base::json::{LenientStr, from_json_text, from_object_text};
use crate::base::jsstr::{collapse_js_whitespace, js_trim};
use crate::base::procs::redact_command_line;
use crate::base::tier;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::helper::ownership::ensure_helper;
use crate::session::SessionId;
use crate::session::record::{
    Origin, Record, Track, mark_done_delivered_at, track_session_at, turn_keys,
};
use crate::wire::blob::{
    DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug, Status,
    format_plan_picker_debug, full_text_for_record,
};
use crate::wire::envelope::{AttentionKind, Op, Prio};
use crate::wire::relay::{self, Auth};

/// The notify payload (verified on codex-cli 0.142.5, legacy notify path):
/// `{"type":"agent-turn-complete","thread-id","turn-id","cwd","client","input-messages":[…],…}`. Any
/// program that can run Codex's notify reaches this parser.
#[derive(Debug, Deserialize)]
pub struct NotifyPayload<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LenientStr<'a>,
    #[serde(rename = "thread-id", borrow, default)]
    thread_id: LenientStr<'a>,
    #[serde(rename = "turn-id", borrow, default)]
    turn_id: LenientStr<'a>,
    #[serde(borrow, default)]
    cwd: LenientStr<'a>,
    #[serde(rename = "input-messages", borrow, default)]
    input_messages: Option<&'a RawValue>,
}

impl<'a> NotifyPayload<'a> {
    /// The payload when the text is a JSON object; `scratch` holds a repaired copy when needed.
    pub fn parse(raw: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        from_object_text(raw, scratch)
    }

    /// `synthStopInput`: an `agent-turn-complete` with a non-empty `thread-id` as the Stop-hook input the
    /// composer reads (`thread-id` → `session_id`); `None` for anything else.
    pub fn stop_input(&self) -> Option<HookInput<'a>> {
        if self.kind.get() != Some("agent-turn-complete") {
            return None;
        }
        self.thread_id.non_empty()?;
        Some(HookInput {
            session_id: self.thread_id.clone(),
            hook_event_name: LenientStr(Some(Cow::Borrowed("Stop"))),
            cwd: self.cwd.clone(),
            turn_id: self.turn_id.clone(),
            ..HookInput::default()
        })
    }

    /// `notifyFallbackTitle`: the first usable input message (skipping empty, `<…>` command artifacts and
    /// `[$…`/`[@…` skill invocations), cleaned like a first prompt.
    pub fn fallback_title(&self) -> Option<String> {
        let mut scratch = None;
        let messages: Vec<&RawValue> = from_json_text(self.input_messages?.get(), &mut scratch)?;
        messages.iter().find_map(|m| {
            let mut m_scratch = None;
            let text = m
                .get()
                .starts_with('"')
                .then(|| from_json_text::<String>(m.get(), &mut m_scratch))
                .flatten()?;
            let collapsed = collapse_js_whitespace(&text);
            let cleaned = js_trim(&collapsed);
            (!cleaned.is_empty() && !cleaned.starts_with('<') && !is_skill_invocation(cleaned))
                .then(|| clean_prompt_title(cleaned))
        })
    }
}

/// Should the backstop stand aside for this record? It is another agent's (NOM-266: never taken over), a
/// newer turn owns it (stale notify), or the hooks already delivered this turn's done, or the Stop
/// delegated an incomplete Plan completion to the helper.
fn stands_aside(record: Option<&Record>, payload_turn_id: Option<&str>) -> bool {
    let Some(record) = record else {
        return false;
    };
    if record.agent() != Some(Agent::Codex) {
        return true;
    }
    let stale = matches!((record.turn_id().filter(|t| !t.is_empty()), payload_turn_id), (Some(r), Some(p)) if r != p);
    stale || record.sent_done() || record.plan_picker_verification_pending()
}

/// `runNotify(raw)`: the backstop body. Inert when unpaired. `defer` is `NOMO_NOTIFY_DEFER_MS`.
#[expect(
    clippy::too_many_lines,
    reason = "one backstop in the order of the TypeScript entry"
)]
pub fn run_notify(env: &HookEnv, raw: &str) {
    let Some(config) = load_config(&env.paths) else {
        return;
    };
    let mut scratch = None;
    let Some(payload) = NotifyPayload::parse(raw, &mut scratch) else {
        return;
    };
    let Some(input) = payload.stop_input() else {
        return;
    };
    let Some(session_id) = input.session() else {
        return;
    };
    let payload_turn_id = input.turn_id.non_empty();
    let sessions_dir = env.paths.sessions_dir();

    // STALE-TURN GUARD and DEDUPE, before and after the deferral.
    let mut record = Record::read(&sessions_dir, &session_id);
    if stands_aside(record.as_ref(), payload_turn_id) {
        return;
    }
    // DEFERRAL: on a healthy machine the Stop hook fires concurrently and writes `sentDone` late; wait,
    // then re-read. A record that appeared meanwhile (a Plan-picker attention update) is the fresher one.
    let defer_ms = env.seams.notify_defer_ms;
    if defer_ms > 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "finite and non-negative by the seam's parse; a fraction of a millisecond is dropped"
        )]
        std::thread::sleep(Duration::from_millis(defer_ms as u64));
        let after = Record::read(&sessions_dir, &session_id);
        if stands_aside(after.as_ref(), payload_turn_id) {
            return;
        }
        if after.is_some() {
            record = after;
        }
    }

    let machine = env.machine(config.machine_name.as_deref());
    // The session_index thread name (no transcript: this is the codex title chain with an empty prefix and
    // a Stop input), else the first usable input message.
    let title = rollout::index_title(session_id.as_str(), &env.codex_home)
        .or_else(|| payload.fallback_title());
    let started_at = record.as_ref().and_then(Record::session_started_at);
    let turn_started_at = record.as_ref().and_then(Record::turn_started_at);
    let model = record
        .as_ref()
        .and_then(Record::model)
        .filter(|m| !m.is_empty());
    let now = env.seams.clock.now();
    // The model turn is done, but the TUI may now block on its hookless Plan picker. A record supplies the
    // stable TUI pid and exact rollout; with none, the notify process's parent is the best guess.
    let tui_pid = record
        .as_ref()
        .and_then(Record::pid)
        .unwrap_or(env.hook_pid);
    let transcript_path = record.as_ref().and_then(Record::transcript).unwrap_or("");
    let picker = plan_picker::pid_evidence(tui_pid, transcript_path, &env.codex_home);
    let pending = picker.state == PickerState::Pending;
    let verification = picker.state == PickerState::Incomplete;
    let plan = if pending {
        OpPlan {
            op: Op::Update,
            prio: Prio::High,
            status: Status::NeedsAttention,
        }
    } else if verification {
        OpPlan {
            op: Op::Update,
            prio: Prio::Normal,
            status: Status::Working,
        }
    } else {
        OpPlan {
            op: Op::Done,
            prio: Prio::Normal,
            status: Status::Done,
        }
    };
    let attention_kind = pending.then_some(AttentionKind::UserInput);
    let dbg = format_plan_picker_debug(&PlanPickerDebug {
        event: "notify",
        classifier: picker.state.as_str(),
        marker: if pending {
            DebugMarker::Pending
        } else if verification {
            DebugMarker::Verification
        } else {
            DebugMarker::None
        },
        daemon: DaemonQuery::NotAsked,
        disposition: DaemonDisposition::NotApplicable,
        ttl: Some(if pending || verification { "0m" } else { "-" }),
        by: DebugActor::Notify,
        version: None,
    });
    let proposed_plan = if pending {
        picker.plan.as_deref()
    } else {
        None
    };
    // The turn's own hooks read the rollout; the backstop only repeats what they found.
    let approvals = record
        .as_ref()
        .filter(|r| payload_turn_id.is_some() && r.turn_id() == payload_turn_id)
        .and_then(Record::approvals);
    let extra = turn_keys(None, approvals);
    let event = HookEvent {
        input: &input,
        agent: Agent::Codex,
        machine: &machine,
        title: title.as_deref(),
        now,
        sent_done: false,
        started_at,
        turn_started_at,
        // Pinned EXACTLY as the hook pins it: the record's folder wins over the payload's cwd.
        pin: record.as_ref().map(Record::folder_pin),
        model,
        plan_override: Some(plan),
        attention_override: attention_kind,
        proposed_plan,
        dbg_override: Some(&dbg),
        detail_override: None,
        extra: Some(&extra),
    };
    let Ok(Some(sealed)) = seal_frame(&event, &config.e2e_key) else {
        return;
    };
    // The unabridged plan for the record's LAN `read` (the backstop uploads no remote full text).
    let plan_full = full_text_for_record(proposed_plan, sealed.frame.blob.fitted_plan.as_deref());

    let redacted_command = env.pid_command(tui_pid).map(|c| redact_command_line(&c));
    let origin = match record.as_ref().and_then(Record::origin) {
        Some(o) => Origin::Existing(o),
        None => Origin::New(session_origin(&input, tui_pid, redacted_command.as_deref())),
    };
    let record_title = title
        .as_deref()
        .or_else(|| record.as_ref().and_then(Record::title));
    let _ = track_session_at(
        &sessions_dir,
        &session_id,
        &Track {
            pid: tui_pid,
            machine: &machine,
            folder: &sealed.frame.folder,
            now: env.seams.clock.now(),
            transcript: transcript_path,
            op: plan.op,
            prio: plan.prio,
            status: plan.status,
            blob: Some(&sealed.sealed),
            agent: Agent::Codex,
            plugin_version: PLUGIN_VERSION,
            session_started_at: started_at,
            turn_started_at,
            turn_id: payload_turn_id,
            title: record_title,
            pairing_id: Some(config.pairing_id.as_str()),
            model,
            pending_plan_picker: pending,
            plan_picker_verification_pending: verification,
            dbg: Some(&dbg),
            origin: Some(origin),
            attention_kind,
            plan_full: plan_full.as_deref(),
            awaiting_prompt: false,
            // No stamp of its own: the record's `lastEnvTs` is carried through.
            last_env_ts: None,
            outcome: None,
            approvals,
        },
    );
    let cleared = !pending
        && !verification
        && record
            .as_ref()
            .is_some_and(|r| r.pending_plan_picker() || r.plan_picker_settled());
    let marker = if pending {
        "set-pending"
    } else if verification {
        "set-verification"
    } else if cleared {
        "cleared"
    } else {
        "none"
    };
    trace_plan_picker(
        env,
        session_id.as_str(),
        "notify",
        picker.state.as_str(),
        marker,
        (plan.op == Op::Done).then_some("notify"),
    );
    let _ = ensure_helper(&env.paths.watchdog_pid(), env.seams.skip_helper);

    // Free pairing: tracked locally, never sent; nothing is owed, so a done settles here.
    if tier::is_free_mode(&env.paths, env.seams.clock.now()) {
        if plan.op == Op::Done {
            let _ = mark_done_delivered_at(&sessions_dir, &session_id, None);
        }
        return;
    }
    post_notify_frame(
        env,
        &config,
        &session_id,
        plan.op,
        &sealed.envelope_json,
        now,
    );
}

/// The backstop's direct POST: the five hook headers, 2 s, the tier applied; a 2xx writes `last-send`
/// (with the event's own time) and, for a done, clears `donePending`.
fn post_notify_frame(
    env: &HookEnv,
    config: &crate::base::config::Config,
    session_id: &SessionId,
    op: Op,
    envelope_json: &str,
    now: crate::base::clock::UnixMillis,
) {
    let request = relay::event_request(
        &config.url,
        Auth {
            pairing_id: &config.pairing_id,
            pc_secret: &config.pc_secret,
        },
        &PluginVersion::current(),
        tier::local_approvals(&env.paths),
        relay::Role::Hook,
        envelope_json.to_owned(),
    );
    let Ok(response) = relay::send_blocking(&request) else {
        return;
    };
    let signal = tier::tier_signal(response.status, || Some(response.body_text().into_owned()));
    tier::apply_tier(&env.paths, signal, env.seams.clock.now());
    if (200..300).contains(&response.status) {
        let _ = fsx::atomic_write(&env.paths.last_send(), now.0.to_string().as_bytes(), None);
        if op == Op::Done {
            let _ = mark_done_delivered_at(&env.paths.sessions_dir(), session_id, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads() {
        let synth = |raw: &'static str| {
            let scratch = Box::leak(Box::new(None));
            NotifyPayload::parse(raw, scratch).and_then(|p| {
                p.stop_input()
                    .map(|i| i.session_id.get().map(str::to_owned))
            })
        };
        assert_eq!(
            synth(r#"{"type":"agent-turn-complete","thread-id":"t1"}"#),
            Some(Some("t1".to_owned()))
        );
        assert_eq!(synth(r#"{"type":"other","thread-id":"t1"}"#), None);
        assert_eq!(
            synth(r#"{"type":"agent-turn-complete","thread-id":""}"#),
            None
        );
        let title = |raw: &'static str| {
            NotifyPayload::parse(raw, Box::leak(Box::new(None))).and_then(|p| p.fallback_title())
        };
        assert_eq!(
            title(r#"{"input-messages":["", "<ctx>", "[$nomo:x](y)", 5, "  Fix   **the** bug "]}"#)
                .as_deref(),
            Some("Fix the bug")
        );
        assert_eq!(title("{}"), None);
    }

    /// `ledger-notify-codex`: TS `notifyFallbackTitle(input-messages)`; a null input is an absent key.
    #[test]
    fn ledger_notify_codex_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-notify-codex.json") {
            let raw = if r["input"].is_null() {
                "{}".to_owned()
            } else {
                serde_json::json!({ "input-messages": r["input"] }).to_string()
            };
            let mut scratch = None;
            let got = NotifyPayload::parse(&raw, &mut scratch).and_then(|p| p.fallback_title());
            assert_eq!(
                got.map_or(serde_json::Value::Null, serde_json::Value::from),
                r["expected"],
                "{}",
                str_at(&r, "/name")
            );
        }
    }
}
