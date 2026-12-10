//! The undelivered-update net and the shared resend back-off (`correctPendingUpdate`,
//! `shouldPendingUpdateCheck`, `resendBackoffMs`, `resendAllowed`, `noteResend`; `cc-watchdog.ts:3158-3262`).
//!
//! The back-off clock is pairing-wide and in memory: it throttles this process's long-timeout sends (the
//! debt resends, the staleness beat, and the courier's held-`end` retries all ride it).

use std::cell::Cell;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::base::clock::UnixMillis;
use crate::base::seams::scaled;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::snapshot::{read_record_at, record_moved_since, write_record_at};
use crate::helper::envelope;
use crate::helper::post::{self, PostDetail, PostOutcome};
use crate::helper::run::Cycle;

/// `RESEND_BACKOFF_MAX_MS` before scaling: well inside the island's 600 s stale-date.
const RESEND_BACKOFF_MAX_MS: f64 = 60_000.0;

/// `resendBackoff = {failures, nextAt}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResendBackoff {
    pub failures: u32,
    pub next_at: i64,
}

/// `resendBackoffMs(failures)`: `min(POLL_MS * 2^(failures-1), RESEND_BACKOFF_MAX_MS)`, 0 for none.
/// `poll_ms` and `time_scale` are the seams (`NOMO_POLL_MS`, `NOMO_TIME_SCALE`).
pub fn backoff_ms(failures: u32, poll_ms: f64, time_scale: f64) -> f64 {
    if failures == 0 {
        return 0.0;
    }
    let doubling = 2f64.powi(i32::try_from(failures - 1).unwrap_or(i32::MAX));
    (poll_ms * doubling).min(scaled(RESEND_BACKOFF_MAX_MS, time_scale))
}

/// `resendAllowed(now)`.
pub fn resend_allowed(clock: &Cell<ResendBackoff>, now: UnixMillis) -> bool {
    now.0 >= clock.get().next_at
}

/// `noteResend(delivered, now)`: feed one long-timeout send's result in; returns the wait it armed (0 on
/// delivery).
pub fn note_resend(
    clock: &Cell<ResendBackoff>,
    delivered: bool,
    now: UnixMillis,
    poll_ms: f64,
    time_scale: f64,
) -> f64 {
    let failures = if delivered {
        0
    } else {
        clock.get().failures.saturating_add(1)
    };
    let wait = backoff_ms(failures, poll_ms, time_scale);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a back-off of at most 60 s in ms fits i64 exactly"
    )]
    let next_at = if delivered { 0 } else { now.0 + wait as i64 };
    clock.set(ResendBackoff { failures, next_at });
    wait
}

/// `shouldPendingUpdateCheck`: does this record owe the relay an update? A terminal row is the done-debt
/// net's business (a corrective that pinned `done` over a marked record leaves an inert marker the next
/// hook drops).
pub fn should_pending_update_check(record: &Record) -> bool {
    record.update_pending()
        && record.text_field("op") != Some("done")
        && record.last_event() != Some("done")
        && record.number_field("ts").is_some()
}

/// The `pending-update` and `reseal` lines: `{event, sessionId, outcome, delivered, op?, lastEvent?,
/// status?, error?, ms?, backoffMs?, retryAt?}` (no `backoffMs` on a revoke: it never feeds the back-off).
/// `op` and `lastEvent` echo the re-read record's values verbatim, whatever their type.
#[derive(Debug, Serialize)]
pub(super) struct ResendTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    outcome: &'static str,
    delivered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    op: Option<&'a Value>,
    #[serde(rename = "lastEvent", skip_serializing_if = "Option::is_none")]
    last_event: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
    #[serde(rename = "backoffMs", skip_serializing_if = "Option::is_none")]
    backoff_ms: Option<f64>,
    /// When the next long send may go (epoch ms), only after a failed one armed the back-off. The line is
    /// written after the POST, so its `ts` says nothing about when the wait started (NOM-366).
    #[serde(rename = "retryAt", skip_serializing_if = "Option::is_none")]
    retry_at: Option<i64>,
}

impl<'a> ResendTrace<'a> {
    pub(super) fn new(
        event: &'static str,
        id: &'a SessionId,
        fresh: &'a Record,
        outcome: PostOutcome,
        detail: &PostDetail,
        backoff_ms: Option<f64>,
        retry_at: Option<i64>,
    ) -> Self {
        Self {
            event,
            session_id: id.as_str(),
            outcome: outcome.as_str(),
            delivered: outcome == PostOutcome::Delivered,
            op: fresh.field("op"),
            last_event: fresh.field("lastEvent"),
            status: detail.status,
            error: detail.error.map(post::PostError::as_str),
            ms: detail.ms,
            backoff_ms,
            retry_at,
        }
    }
}

