//! The heartbeats (`shouldHeartbeat`, `isWaitingSession`, `shouldWaitingHeartbeat`, `shouldGreetHeartbeat`,
//! `heartbeatKind`, and the beat block of `sweep`; `cc-watchdog.ts:3637-3803`, `:4033-4064`).
//!
//! Three healthy situations fire no hook for long stretches (a 30-minute subagent, a long tool-less
//! generation, a pending permission). The island's server-side stale-date (600 s) is re-armed only by an
//! inbound push, so the helper re-sends the session's LAST blob verbatim (same op/prio, so a heartbeat
//! never flips the state) from the one side that knows the process is alive.

use serde::Serialize;

use crate::base::clock::UnixMillis;
use crate::base::seams::scaled;
use crate::session::SessionId;
use crate::session::record::Record;
use crate::wire::envelope::Op;

use super::idle_reap::is_idle_reap_eligible;
use super::pending_update::{note_resend, resend_allowed};
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// How long a session must be event-quiet before it is heartbeated, and the per-session throttle
/// (`HEARTBEAT_AFTER_MS`): far above a live session's hook cadence, well inside the 600 s stale-date.
pub const HEARTBEAT_AFTER_MS: i64 = 300_000;

/// The pairing-wide fast-beat interval while a session waits on the user (`WAITING_HEARTBEAT_AFTER_MS`,
/// scaled by `NOMO_TIME_SCALE`).
const WAITING_HEARTBEAT_AFTER_MS: f64 = 5_000.0;

/// `HeartbeatKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeatKind {
    None,
    /// Quiet for 5 minutes: the long budget, gated by the shared back-off.
    Stale,
    /// Parked on the user: the pairing's fast beat (command pickup latency).
    Waiting,
    /// The one-shot beat for a pairing (or a LAN hint) this process has not fed yet.
    Greet,
}

/// `record.doneAttempts > 0` (an in-flight corrective done owns the session).
fn corrective_in_flight(record: &Record) -> bool {
    record.number_field("doneAttempts").is_some_and(|n| n > 0.0)
}

fn quiet_for(record: &Record, now: UnixMillis) -> Option<f64> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let now = now.0 as f64;
    record.number_field("ts").map(|ts| now - ts)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn since(now: UnixMillis, then: UnixMillis) -> f64 {
    (now.0 - then.0) as f64
}

/// `shouldHeartbeat`.
pub fn should_heartbeat(
    record: &Record,
    now: UnixMillis,
    last: Option<UnixMillis>,
    owned: bool,
) -> bool {
    let after = f64_ms(HEARTBEAT_AFTER_MS);
    record.op() != Some(Op::Done)
        && !corrective_in_flight(record)
        && !is_idle_reap_eligible(record, now)
        && !owned
        && quiet_for(record, now).is_some_and(|q| q >= after)
        && last.is_none_or(|l| since(now, l) >= after)
}

/// `isWaitingSession`: parked on the user (permission, question, Codex plan picker), never a terminal row.
pub fn is_waiting_session(record: &Record) -> bool {
    if record.op() == Some(Op::Done) || record.last_event() == Some("done") {
        return false;
    }
    record.last_event() == Some("needsAttention")
        || record.pending_plan_picker()
        || record.number_field("prio") == Some(1.0)
}

/// `shouldWaitingHeartbeat`. `interval_ms` is the scaled `WAITING_HEARTBEAT_AFTER_MS`.
pub fn should_waiting_heartbeat(
    record: &Record,
    now: UnixMillis,
    last_waiting: Option<UnixMillis>,
    owned: bool,
    interval_ms: f64,
) -> bool {
    is_waiting_session(record)
        && !corrective_in_flight(record)
        && !is_idle_reap_eligible(record, now)
        && !owned
        && quiet_for(record, now).is_some_and(|q| q >= interval_ms)
        && last_waiting.is_none_or(|l| since(now, l) >= interval_ms)
}

/// `shouldGreetHeartbeat`: skips both quiet gates, keeps every ownership guard.
pub fn should_greet_heartbeat(
    record: &Record,
    now: UnixMillis,
    pairing_is_new: bool,
    owned: bool,
) -> bool {
    pairing_is_new
        && record.op() != Some(Op::Done)
        && !corrective_in_flight(record)
        && !is_idle_reap_eligible(record, now)
        && !owned
        && record.number_field("ts").is_some()
}

