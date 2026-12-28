//! Plan the op for one hook event and compose its blob and envelope (`hook.ts` `planOp`,
//! `isPermissionNotification`, `detailForHook`, `buildBlob` inputs, `buildEnvelope`).
//!
//! The planner is the local lifecycle authority: the worker is blind, so what a hook means (start,
//! working, needs attention, done, end) is decided here, and the semantic status rides inside the blob.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::HookInput;
use crate::agents::{self, Agent, claude, codex};
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::json::{JsonError, JsonObject, LenientStr, from_json_text, from_object_text};
use crate::session::SessionId;
use crate::session::folder::{FolderIdentity, FolderPin, folder_identity, session_branch};
use crate::session::record::{Failure, Outcome};
use crate::wire::blob::{
    BlobFields, BlobPlaintext, DaemonDisposition, DaemonQuery, DebugActor, DebugMarker,
    PlanPickerDebug, Status, build_blob, format_plan_picker_debug,
};
use crate::wire::envelope::{AttentionKind, Envelope, Op, Prio, Shape};

/// One event's plan: the v2 op and delivery prio (APNs mechanics), and the status sealed in the blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpPlan {
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
}

const WORKING: OpPlan = OpPlan {
    op: Op::Update,
    prio: Prio::Normal,
    status: Status::Working,
};
const ATTENTION: OpPlan = OpPlan {
    op: Op::Update,
    prio: Prio::High,
    status: Status::NeedsAttention,
};
const DONE: OpPlan = OpPlan {
    op: Op::Done,
    prio: Prio::Normal,
    status: Status::Done,
};

/// Tools that block on the USER: a `PreToolUse` for one is the earliest signal the session waits for a
/// human, so it plans exactly like a permission request. The computer-use access dialog is notify-only
/// (no hook can answer it) but blocks the same way.
fn is_user_blocking_tool(tool: &str) -> bool {
    matches!(
        tool,
        "AskUserQuestion" | "ExitPlanMode" | "request_user_input"
    ) || tool == claude::COMPUTER_USE_ACCESS_TOOL
}

/// Notification types that mean "blocked on the user" without being a permission prompt.
fn is_attention_notification(kind: &str) -> bool {
    matches!(
        kind,
        "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input"
    )
}

/// Claude Code's own wait for a usage limit is over (its `Notification` types; `_disabled` needs nobody).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitReset {
    /// It went on by itself.
    Resumed,
    /// It waits for the person to press Enter.
    AwaitsEnter,
}

/// What the phone shows for [`LimitReset::AwaitsEnter`]. The app translates this exact sentence.
pub const PRESS_ENTER_DETAIL: &str = "Limit reset, press Enter on your computer";

/// Is this event a [`LimitReset`]?
pub fn limit_reset(input: &HookInput<'_>) -> Option<LimitReset> {
    if input.event() != "Notification" {
        return None;
    }
    match input.notification_type.get()? {
        "quota_auto_resume_fired" => Some(LimitReset::Resumed),
        "quota_auto_resume_stale" => Some(LimitReset::AwaitsEnter),
        _ => None,
    }
}

/// How a Claude Code or Codex event says its turn ended. The `error` of a `StopFailure` (Claude Code only) is
/// a closed code; its text (`error_details`, the last message) is not read.
pub fn turn_outcome(input: &HookInput<'_>) -> Option<Outcome> {
    match input.event() {
        // Its own word that the user cut the turn off (Esc). `Stop` never says so.
        "Interrupt" => Some(Outcome::Interrupted),
        "StopFailure" => Some(Outcome::Failed(match input.error.get() {
            Some("rate_limit") => Failure::Limit { reset_at: None },
            Some("authentication_failed") => Failure::SignIn,
            _ => Failure::Other,
        })),
        _ => None,
    }
}

/// A Notification for a real permission prompt (not the idle "waiting for your input" nudge).
/// `notification_type` is authoritative when present; only a payload with no type falls back to sniffing
/// the message.
pub fn is_permission_notification(input: &HookInput<'_>) -> bool {
    if let Some(kind) = input.notification_type.non_empty() {
        kind == "permission_prompt" || kind == "worker_permission_prompt"
    } else {
        let msg = input.message.get().unwrap_or("").to_lowercase();
        msg.contains("permission") || msg.contains("approve") || msg.contains("allow")
    }
}

