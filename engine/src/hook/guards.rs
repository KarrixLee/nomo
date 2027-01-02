//! What the status pipeline reads before it writes: the tracked sessions the creation guards consult,
//! the live-hold yield, the provisional rows a Codex hook reconciles, and the `suppress` trace every
//! silent would-have-created return leaves (`hook.ts` `readTrackedSessions`, `yieldsToLiveHold`,
//! `sessionHoldIsLive`, `reconcileProvisional`'s scan; `session-state.ts` `stateHoldLive`).
//!
//! The guards themselves (which agent runs which, in which order) are in `run.rs`; their predicates are
//! adapter logic in `agents/`.

use std::path::Path;

use serde::Serialize;

use super::HookInput;
use super::plan::{
    has_running_background_agent, is_permission_notification, is_user_blocking_tool,
};
use crate::agents::TrackedSession;
use crate::agents::codex::discover::Provisional;
use crate::base::clock::UnixMillis;
use crate::base::json::parse_object;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::marker::{held_call, parse_hold, read_decision_hold_text};
use crate::session::record::Record;

/// A hold older than this is inert (`STATE_HOLD_MAX_AGE_MS`).
pub const HOLD_MAX_AGE_MS: f64 = 600_000.0;

/// Every `sessions/*.json` record with the id its file name gives, best-effort (an unreadable or corrupt
/// file, or a name that is not a safe session id, is skipped).
fn records(sessions_dir: &Path) -> impl Iterator<Item = (SessionId, Record)> {
    std::fs::read_dir(sessions_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = SessionId::parse(name.strip_suffix(".json")?)?;
            let record = Record::read(sessions_dir, &id)?;
            Some((id, record))
        })
}

/// `readTrackedSessions`: the ghost-check projection of every tracked session.
pub fn read_tracked_sessions(sessions_dir: &Path) -> Vec<TrackedSession> {
    records(sessions_dir)
        .map(|(session_id, r)| TrackedSession {
            pid: r.pid(),
            provisional: r.provisional(),
            agent: r.agent_literal().map(str::to_owned),
            ts: r.ts_number().unwrap_or(0.0),
            session_id,
        })
        .collect()
}

/// The provisional discovery rows on disk (`provisional === true` with a numeric pid).
pub fn read_provisionals(sessions_dir: &Path) -> Vec<Provisional> {
    records(sessions_dir)
        .filter(|(_, r)| r.provisional())
        .filter_map(|(session_id, r)| {
            Some(Provisional {
                pid: r.pid()?,
                session_id,
            })
        })
        .collect()
}

/// `yieldsToLiveHold`: the MID-TURN events yield to a live hold instead of writing over its card (the worker
/// clears its decision overlay on any prio-0 frame, and the answerable card is then gone for good). A tool
/// that runs beside the prompt, or a subagent's, is one of them. A tool that itself waits for the user is not:
/// its `PreToolUse` asks, and its `PostToolUse` means the user answered ([`held_call_ended`] is that for the
/// other tools). Turn ends are NOT here: a turn cannot end while its own
/// permission prompt is genuinely open, so a turn end under a "live" hold means the hold is an orphan.
/// `SessionStart(compact)` is the last of an auto compaction's three events and mid-turn like the other
/// two (`planOp` makes it `op:start prio:0`); any other `SessionStart` under a live hold still lands.
pub fn yields_to_live_hold(input: &HookInput<'_>) -> bool {
    match input.event() {
        "PostToolUseFailure" | "PreCompact" | "PostCompact" | "Elicitation"
        | "ElicitationResult" => true,
        "PreToolUse" | "PostToolUse" => !is_user_blocking_tool(input.tool_name.get().unwrap_or("")),
        "SessionStart" => input.source.get() == Some("compact"),
        "Stop" => has_running_background_agent(input),
        "Notification" => !is_permission_notification(input),
        _ => false,
    }
}