/// D38, refined (NOM-246): has this session's record file been written within the hook's own send
/// window? A hook writes its record FIRST and its frame after (plan 3.5 step 8: the record before anything
/// is sent), so a greet sweep landing in that gap sees the record but no frame yet: the owner check passes
/// and the greet, sent with a NEWER `ts`, gets the hook's own frame dropped as stale. The window is the
/// undelivered-done net's grace ([`super::pending_done::PENDING_DONE_GRACE_MS`]: room for the hook's own
/// 2 s send, the direct-POST fallback included), so the helper waits out a hook's send by one rule for both
/// of its sends whose role decides what the phone shows. The LIVE file is asked (not the sweep's snapshot),
/// so a hook that rewrote the record after the sweep listed it is seen too. A greet is only ever delayed
/// to a later sweep, never lost; a record that cannot be stat'ed is gone and takes no greet. A modification
/// time far in the future (a clock set back) does not hold the greet off.
pub fn record_written_recently(path: &std::path::Path) -> bool {
    let Ok(modified) = std::fs::symlink_metadata(path).and_then(|m| m.modified()) else {
        return true;
    };
    let distance = match std::time::SystemTime::now().duration_since(modified) {
        Ok(age) => age,
        Err(ahead) => ahead.duration(),
    };
    distance.as_secs_f64() * 1000.0 < super::pending_done::PENDING_DONE_GRACE_MS
}

/// `heartbeatKind`: stale wins over waiting, which wins over greet (one POST says it all).
pub fn heartbeat_kind_with(
    record: &Record,
    now: UnixMillis,
    last: Option<UnixMillis>,
    last_waiting: Option<UnixMillis>,
    owned: bool,
    greet: bool,
    waiting_interval_ms: f64,
) -> BeatKind {
    if should_heartbeat(record, now, last, owned) {
        BeatKind::Stale
    } else if should_waiting_heartbeat(record, now, last_waiting, owned, waiting_interval_ms) {
        BeatKind::Waiting
    } else if should_greet_heartbeat(record, now, greet, owned) {
        BeatKind::Greet
    } else {
        BeatKind::None
    }
}

/// [`heartbeat_kind_with`] at the production waiting interval (the sweep passes the scaled one through
/// [`beat`]'s caller; see `sweep.rs`).
pub fn heartbeat_kind(
    record: &Record,
    now: UnixMillis,
    last: Option<UnixMillis>,
    last_waiting: Option<UnixMillis>,
    owned: bool,
    greet: bool,
) -> BeatKind {
    heartbeat_kind_with(
        record,
        now,
        last,
        last_waiting,
        owned,
        greet,
        WAITING_HEARTBEAT_AFTER_MS,
    )
}

/// The waiting interval under `NOMO_TIME_SCALE`.
pub fn waiting_interval_ms(time_scale: f64) -> f64 {
    scaled(WAITING_HEARTBEAT_AFTER_MS, time_scale)
}

/// What [`beat`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beat {
    /// Nothing sent (no beat due, the back-off held a stale beat, or the record has no blob / another
    /// pairing's blob).
    NotSent,
    /// A POST went out and did not land (timeout, 5xx, no relay): the beat is still owed.
    Failed,
    Delivered,
    Revoked,
}

/// `{event:"heartbeat", sessionId, outcome, status?, error?, ms?, backoffMs}` for a failed stale beat.
#[derive(Debug, Serialize)]
struct HeartbeatTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
    #[serde(rename = "backoffMs")]
    backoff_ms: f64,
}