/// Does a `Stop` say a background SUBAGENT is still running (`type:"subagent"`, status running or
/// pending)? Only subagents count: they report back and fire another Stop; a background shell can outlive
/// the session's usefulness forever.
pub fn has_running_background_agent(input: &HookInput<'_>) -> bool {
    #[derive(Deserialize)]
    struct Task<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        status: LenientStr<'a>,
    }
    let Some(raw) = input.background_tasks else {
        return false;
    };
    let mut scratch = None;
    let Some(tasks) = from_json_text::<Vec<&RawValue>>(raw.get(), &mut scratch) else {
        return false;
    };
    tasks.iter().any(|t| {
        let mut task_scratch = None;
        from_object_text::<Task<'_>>(t.get(), &mut task_scratch).is_some_and(|t| {
            t.kind.get() == Some("subagent")
                && matches!(t.status.get(), Some("running" | "pending"))
        })
    })
}

/// `planOp`: the event's op/prio/status, or `None` when it sends nothing. `sent_done` re-arms a session
/// after a done: a `SessionStart` then becomes an `update` (the row already exists at the worker).
pub fn plan_op(input: &HookInput<'_>, sent_done: bool) -> Option<OpPlan> {
    match input.event() {
        "SessionStart" => {
            // A compaction never opens a turn: over a done record it is the idle-prompt compact.
            if sent_done && input.source.get() == Some("compact") {
                None
            } else if sent_done {
                Some(WORKING)
            } else {
                Some(OpPlan {
                    op: Op::Start,
                    prio: Prio::Normal,
                    status: Status::Working,
                })
            }
        }
        "PreToolUse" => Some(
            if is_user_blocking_tool(input.tool_name.get().unwrap_or("")) {
                ATTENTION
            } else {
                WORKING
            },
        ),
        "UserPromptSubmit" | "PostToolUse" | "ElicitationResult" => Some(WORKING),
        // A failed tool fires no PostToolUse; an abort is the turn ending, so it sends nothing.
        "PostToolUseFailure" => (!input.is_interrupt.0).then_some(WORKING),
        "Notification" => match limit_reset(input) {
            Some(LimitReset::Resumed) => Some(WORKING),
            Some(LimitReset::AwaitsEnter) => Some(ATTENTION),
            None => {
                let attention = input
                    .notification_type
                    .get()
                    .is_some_and(is_attention_notification);
                (is_permission_notification(input) || attention).then_some(ATTENTION)
            }
        },
        "PermissionRequest" | "Elicitation" => Some(ATTENTION),
        // An AUTO compaction is mid-turn; a MANUAL one runs at the idle prompt and must say nothing, and so
        // must an auto compaction over a done (Claude Code compacts idle sessions ~an hour after Stop).
        "PreCompact" | "PostCompact" => {
            (input.trigger.get() != Some("manual") && !sent_done).then_some(WORKING)
        }
        "Stop" => Some(if has_running_background_agent(input) {
            WORKING
        } else {
            DONE
        }),
        "StopFailure" | "Interrupt" => Some(DONE),
        "SessionEnd" => Some(OpPlan {
            op: Op::End,
            prio: Prio::Normal,
            status: Status::Done,
        }),
        _ => None,
    }
}

/// The working sub-status for a tool hook (`detailForHook`): the tool's label before it runs, `thinking`
/// after it (a failed tool hands control back like a finished one); a Codex question or a computer-use
/// request carries its own preview.
pub fn detail_for_hook(
    hook_name: &str,
    tool_name: Option<&str>,
    tool_input: Option<&RawValue>,
) -> Option<String> {
    match hook_name {
        "PreToolUse" => match tool_name {
            Some("request_user_input") => codex::request_user_input_detail(tool_input),
            Some(tool) if tool == claude::COMPUTER_USE_ACCESS_TOOL => {
                claude::computer_use_access_detail(tool_input)
            }
            Some(tool) => agents::tool_detail(tool).map(str::to_owned),
            None => None,
        },
        "PostToolUse" | "PostToolUseFailure" => Some("thinking".to_owned()),
        _ => None,
    }
}