/// Did the relay answer and refuse THIS frame? Any 4xx but 401 and 403 (the pairing's credentials or
/// entitlement, which every send shares), 408 and 429 (the relay's own load), and 404/410 (a revoke, never
/// a failure). Such an answer proves the relay is reachable, so it must not close the pairing-wide window
/// (NOM-264; today only the done debt asks).
pub(super) fn frame_refused(detail: &PostDetail) -> bool {
    detail
        .status
        .is_some_and(|s| (400..500).contains(&s) && !matches!(s, 401 | 403 | 404 | 408 | 410 | 429))
}

/// When the back-off a failed long send just armed lets the next one go: the shared clock's `nextAt`.
pub(super) fn armed_retry_at(clock: &Cell<ResendBackoff>, outcome: PostOutcome) -> Option<i64> {
    (outcome == PostOutcome::Failed).then(|| clock.get().next_at)
}

/// Feed a long-timeout send into the shared back-off; a revoke never does (`None`).
pub(super) fn note_long_send(cx: &Cycle<'_>, outcome: PostOutcome, now: UnixMillis) -> Option<f64> {
    (outcome != PostOutcome::Revoked).then(|| {
        note_resend(
            &cx.state.resend,
            outcome == PostOutcome::Delivered,
            now,
            cx.env.seams.poll_ms,
            cx.env.seams.time_scale,
        )
    })
}

