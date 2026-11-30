//! The pending-pairing stash: while a pairing is PENDING (QR on screen, phone not scanned yet) a hook has
//! no key to seal with, so it leaves its plaintext event next to `config.json` for the pairing completer
//! to seal and flush the moment it derives the key (`hook.ts` `buildPendingStash`, `stashPendingEvent`).
//!
//! `{"sessionId","op","prio","blob":{…plaintext…},"stashedAt","pid"}`, 0600 like `config.json`.

use serde::Serialize;
use serde_json::value::RawValue;

use super::HookInput;
use super::plan::{HookEvent, compose_frame, plan_op};
use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::to_js_json;
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::wire::envelope::Op;

#[derive(Serialize)]
struct Stash<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    op: &'static str,
    prio: u8,
    blob: &'a RawValue,
    #[serde(rename = "stashedAt")]
    stashed_at: i64,
    pid: u32,
}

/// What the stash needs besides the event.
#[derive(Debug, Clone, Copy)]
pub struct StashContext<'a> {
    pub agent: Agent,
    pub machine: &'a str,
    pub title: Option<&'a str>,
    pub model: Option<&'a str>,
    pub now: UnixMillis,
    /// The session's agent process (the hook's parent): the flush drops the stash if it has died.
    pub pid: Pid,
}

/// `buildPendingStash`: the stash's JSON text, or `None` when there is nothing to stash (no session id, an
/// ignored event, or an `end`: a session that ended before pairing completed must not appear as a
/// history-only row). Planned with `sentDone` false (no record exists mid-pairing); `turnStartedAt` only
/// when this very event opens the turn; no pinned folder.
pub fn build_pending_stash(input: &HookInput<'_>, ctx: &StashContext<'_>) -> Option<String> {
    let plan = plan_op(input, false)?;
    if plan.op == Op::End {
        return None;
    }
    let turn_started_at = (input.event() == "UserPromptSubmit").then(|| ctx.now.to_seconds());
    let frame = compose_frame(&HookEvent {
        input,
        agent: ctx.agent,
        machine: ctx.machine,
        title: ctx.title,
        now: ctx.now,
        sent_done: false,
        started_at: None,
        turn_started_at,
        pin: None,
        model: ctx.model,
        plan_override: Some(plan),
        attention_override: None,
        proposed_plan: None,
        dbg_override: None,
        detail_override: None,
        extra: None,
    })
    .ok()??;
    let blob: &RawValue = serde_json::from_str(&frame.blob.text).ok()?;
    to_js_json(&Stash {
        session_id: frame.session.as_str(),
        op: plan.op.as_str(),
        prio: plan.prio.as_u8(),
        blob,
        stashed_at: ctx.now.0,
        pid: ctx.pid.0,
    })
    .ok()
}

/// `stashPendingEvent`: write the stash atomically, 0600. Best-effort: a missed stash only leaves the
/// phone waiting for the next hook.
pub fn stash_pending_event(paths: &StatePaths, input: &HookInput<'_>, ctx: &StashContext<'_>) {
    if let Some(text) = build_pending_stash(input, ctx) {
        let _ = fsx::atomic_write(
            &paths.pending_stash(),
            text.as_bytes(),
            Some(MODE_OWNER_ONLY),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> StashContext<'static> {
        StashContext {
            agent: Agent::Claude,
            machine: "M",
            title: Some("T"),
            model: None,
            now: UnixMillis(1_700_000_000_500),
            pid: Pid(42),
        }
    }

    #[test]
    fn stash_shape_and_refusals() {
        let mut scratch = None;
        let input = HookInput::parse(r#"{"session_id":"s1","hook_event_name":"UserPromptSubmit","prompt":"hi","cwd":"/tmp/p"}"#, &mut scratch).unwrap();
        let text = build_pending_stash(&input, &ctx()).unwrap();
        assert!(
            text.starts_with(r#"{"sessionId":"s1","op":"update","prio":0,"blob":{"status":"working","title":"T","machine":"M","label":"p","turnStartedAt":1700000000,"at":1700000000,"folderKey":"#),
            "{text}"
        );
        assert!(
            text.ends_with(r#","stashedAt":1700000000500,"pid":42}"#),
            "{text}"
        );
        for refused in [
            r#"{"session_id":"s1","hook_event_name":"SessionEnd"}"#,
            r#"{"session_id":"s1","hook_event_name":"Notification","notification_type":"idle_prompt"}"#,
            r#"{"hook_event_name":"Stop"}"#,
        ] {
            let mut scratch = None;
            let input = HookInput::parse(refused, &mut scratch).unwrap();
            assert_eq!(build_pending_stash(&input, &ctx()), None, "{refused}");
        }
    }
}