/// Everything a hook knows when it composes one frame (`buildEnvelope`'s parameters).
#[derive(Debug, Clone, Copy)]
pub struct HookEvent<'a> {
    pub input: &'a HookInput<'a>,
    pub agent: Agent,
    pub machine: &'a str,
    pub title: Option<&'a str>,
    /// The envelope `ts` (already raised past the record's `lastEnvTs`).
    pub now: UnixMillis,
    pub sent_done: bool,
    pub started_at: Option<UnixMillis>,
    pub turn_started_at: Option<UnixSeconds>,
    /// The record's pinned folder; `None` on a session's first event.
    pub pin: Option<FolderPin<'a>>,
    pub model: Option<&'a str>,
    pub plan_override: Option<OpPlan>,
    pub attention_override: Option<AttentionKind>,
    pub proposed_plan: Option<&'a str>,
    pub dbg_override: Option<&'a str>,
    pub detail_override: Option<&'a str>,
    pub extra: Option<&'a JsonObject>,
}

/// A composed frame before sealing: what to seal, and the clear facts the envelope and record need.
#[derive(Debug, Clone)]
pub struct HookFrame {
    /// The session, parsed and safe as a file name.
    pub session: SessionId,
    pub plan: OpPlan,
    pub blob: BlobPlaintext,
    pub folder: FolderIdentity,
    pub attention_kind: Option<AttentionKind>,
}

/// Compose an event's frame, or `None` when it sends nothing (no session id, or no plan).
///
/// # Errors
///
/// Only if the blob cannot be serialised (see [`build_blob`]).
pub fn compose_frame(e: &HookEvent<'_>) -> Result<Option<HookFrame>, JsonError> {
    let input = e.input;
    let Some(session) = input.session() else {
        return Ok(None);
    };
    let Some(plan) = e.plan_override.or_else(|| plan_op(input, e.sent_done)) else {
        return Ok(None);
    };
    let hook_name = input.event();
    let folder = folder_identity(input.cwd.get(), e.pin);
    // The branch is LIVE: re-read from the pinned paths on every event.
    let branch = session_branch(folder.cwd.as_deref(), folder.git_dir.as_deref());
    // A Stop that stays working waits on a background subagent: the sub-agent tool's label.
    let detail = match e.detail_override {
        Some(d) => Some(d.to_owned()),
        None if hook_name == "Stop" && has_running_background_agent(input) => {
            claude::tool_detail("Agent").map(str::to_owned)
        }
        None => detail_for_hook(hook_name, input.tool_name.get(), input.tool_input),
    };
    let dbg = match (e.agent, e.dbg_override) {
        (Agent::Codex, Some(d)) => Some(d.to_owned()),
        (Agent::Codex, None) => Some(format_plan_picker_debug(&PlanPickerDebug {
            event: if hook_name.is_empty() {
                "event"
            } else {
                hook_name
            },
            classifier: match plan.status {
                Status::NeedsAttention => "attn",
                Status::Working => "work",
                Status::Done => "done",
            },
            marker: DebugMarker::None,
            daemon: DaemonQuery::NotAsked,
            disposition: DaemonDisposition::NotApplicable,
            ttl: None,
            by: DebugActor::Hook,
            version: None,
        })),
        _ => None,
    };
    let fields = BlobFields {
        detail: detail.as_deref(),
        turn_started_at: e.turn_started_at,
        model: e.model,
        // The real event time in SECONDS, frozen here and re-sent verbatim by heartbeats.
        at: Some(e.now.to_seconds()),
        folder_key: folder.folder_key.as_deref(),
        branch: branch.as_deref(),
        sid: Some(session.as_str()),
        extra: e.extra,
        plan: e.proposed_plan,
        dbg: dbg.as_deref(),
        ..BlobFields::new(
            plan.status,
            e.title.unwrap_or(""),
            e.machine,
            &folder.label,
            e.agent,
        )
    };
    let blob = build_blob(&fields)?;
    let attention_kind = e.attention_override.or_else(|| {
        (e.agent == Agent::Codex
            && hook_name == "PreToolUse"
            && input.tool_name.get() == Some("request_user_input"))
        .then_some(AttentionKind::UserInput)
    });
    Ok(Some(HookFrame {
        session,
        plan,
        blob,
        folder,
        attention_kind,
    }))
}