/// `correctPendingUpdate`: re-send the record's CURRENT blob verbatim under its current op/prio, stamped
/// NOW. "corrected" = a 2xx (the relay is current, debt cleared); "pending" = sent, not delivered (back-off
/// armed, debt kept); "uncorrected" = nothing sent this sweep.
///
/// WHY `ts` = now and NOT the record's ts: the relay drops a non-terminal frame whose ts is <= its stored
/// lastTs, and the likeliest failure on a slow path is that the relay STORED the original event and was cut
/// off by the client abort before it pushed; a record-stamped resend would then be dropped as stale and the
/// island would stay "Disconnected?".
///
/// ACCEPTED RACE: a now-stamped frame outranks anything older, so the record is re-read immediately before
/// the POST and a moved record is never sent. What remains is the few milliseconds in which a newer hook
/// has stamped its envelope but not yet written the record; it self-corrects on that session's next event.
///
/// NEVER OVER A LIVE APPROVAL: while a hold is live the relay's truth is the hold's own card, so the resend
/// is deferred (the debt is durable). NEVER A STALE SNAPSHOT: re-read before the POST and before the clear.
pub async fn correct(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Fix {
    if !should_pending_update_check(record) || !resend_allowed(&cx.state.resend, now) {
        return Fix::Uncorrected;
    }
    // THE COURIER GATE: a newer frame of this session is waiting in the outbox or on its way; it carries the
    // current state and will settle (or re-mark) the debt itself.
    if cx.courier.owns(id) {
        return Fix::Uncorrected;
    }
    // Untraced, unlike pending-done's hold line: a hold can stay open for an hour of 5 s sweeps.
    if decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now) {
        return Fix::Uncorrected;
    }
    let Some(mut fresh) = read_record_at(path) else {
        return Fix::Uncorrected;
    };
    if record_moved_since(record, &fresh) || !should_pending_update_check(&fresh) {
        return Fix::Uncorrected;
    }
    let Some(beat) =
        envelope::heartbeat(id, &fresh, cx.env.now(), Some(&cx.config.pairing_id), false)
    else {
        // No blob, or one sealed under a pairing that is gone: unsendable forever → drop the debt.
        fresh.patch(&[("updatePending", FieldValue::Absent)]);
        let _ = write_record_at(path, &fresh);
        return Fix::Uncorrected;
    };
    let (outcome, detail) = post::post_event(cx, beat, post::SLOW_POST_TIMEOUT).await;
    let backoff_ms = note_long_send(cx, outcome, now);
    cx.env.trace(&ResendTrace::new(
        "pending-update",
        id,
        &fresh,
        outcome,
        &detail,
        backoff_ms,
        armed_retry_at(&cx.state.resend, outcome),
    ));
    match outcome {
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Failed => Fix::Pending,
        PostOutcome::Delivered => {
            // Clear ONLY the marker, on the record as it is NOW, and only if no hook moved it during the
            // POST. A clear that does not land costs one redundant resend of the same blob next sweep.
            if let Some(mut after) = read_record_at(path)
                && !record_moved_since(&fresh, &after)
                && after.update_pending()
            {
                after.patch(&[("updatePending", FieldValue::Absent)]);
                let _ = write_record_at(path, &after);
            }
            Fix::Corrected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_of_the_frame_itself_spares_the_shared_clock() {
        let with = |status: Option<u16>| PostDetail {
            status,
            ..PostDetail::default()
        };
        for s in [400, 409, 413, 422] {
            assert!(frame_refused(&with(Some(s))), "{s}");
        }
        for s in [401, 403, 404, 408, 410, 429, 500, 503] {
            assert!(!frame_refused(&with(Some(s))), "{s}");
        }
        assert!(!frame_refused(&with(None)), "no answer at all");
    }

    #[test]
    fn backoff_doubles_to_its_cap_and_resets_on_delivery() {
        assert_eq!(backoff_ms(0, 5000.0, 1.0), 0.0);
        let waits: Vec<f64> = (1..=6).map(|f| backoff_ms(f, 5000.0, 1.0)).collect();
        assert_eq!(
            waits,
            [5000.0, 10_000.0, 20_000.0, 40_000.0, 60_000.0, 60_000.0]
        );
        assert_eq!(backoff_ms(40, 5000.0, 1.0), 60_000.0);
        let clock = Cell::new(ResendBackoff::default());
        assert!(resend_allowed(&clock, UnixMillis(0)));
        assert_eq!(
            note_resend(&clock, false, UnixMillis(1000), 5000.0, 1.0),
            5000.0
        );
        assert!(!resend_allowed(&clock, UnixMillis(5999)));
        assert!(resend_allowed(&clock, UnixMillis(6000)));
        assert_eq!(
            note_resend(&clock, false, UnixMillis(6000), 5000.0, 1.0),
            10_000.0
        );
        assert_eq!(
            note_resend(&clock, true, UnixMillis(7000), 5000.0, 1.0),
            0.0
        );
        assert_eq!(clock.get(), ResendBackoff::default());
    }

    /// The `retryAt` a failed resend line carries is exactly when the back-off it armed opens: its sweep's
    /// `now` plus the `backoffMs` beside it (BS-WDB-11 and BS-WDB-13 pace the next POST against it).
    #[test]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the waits here are whole milliseconds (200 ms doubling), exact in i64"
    )]
    fn a_failed_line_says_when_the_back_off_it_armed_opens() {
        let clock = Cell::new(ResendBackoff::default());
        let id = SessionId::parse("u1").unwrap();
        let fresh = Record::parse(r#"{"op":"update","lastEvent":"working"}"#).unwrap();
        let detail = PostDetail {
            status: Some(503),
            ms: Some(3),
            ..PostDetail::default()
        };
        let mut now = 1_700_000_000_000;
        for _ in 0..4 {
            let wait = note_resend(&clock, false, UnixMillis(now), 200.0, 1.0);
            let opens = now + wait as i64;
            let line = ResendTrace::new(
                "pending-update",
                &id,
                &fresh,
                PostOutcome::Failed,
                &detail,
                Some(wait),
                armed_retry_at(&clock, PostOutcome::Failed),
            );
            let json: Value =
                serde_json::from_str(&crate::base::json::to_js_json(&line).unwrap()).unwrap();
            assert_eq!(json["backoffMs"].as_f64(), Some(wait));
            assert_eq!(json["retryAt"].as_i64(), Some(opens), "wait {wait}");
            assert!(!resend_allowed(&clock, UnixMillis(opens - 1)));
            assert!(resend_allowed(&clock, UnixMillis(opens)));
            now = opens + 7;
        }
        assert_eq!(armed_retry_at(&clock, PostOutcome::Delivered), None);
        assert_eq!(armed_retry_at(&clock, PostOutcome::Revoked), None);
    }

    #[test]
    fn only_a_live_marked_record_owes_an_update() {
        let rec = |json: &str| Record::parse(json).unwrap();
        assert!(should_pending_update_check(&rec(
            r#"{"updatePending":true,"op":"update","lastEvent":"working","ts":1}"#
        )));
        for json in [
            r#"{"updatePending":true,"op":"done","ts":1}"#,
            r#"{"updatePending":true,"lastEvent":"done","ts":1}"#,
            r#"{"updatePending":true,"op":"update"}"#,
            r#"{"updatePending":"yes","op":"update","ts":1}"#,
            r#"{"op":"update","ts":1}"#,
        ] {
            assert!(!should_pending_update_check(&rec(json)), "{json}");
        }
    }

    #[test]
    fn a_revoke_line_carries_no_backoff() {
        let id = SessionId::parse("u1").unwrap();
        let fresh = Record::parse(r#"{"op":"update","lastEvent":"working"}"#).unwrap();
        let detail = PostDetail {
            status: Some(404),
            ms: Some(3),
            ..PostDetail::default()
        };
        let line = ResendTrace::new(
            "pending-update",
            &id,
            &fresh,
            PostOutcome::Revoked,
            &detail,
            None,
            None,
        );
        assert_eq!(
            crate::base::json::to_js_json(&line).unwrap(),
            r#"{"event":"pending-update","sessionId":"u1","outcome":"revoked","delivered":false,"op":"update","lastEvent":"working","status":404,"ms":3}"#
        );
    }
}