/// Send the beat `kind` names. A failed beat mutates NOTHING (not the record, not the throttle), so it is
/// retried next sweep; the caller stamps the throttles on delivery.
pub async fn beat(
    cx: &mut Cycle<'_>,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
    kind: BeatKind,
) -> Beat {
    if kind == BeatKind::None {
        return Beat::NotSent;
    }
    // The staleness beat is the only thing keeping a hook-quiet row armed, so it gets the long budget and,
    // in exchange, shares the debt nets' back-off (an offline Mac is not charged 5 s per row per sweep).
    let slow = kind == BeatKind::Stale;
    if slow && !resend_allowed(&cx.state.resend, now) {
        return Beat::NotSent;
    }
    // A marked Codex question is withheld its mark while a hold is live (the card is the truth).
    let held = record.text_field("attentionKind") == Some("userInput")
        && super::hold_prune::decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now);
    let Some(envelope) =
        envelope::heartbeat(id, record, cx.env.now(), Some(&cx.config.pairing_id), held)
    else {
        return Beat::NotSent;
    };
    let timeout = if slow {
        post::SLOW_POST_TIMEOUT
    } else {
        post::POST_TIMEOUT
    };
    let (outcome, detail) = post::post_event(cx, envelope, timeout).await;
    if slow && outcome != PostOutcome::Revoked {
        let backoff_ms = note_resend(
            &cx.state.resend,
            outcome == PostOutcome::Delivered,
            now,
            cx.env.seams.poll_ms,
            cx.env.seams.time_scale,
        );
        if outcome != PostOutcome::Delivered {
            cx.env.trace(&HeartbeatTrace {
                event: "heartbeat",
                session_id: id.as_str(),
                outcome: outcome.as_str(),
                status: detail.status,
                error: detail.error.map(post::PostError::as_str),
                ms: detail.ms,
                backoff_ms,
            });
        }
    }
    match outcome {
        PostOutcome::Delivered => Beat::Delivered,
        PostOutcome::Revoked => Beat::Revoked,
        PostOutcome::Failed => Beat::Failed,
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a constant of a few minutes in ms"
)]
const fn f64_ms(ms: i64) -> f64 {
    ms as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(json: &str) -> Record {
        Record::parse(json).unwrap()
    }

    #[test]
    fn the_cadence_matrix() {
        let now = UnixMillis(10_000_000);
        let quiet =
            rec(r#"{"op":"update","prio":0,"ts":9600000,"lastEvent":"working","agent":"codex"}"#);
        assert_eq!(
            heartbeat_kind(&quiet, now, None, None, false, false),
            BeatKind::Stale
        );
        assert_eq!(
            heartbeat_kind(&quiet, now, Some(UnixMillis(9_800_000)), None, false, false),
            BeatKind::None,
            "throttled"
        );
        assert_eq!(
            heartbeat_kind(&quiet, now, None, None, true, false),
            BeatKind::None,
            "a net owns it"
        );
        let done = rec(r#"{"op":"done","ts":1,"agent":"codex"}"#);
        assert_eq!(
            heartbeat_kind(&done, now, None, None, false, true),
            BeatKind::None
        );
        let waiting = rec(
            r#"{"op":"update","prio":1,"ts":9990000,"lastEvent":"needsAttention","agent":"codex"}"#,
        );
        assert_eq!(
            heartbeat_kind(&waiting, now, None, None, false, false),
            BeatKind::Waiting
        );
        assert_eq!(
            heartbeat_kind(
                &waiting,
                now,
                None,
                Some(UnixMillis(9_998_000)),
                false,
                false
            ),
            BeatKind::None,
            "the pairing fast-beat within the interval"
        );
        let fresh =
            rec(r#"{"op":"update","prio":0,"ts":9999000,"lastEvent":"working","agent":"codex"}"#);
        assert_eq!(
            heartbeat_kind(&fresh, now, None, None, false, true),
            BeatKind::Greet
        );
        assert_eq!(
            heartbeat_kind(&fresh, now, None, None, false, false),
            BeatKind::None
        );
        let retrying = rec(r#"{"op":"update","ts":1,"doneAttempts":2,"agent":"codex"}"#);
        assert_eq!(
            heartbeat_kind(&retrying, now, None, None, false, true),
            BeatKind::None
        );
    }

    #[test]
    fn heartbeat_gate_vectors() {
        // These rows also exercise the shared idle-reap predicate (`is_idle_reap_eligible`): a row the reap
        // wants is never beaten back to "working". None of them carries a transcript, so no stat runs.
        let ms = |v: &serde_json::Value| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            v.as_f64().map(|n| UnixMillis(n as i64))
        };
        let mut seen = 0;
        for row in crate::crypto::vectors::rows("ledger-watchdog-gates.json") {
            let name = crate::crypto::vectors::str_at(&row, "/name");
            let input = &row["input"];
            let expected = &row["expected"];
            if name == "heartbeatKind waiting clock constant" {
                assert_eq!(
                    Some(waiting_interval_ms(1.0)),
                    expected["WAITING_HEARTBEAT_AFTER_MS"].as_f64()
                );
                seen += 1;
                continue;
            }
            let is = |prefix: &str| name.starts_with(prefix);
            if !(is("shouldHeartbeat") || is("heartbeatKind") || is("isWaitingSession")) {
                continue;
            }
            let record = rec(&input["record"].to_string());
            if is("isWaitingSession") {
                assert_eq!(
                    Some(is_waiting_session(&record)),
                    expected.as_bool(),
                    "{name}"
                );
                seen += 1;
                continue;
            }
            let now = ms(&input["now"]).unwrap();
            let last = ms(&input["lastHeartbeat"]);
            let owned = input["correctedThisSweep"].as_bool().unwrap();
            if is("shouldHeartbeat") {
                assert_eq!(
                    Some(should_heartbeat(&record, now, last, owned)),
                    expected.as_bool(),
                    "{name}"
                );
            } else {
                let kind = heartbeat_kind(
                    &record,
                    now,
                    last,
                    ms(&input["lastWaitingBeat"]),
                    owned,
                    input["pairingIsNew"].as_bool().unwrap(),
                );
                let literal = match kind {
                    BeatKind::None => "none",
                    BeatKind::Stale => "stale",
                    BeatKind::Waiting => "waiting",
                    BeatKind::Greet => "greet",
                };
                assert_eq!(Some(literal), expected.as_str(), "{name}");
            }
            seen += 1;
        }
        assert!(seen >= 30, "{seen}");
    }
}
