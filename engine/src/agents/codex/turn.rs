//! Codex turn state from a rollout tail (`adapter.ts` `codexLastTurnEvent`, `codexTurnActiveFromTail`,
//! `codexPidTurnActive`): is a TUI's turn genuinely in flight?
//!
//! Defaults are deliberately IDLE-biased: misreading an active turn as idle self-corrects in seconds (its
//! next real hook posts "working" under the real session id), whereas misreading idle as working sticks
//! forever (no hook will ever correct a promptless TUI) — the stuck-"Running" ghost this exists to kill.

use std::path::Path;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::rollout;
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::json::{LenientStr, from_object_text};
use crate::base::jsstr::js_trim;
use crate::base::procs::Pid;

/// How long a rollout with NO turn boundary in its tail must be write-silent before the TUI is classified
/// idle (`CODEX_ROLLOUT_IDLE_SILENCE_MS`). Short: an open turn appends far more often, and the helper
/// re-checks every sweep anyway.
pub const ROLLOUT_IDLE_SILENCE_MS: f64 = 30_000.0;

/// How much of the rollout tail the turn-state probe reads (`TURN_STATE_TAIL_BYTES`): the turn boundary
/// rides the last few KB.
const TURN_STATE_TAIL_BYTES: usize = 8 * 1024;

/// The turn-lifecycle `event_msg` types (`CODEX_TURN_EVENTS`: `EventMsg::TurnStarted/TurnComplete/
/// TurnAborted`, serde-renamed).
const TURN_EVENTS: [&str; 3] = ["task_started", "task_complete", "turn_aborted"];

/// `codexLastTurnEvent`: the payload type of the LAST `task_started` / `task_complete` / `turn_aborted` in
/// the tail, scanning from the end past every non-boundary line (a byte-sliced first line just fails to
/// parse). The cheap `event_msg` substring pre-filter skips the parse on the noise.
pub fn last_turn_event(text: &str) -> Option<&'static str> {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Payload<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
    }
    text.split('\n').rev().find_map(|line| {
        if js_trim(line).is_empty() || !line.contains("event_msg") {
            return None;
        }
        let mut scratch = None;
        let row = from_object_text::<Row<'_>>(line, &mut scratch)?;
        if row.kind.get() != Some("event_msg") {
            return None;
        }
        let mut payload_scratch = None;
        let payload = from_object_text::<Payload<'_>>(row.payload?.get(), &mut payload_scratch)?;
        let kind = payload.kind.get()?;
        TURN_EVENTS.into_iter().find(|e| *e == kind)
    })
}

/// `codexTurnActiveFromTail(tail, silentForMs)`: is a turn open? `silent_for_ms` (now − the rollout's
/// mtime) is consulted only when the tail carries no turn boundary.
pub fn turn_active_from_tail(tail: &str, silent_for_ms: f64) -> bool {
    match last_turn_event(tail) {
        // A turn is open (a trailing token_count/… is noise).
        Some("task_started") => true,
        // task_complete / turn_aborted: the turn ended.
        Some(_) => false,
        // No boundary. A fresh rollout (session_meta only) is idle however recently it was created; a
        // boundary-less tail WITH turn traffic is open only while the file is still being written.
        None => {
            silent_for_ms < ROLLOUT_IDLE_SILENCE_MS
                && (tail.contains("\"response_item\"") || tail.contains("\"event_msg\""))
        }
    }
}

/// `codexPidTurnActive(pid)`: does the Codex TUI `pid` have a turn genuinely in flight? The rollout is its
/// open fd, else the newest rollout for its cwd. No locatable or readable rollout is idle: an open turn
/// cannot be PROVEN, and idle is the safe default.
pub fn pid_turn_active(pid: Pid, codex_home: &str, now: UnixMillis) -> bool {
    let Some(rollout) = rollout::rollout_for_pid(pid, codex_home) else {
        return false;
    };
    let Ok(tail) = fsx::read_suffix(&rollout, TURN_STATE_TAIL_BYTES) else {
        return false;
    };
    let Some(mtime) = mtime_ms(&rollout) else {
        return false;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let now = now.0 as f64;
    turn_active_from_tail(&tail, now - mtime)
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTED: &str = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
    const DONE: &str = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
    const ABORTED: &str = r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#;
    const TOKENS: &str = r#"{"type":"event_msg","payload":{"type":"token_count"}}"#;
    const META: &str = r#"{"type":"session_meta","payload":{"id":"x"}}"#;

    #[test]
    fn the_turn_state_matrix() {
        assert_eq!(
            last_turn_event(&[STARTED, DONE, TOKENS].join("\n")),
            Some("task_complete")
        );
        assert_eq!(
            last_turn_event(&[DONE, STARTED].join("\n")),
            Some("task_started")
        );
        assert_eq!(last_turn_event("{\"type\":\"event_msg\",\"pay"), None);
        assert!(turn_active_from_tail(&[STARTED, TOKENS].join("\n"), 1e9));
        assert!(!turn_active_from_tail(&[STARTED, DONE].join("\n"), 0.0));
        assert!(!turn_active_from_tail(&[STARTED, ABORTED].join("\n"), 0.0));
        // No boundary: open only while traffic is still being written.
        assert!(turn_active_from_tail(TOKENS, 29_999.0));
        assert!(!turn_active_from_tail(TOKENS, 30_000.0));
        assert!(!turn_active_from_tail(META, 0.0), "a fresh rollout is idle");
    }

    #[test]
    fn an_unlocatable_rollout_is_idle() {
        assert!(!pid_turn_active(Pid(0), "/nowhere", UnixMillis(0)));
    }
}