/// `sessionHoldIsLive` / `stateHoldLive`: a `.hold` marker with a non-empty blob, a finite `at` no older
/// than [`HOLD_MAX_AGE_MS`], and a finite pid that is alive. No marker (the common case) is one failed read.
pub fn session_hold_is_live(sessions_dir: &Path, session_id: &SessionId, now: UnixMillis) -> bool {
    let Some(text) = read_decision_hold_text(sessions_dir, session_id) else {
        return false;
    };
    let mut scratch = None;
    let Some(hold) = parse_hold(&text, &mut scratch) else {
        return false;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now = now.0 as f64;
    hold.blob.non_empty().is_some()
        && hold
            .at
            .0
            .is_some_and(|at| at.is_finite() && now - at <= HOLD_MAX_AGE_MS)
        && hold
            .pid
            .0
            .filter(|p| p.is_finite())
            .and_then(Pid::from_f64)
            .is_some_and(procs::alive)
}

/// Is this the `PostToolUse` of the very call the live hold asks about? Then the user answered in the terminal
/// and the tool has run, though the hook that holds the card does not know yet: on Windows Claude Code never
/// tells it, and the transcript does not always show it the call. This event takes the card down.
pub fn held_call_ended(sessions_dir: &Path, session_id: &SessionId, input: &HookInput<'_>) -> bool {
    if input.event() != "PostToolUse" {
        return false;
    }
    let Some(text) = read_decision_hold_text(sessions_dir, session_id) else {
        return false;
    };
    let mut scratch = None;
    let asked = parse_hold(&text, &mut scratch).and_then(|hold| hold.call.0);
    asked.is_some_and(|asked| {
        input
            .tool_name
            .get()
            .zip(input.tool_input.and_then(|i| parse_object(i.get())))
            .and_then(|(name, tool_input)| held_call(name, &tool_input))
            .is_some_and(|ended| ended == asked)
    })
}

/// The `suppress` trace line: `{event, sessionId, agent, hook_event_name, source?, guard, reason, …extra}`.
#[derive(Debug, Serialize)]
pub struct SuppressTrace<'a> {
    pub event: &'static str,
    #[serde(rename = "sessionId")]
    pub session_id: &'a str,
    pub agent: &'static str,
    pub hook_event_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'a str>,
    pub guard: &'static str,
    pub reason: &'a str,
    #[serde(rename = "brokerPid", skip_serializing_if = "Option::is_none")]
    pub broker_pid: Option<u32>,
    #[serde(rename = "brokerMatch", skip_serializing_if = "Option::is_none")]
    pub broker_match: Option<&'static str>,
    #[serde(
        rename = "predecessorSessionId",
        skip_serializing_if = "Option::is_none"
    )]
    pub predecessor_session_id: Option<&'a str>,
    #[serde(rename = "effectiveSessionId", skip_serializing_if = "Option::is_none")]
    pub effective_session_id: Option<&'a str>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[cfg(unix)] // Windows: hold liveness reads process facts, not built yet (NOM-321)
    #[test]
    fn hold_liveness() {
        let dir = TestDir::new("hold");
        let id = SessionId::parse("s1").unwrap();
        let now = UnixMillis(10_000_000);
        assert!(!session_hold_is_live(dir.path(), &id, now));
        let me = std::process::id();
        let write = |text: String| std::fs::write(dir.path().join("s1.hold"), text).unwrap();
        write(format!(r#"{{"blob":"x","at":{},"pid":{me}}}"#, now.0));
        assert!(session_hold_is_live(dir.path(), &id, now));
        write(format!(
            r#"{{"blob":"x","at":{},"pid":{me}}}"#,
            now.0 - 600_001
        ));
        assert!(!session_hold_is_live(dir.path(), &id, now), "too old");
        write(format!(r#"{{"blob":"","at":{},"pid":{me}}}"#, now.0));
        assert!(!session_hold_is_live(dir.path(), &id, now), "no blob");
        write(format!(r#"{{"blob":"x","at":{},"pid":999999999}}"#, now.0));
        assert!(!session_hold_is_live(dir.path(), &id, now), "dead holder");
    }

    /// Only the end of the asked call itself says that the question is over: same tool, same input.
    #[test]
    fn the_asked_calls_own_end() {
        let dir = TestDir::new("held-call");
        let id = SessionId::parse("s1").unwrap();
        let asked = parse_object(r#"{"command":"ls","timeout":5}"#).unwrap();
        let call = held_call("Bash", &asked).unwrap();
        let ended = |raw: &str| {
            let mut scratch = None;
            held_call_ended(
                dir.path(),
                &id,
                &HookInput::parse(raw, &mut scratch).unwrap(),
            )
        };
        let own = r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"timeout":5,"command":"ls"}}"#;
        assert!(!ended(own), "no marker");
        let marker = dir.path().join("s1.hold");
        std::fs::write(&marker, r#"{"blob":"x","at":1,"pid":1}"#).unwrap();
        assert!(!ended(own), "a marker that names no call");
        std::fs::write(
            &marker,
            format!(r#"{{"blob":"x","at":1,"pid":1,"call":"{call}"}}"#),
        )
        .unwrap();
        assert!(ended(own));
        for other in [
            r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
            r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"command":"ls","timeout":5}}"#,
            r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls","timeout":5}}"#,
        ] {
            assert!(!ended(other), "{other}");
        }
    }

    #[test]
    fn yield_rules() {
        let yields = |t: &'static str| {
            yields_to_live_hold(&HookInput::parse(t, Box::leak(Box::new(None))).unwrap())
        };
        assert!(yields(r#"{"hook_event_name":"PreCompact"}"#));
        // 2026-12-07: an auto compaction during an AskUserQuestion hold ends with SessionStart(compact).
        // Landing it as op:start prio:0 released the card on the worker AND the LAN feed, leaving the
        // worker's live heldRequestId beside a blob with no question: Deny and More, no picker.
        assert!(yields(
            r#"{"hook_event_name":"SessionStart","source":"compact"}"#
        ));
        assert!(!yields(
            r#"{"hook_event_name":"SessionStart","source":"resume"}"#
        ));
        assert!(yields(
            r#"{"hook_event_name":"Notification","notification_type":"agent_needs_input"}"#
        ));
        assert!(!yields(
            r#"{"hook_event_name":"Notification","notification_type":"permission_prompt"}"#
        ));
        assert!(!yields(r#"{"hook_event_name":"Stop"}"#));
        assert!(yields(
            r#"{"hook_event_name":"Stop","background_tasks":[{"type":"subagent","status":"pending"}]}"#
        ));
        assert!(!yields(r#"{"hook_event_name":"StopFailure"}"#));
    }
}