impl HookFrame {
    /// The hook-shaped envelope for this frame around an already sealed blob.
    pub fn envelope<'a>(
        &'a self,
        now: UnixMillis,
        started_at: Option<UnixMillis>,
        sealed: &'a str,
    ) -> Envelope<'a> {
        Envelope {
            shape: Shape::Hook,
            session_id: self.session.as_str(),
            op: self.plan.op,
            prio: self.plan.prio,
            ts: now,
            started_at,
            attention_kind: self.attention_kind,
            blob: Some(sealed),
            at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn plan_op_vectors() {
        for r in rows("plan-op.json") {
            let text = r["input"]["input"].to_string();
            let mut scratch = None;
            let input = HookInput::parse(&text, &mut scratch).unwrap();
            let got = plan_op(&input, r["input"]["sentDone"].as_bool().unwrap()).map(|p| {
                serde_json::json!({ "op": p.op.as_str(), "prio": p.prio.as_u8(), "status": p.status.as_str() })
            });
            assert_eq!(
                got.unwrap_or(serde_json::Value::Null),
                r["expected"],
                "{}",
                str_at(&r, "/name")
            );
        }
    }

    #[test]
    fn claude_says_why_a_turn_ended_and_when_a_limit_is_over() {
        let parse = |text: &str| -> (Option<Outcome>, Option<LimitReset>, Option<OpPlan>) {
            let mut scratch = None;
            let input = HookInput::parse(text, &mut scratch).unwrap();
            (
                turn_outcome(&input),
                limit_reset(&input),
                plan_op(&input, true),
            )
        };
        let failed = |error: &str| {
            parse(&format!(
                r#"{{"hook_event_name":"StopFailure","error":{error},"error_details":"quotes the prompt"}}"#
            ))
        };
        for (error, failure) in [
            (r#""rate_limit""#, Failure::Limit { reset_at: None }),
            (r#""authentication_failed""#, Failure::SignIn),
            (r#""billing_error""#, Failure::Other),
            (r#""server_error""#, Failure::Other),
            (r#"{"type":"rate_limit"}"#, Failure::Other),
        ] {
            assert_eq!(
                failed(error),
                (Some(Outcome::Failed(failure)), None, Some(DONE)),
                "{error}"
            );
        }
        assert_eq!(
            parse(r#"{"hook_event_name":"Stop","error":"rate_limit"}"#).0,
            None
        );
        let note = |kind: &str| {
            parse(&format!(
                r#"{{"hook_event_name":"Notification","notification_type":"quota_auto_resume_{kind}","message":"allow"}}"#
            ))
        };
        assert_eq!(
            note("fired"),
            (None, Some(LimitReset::Resumed), Some(WORKING))
        );
        assert_eq!(
            note("stale"),
            (None, Some(LimitReset::AwaitsEnter), Some(ATTENTION))
        );
        assert_eq!(note("disabled"), (None, None, None));
    }

    /// spec/vectors/envelope.json: TypeScript `buildEnvelope` → the envelope text (blob replaced by
    /// "@blob") and the exact sealed plaintext.
    #[test]
    fn envelope_vectors() {
        for r in rows("envelope.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let hook_text = a["hook"].to_string();
            let mut scratch = None;
            let input = HookInput::parse(&hook_text, &mut scratch).unwrap();
            let agent = Agent::parse(a["agent"].as_str().unwrap()).unwrap();
            assert_eq!(
                a["pluginVersion"],
                crate::base::version::PLUGIN_VERSION,
                "vectors pin the unbundled version"
            );
            let now = UnixMillis(a["now"].as_i64().unwrap());
            let event = HookEvent {
                input: &input,
                agent,
                machine: a["machine"].as_str().unwrap(),
                title: a["title"].as_str(),
                now,
                sent_done: a["sentDone"].as_bool().unwrap(),
                started_at: a["startedAt"].as_i64().map(UnixMillis),
                turn_started_at: a["turnStartedAt"].as_i64().map(UnixSeconds),
                pin: None,
                model: a["model"].as_str(),
                plan_override: None,
                attention_override: None,
                proposed_plan: None,
                dbg_override: None,
                detail_override: None,
                extra: None,
            };
            let frame = compose_frame(&event).unwrap().unwrap();
            assert_eq!(
                frame.blob.text,
                str_at(&r, "/expected/blobPlaintextText"),
                "{name}: blob"
            );
            let envelope = frame.envelope(now, event.started_at, "@blob");
            assert_eq!(
                envelope.to_json().unwrap(),
                str_at(&r, "/expected/envelopeText"),
                "{name}: envelope"
            );
        }
    }

    /// Hook stdin `serde_json` alone refuses (duplicate keys, unpaired surrogates, `1e400`) composes the
    /// blob TypeScript builds from `JSON.parse(stdin)` (a lone surrogate reads as U+FFFD, plan 5.6 D1).
    #[test]
    fn hook_stdin_vectors() {
        for r in rows("m2-hook-stdin.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let stdin = a["stdin"].as_str().unwrap();
            let mut scratch = None;
            let input = HookInput::parse(stdin, &mut scratch)
                .unwrap_or_else(|| panic!("{name}: stdin refused"));
            let event = HookEvent {
                input: &input,
                agent: Agent::parse(a["agent"].as_str().unwrap()).unwrap(),
                machine: a["machine"].as_str().unwrap(),
                title: a["title"].as_str(),
                now: UnixMillis(a["now"].as_i64().unwrap()),
                sent_done: false,
                started_at: None,
                turn_started_at: None,
                pin: None,
                model: None,
                plan_override: None,
                attention_override: None,
                proposed_plan: None,
                dbg_override: None,
                detail_override: None,
                extra: None,
            };
            let got = compose_frame(&event).unwrap().map(|f| f.blob.text);
            let want = r["expected"]["blobPlaintextText"]
                .as_str()
                .map(|t| t.replace("\\udc00", "\u{FFFD}"));
            assert_eq!(got, want, "{name}");
        }
    }

    /// TypeScript looks a tool up in a plain object (`TOOL_DETAIL[toolName]`), so a tool named after an
    /// `Object.prototype` member seals a non-string `detail` (`__proto__` gives `{}`), which blanks every
    /// session on the phone. The Rust tables are closed matches: such a name has no detail (plan 5.6 D12).
    #[test]
    fn prototype_named_tools_have_no_detail() {
        for tool in [
            "__proto__",
            "constructor",
            "toString",
            "hasOwnProperty",
            "valueOf",
        ] {
            assert_eq!(
                detail_for_hook("PreToolUse", Some(tool), None),
                None,
                "{tool}"
            );
        }
    }

    #[test]
    fn text_vectors() {
        use crate::base::jsstr::{collapse_js_whitespace, js_trim};
        for r in rows("m2-text.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            let raw_input = input["toolInput"].to_string();
            let tool_input: Option<Box<RawValue>> = (!input["toolInput"].is_null())
                .then(|| serde_json::from_str::<Box<RawValue>>(&raw_input).unwrap());
            let want = r["expected"]["detail"].as_str();
            if name.starts_with("trim+collapse") {
                let text = input["text"].as_str().unwrap();
                assert_eq!(js_trim(text), str_at(&r, "/expected/trim"), "{name}");
                assert_eq!(
                    collapse_js_whitespace(text),
                    str_at(&r, "/expected/collapse"),
                    "{name}"
                );
            } else if name.starts_with("requestUserInputDetail") {
                assert_eq!(
                    codex::request_user_input_detail(tool_input.as_deref()).as_deref(),
                    want,
                    "{name}"
                );
            } else if name.starts_with("computerUseAccessDetail") {
                assert_eq!(
                    claude::computer_use_access_detail(tool_input.as_deref()).as_deref(),
                    want,
                    "{name}"
                );
            } else if name.starts_with("detailForHook") {
                let got = detail_for_hook(
                    input["hookName"].as_str().unwrap(),
                    input["toolName"].as_str(),
                    tool_input.as_deref(),
                );
                assert_eq!(got.as_deref(), want, "{name}");
            } else {
                panic!("unhandled text row {name}");
            }
        }
    }

    #[test]
    fn stop_with_a_running_subagent_stays_working_with_the_task_label() {
        let text = r#"{"session_id":"s","hook_event_name":"Stop","cwd":"","background_tasks":[{"type":"shell","status":"running"},["x"],{"type":"subagent","status":"pending"}]}"#;
        let mut scratch = None;
        let input = HookInput::parse(text, &mut scratch).unwrap();
        let event = HookEvent {
            input: &input,
            agent: Agent::Claude,
            machine: "M",
            title: None,
            now: UnixMillis(2000),
            sent_done: false,
            started_at: None,
            turn_started_at: None,
            pin: None,
            model: None,
            plan_override: None,
            attention_override: None,
            proposed_plan: None,
            dbg_override: None,
            detail_override: None,
            extra: None,
        };
        let frame = compose_frame(&event).unwrap().unwrap();
        assert_eq!(frame.plan, WORKING);
        assert!(
            frame.blob.text.contains(r#""detail":"delegating""#),
            "{}",
            frame.blob.text
        );
        for unsafe_id in [
            r#""/etc/passwd""#,
            r#""..""#,
            r#""a/b""#,
            r#""a\u0000b""#,
            r#""""#,
        ] {
            let text = format!(r#"{{"session_id":{unsafe_id},"hook_event_name":"Stop"}}"#);
            let mut scratch = None;
            let input = HookInput::parse(&text, &mut scratch).unwrap();
            assert!(input.session().is_none(), "{unsafe_id}");
            assert!(
                compose_frame(&HookEvent {
                    input: &input,
                    ..event
                })
                .unwrap()
                .is_none(),
                "no frame for {unsafe_id}"
            );
        }
        let mut scratch = None;
        let no_id = HookInput::parse(r#"{"hook_event_name":"Stop"}"#, &mut scratch).unwrap();
        assert!(
            compose_frame(&HookEvent {
                input: &no_id,
                ..event
            })
            .unwrap()
            .is_none()
        );
    }

    /// The [`OpPlan`] a vector writes as `{op, prio, status}`.
    fn op_plan_from(v: &serde_json::Value) -> OpPlan {
        let start = OpPlan {
            op: Op::Start,
            ..WORKING
        };
        let end = OpPlan {
            op: Op::End,
            ..DONE
        };
        [WORKING, ATTENTION, DONE, start, end]
            .into_iter()
            .find(|p| serde_json::json!({ "op": p.op.as_str(), "prio": p.prio.as_u8(), "status": p.status.as_str() }) == *v)
            .unwrap_or_else(|| panic!("no plan {v}"))
    }

    /// `ledger-hook-envelope`: TS `buildBlob`, `buildEnvelope` and `buildPendingStash`, dispatched on the
    /// row name's first word. `buildBlob` rows call TS with no `at`; every Rust caller composes with one
    /// (TS's `buildEnvelope` and `buildPendingStash` always pass it too), so the frame is composed at
    /// `now` 0 and its single `"at":0` key is cut before comparing.
    #[test]
    fn ledger_hook_envelope_vectors() {
        use crate::crypto::vectors::bytes_at;
        use crate::crypto::{SymmetricKey, blob};
        use crate::hook::stash::{StashContext, build_pending_stash};
        for r in rows("ledger-hook-envelope.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let fn_name = name.split(' ').next().unwrap();
            let hook_text = a[if fn_name == "buildEnvelope" {
                "hook"
            } else {
                "input"
            }]
            .to_string();
            let mut scratch = None;
            let input = HookInput::parse(&hook_text, &mut scratch).unwrap();
            let agent = Agent::parse(a["agent"].as_str().unwrap_or("claude")).unwrap();
            let extra = a["extraFields"].as_object();
            let event = HookEvent {
                input: &input,
                agent,
                machine: a["machine"].as_str().unwrap(),
                title: a["title"].as_str(),
                now: UnixMillis(a["now"].as_i64().unwrap_or(0)),
                sent_done: a["sentDone"].as_bool().unwrap_or(false),
                started_at: a["startedAt"].as_i64().map(UnixMillis),
                turn_started_at: a["turnStartedAt"].as_i64().map(UnixSeconds),
                pin: None,
                model: a["model"].as_str(),
                plan_override: a["planOverride"]
                    .is_object()
                    .then(|| op_plan_from(&a["planOverride"])),
                attention_override: None,
                proposed_plan: a["proposedPlan"].as_str(),
                dbg_override: None,
                detail_override: None,
                extra,
            };
            match fn_name {
                "buildBlob" => {
                    let event = HookEvent {
                        now: UnixMillis(0),
                        plan_override: Some(op_plan_from(&a["plan"])),
                        ..event
                    };
                    let text = compose_frame(&event).unwrap().unwrap().blob.text;
                    assert_eq!(text.matches(",\"at\":0").count(), 1, "{name}: {text}");
                    assert_eq!(
                        text.replacen(",\"at\":0", "", 1),
                        str_at(&r, "/expected/blobPlaintextText"),
                        "{name}"
                    );
                }
                "buildEnvelope" => {
                    assert_eq!(
                        a["pluginVersion"],
                        crate::base::version::PLUGIN_VERSION,
                        "vectors pin the unbundled version"
                    );
                    let frame = compose_frame(&event).unwrap().unwrap();
                    assert_eq!(
                        frame.blob.text,
                        str_at(&r, "/expected/blobPlaintextText"),
                        "{name}: blob"
                    );
                    let key = SymmetricKey::from_slice(&bytes_at(&r, "/input/keyHex")).unwrap();
                    let sealed = blob::seal(&key, frame.blob.text.as_bytes()).unwrap();
                    assert_eq!(
                        sealed.len() as u64,
                        r["expected"]["blobChars"].as_u64().unwrap(),
                        "{name}: blobChars"
                    );
                    let envelope = frame.envelope(event.now, event.started_at, "@blob");
                    assert_eq!(
                        envelope.to_json().unwrap(),
                        str_at(&r, "/expected/envelopeText"),
                        "{name}: envelope"
                    );
                }
                "buildPendingStash" => {
                    let ctx = StashContext {
                        agent,
                        machine: event.machine,
                        title: event.title,
                        model: event.model,
                        now: event.now,
                        pid: crate::base::procs::Pid(
                            u32::try_from(a["pid"].as_u64().unwrap()).unwrap(),
                        ),
                    };
                    let got = build_pending_stash(&input, &ctx);
                    let want = (!r["expected"].is_null()).then(|| r["expected"].to_string());
                    assert_eq!(got, want, "{name}");
                }
                _ => panic!("unknown function in row {name}"),
            }
        }
    }

    /// `ledger-hook-plan-op`: TS `planOp`, `detailForHook`, `isPermissionNotification` and
    /// `yieldsToLiveHold`, dispatched on the row name's first word. TS passes `hookName` beside the input;
    /// the Rust functions read it from the payload, so it is written in as `hook_event_name`.
    #[test]
    fn ledger_hook_plan_op_vectors() {
        for r in rows("ledger-hook-plan-op.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let mut hook = a["input"].clone();
            if let Some(h) = a["hookName"].as_str() {
                hook["hook_event_name"] = h.into();
            }
            let hook_text = hook.to_string();
            let mut scratch = None;
            let input = HookInput::parse(&hook_text, &mut scratch);
            let got = match name.split(' ').next() {
                Some("planOp") => plan_op(&input.unwrap(), a["sentDone"].as_bool().unwrap())
                    .map_or(serde_json::Value::Null, |p| {
                        serde_json::json!({ "op": p.op.as_str(), "prio": p.prio.as_u8(), "status": p.status.as_str() })
                    }),
                Some("detailForHook") => serde_json::json!({
                    "detail": detail_for_hook(str_at(a, "/hookName"), a["toolName"].as_str(), None)
                }),
                Some("isPermissionNotification") => is_permission_notification(&input.unwrap()).into(),
                Some("yieldsToLiveHold") => super::super::guards::yields_to_live_hold(&input.unwrap()).into(),
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
