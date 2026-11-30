//! The undelivered-done net (`correctPendingDone`, `shouldPendingDoneCheck`, `pendingDoneSettleWrite`,
//! `pendingDoneRetryWrite`; `cc-watchdog.ts:2942-3156`, `:189-214`).
//!
//! The hook writes the done record BEFORE its own 2 s POST and stamps `donePending` when that POST fails;
//! this net pays the debt. SCOPE: done ONLY. An `op:"end"` DELETES the record, so a failed end has no local
//! retry handle at all; the dead-pid reap, the 24 h stale path and the worker's own eviction are its
//! backstops. Agent-agnostic: the debt is created identically by the Claude hook, the Codex hook and the
//! codex-notify backstop, and the rebuilt done restamps the record's agent either way.

use std::path::Path;

use serde::Serialize;

use crate::base::clock::UnixMillis;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::snapshot::{
    is_done_state, persisted_done_attempts, read_record_at, record_moved_since, write_record_at,
};
use crate::helper::envelope;
use crate::helper::post::{self, PostDetail, PostOutcome};
use crate::helper::run::Cycle;

/// Bound on the re-POST (`PENDING_DONE_MAX_ATTEMPTS`), sharing the interrupt and idle-reap nets' counter
/// (the three can never own the same record at once: this one requires a done state, the other two exclude
/// it). 5 sweeps ≈ 25 s absorbs the transient blip that caused the miss; past that the pairing is
/// unreachable for this event, so the debt is dropped and the record pinned settled rather than re-POSTing
/// a doomed done every 5 s forever.
pub const PENDING_DONE_MAX_ATTEMPTS: u32 = 5;

/// Age grace (`PENDING_DONE_GRACE_MS`): a debt younger than this may simply be the hook's own send still in
/// flight; re-POSTing then only duplicates it (and burns an attempt).
pub const PENDING_DONE_GRACE_MS: f64 = 4000.0;

/// `shouldPendingDoneCheck`: only the pessimistic marker matters (the record is already terminal done).
/// Provisional discovery rows are excluded: discovery POSTs their done BEFORE writing the record, so they
/// never carry the marker, and re-POSTing for one would fight the reconcile machinery.
pub fn should_pending_done_check(record: &Record) -> bool {
    record.done_pending() && !record.provisional()
}

/// `pendingDoneSettleWrite(snapshot, fresh, settled)`: what to WRITE after a delivered (or capped) done.
///  - re-read unavailable → the `settled` snapshot rewrite (the guard can only ever REDUCE clobber);
///  - unchanged → `settled`;
///  - moved and no longer done (a prompt landed mid-POST) → nothing: stamping the snapshot back would flip
///    a live `working` session to `done` and self-silence every net;
///  - moved but still done → clear ONLY the debt on the FRESH record, and only while it still carries one.
pub fn pending_done_settle_write(
    snapshot: &Record,
    fresh: Option<Record>,
    settled: Record,
) -> Option<Record> {
    let Some(mut fresh) = fresh else {
        return Some(settled);
    };
    if !record_moved_since(snapshot, &fresh) {
        return Some(settled);
    }
    if !is_done_state(&fresh) || !fresh.done_pending() {
        return None;
    }
    fresh.patch(&[
        ("donePending", FieldValue::Absent),
        ("doneAttempts", FieldValue::Absent),
    ]);
    Some(fresh)
}

/// `pendingDoneRetryWrite(snapshot, fresh, attempts)`: the bumped counter after a failed re-POST, on
/// whichever record is current; a session that moved on to `working` gets nothing (the in-memory mirror
/// still bounds the retry).
pub fn pending_done_retry_write(
    snapshot: &Record,
    fresh: Option<Record>,
    attempts: u32,
) -> Option<Record> {
    let mut base = match fresh {
        // A new record must be built from the borrowed snapshot: the copy is the write.
        None => snapshot.clone(),
        Some(fresh) if !record_moved_since(snapshot, &fresh) || is_done_state(&fresh) => fresh,
        Some(_) => return None,
    };
    base.patch(&[("doneAttempts", FieldValue::Int(i64::from(attempts)))]);
    Some(base)
}

/// The `pending-done` line: `{event, sessionId, outcome, attempts?, delivered, held?, at?, status?, error?,
/// ms?}`. One per attempt, whatever happens: "did this done ever reach the worker" is exactly the question
/// a vanished row raises, and `status` / `error` / `ms` say WHY (a 2.00 s "failed" used to be a guess).
#[derive(Debug, Serialize)]
struct PendingDoneTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempts: Option<u32>,
    delivered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    held: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
    /// The worker dropped this done as a watchdog restatement (D78).
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped: Option<&'static str>,
    /// This line is the D78 re-introduction (start, then the done again): the last POST of the two.
    #[serde(skip_serializing_if = "Option::is_none")]
    reintroduced: Option<bool>,
}

impl<'a> PendingDoneTrace<'a> {
    fn new(id: &'a SessionId, outcome: &'static str) -> Self {
        Self {
            event: "pending-done",
            session_id: id.as_str(),
            outcome,
            attempts: None,
            delivered: false,
            held: None,
            at: None,
            status: None,
            error: None,
            ms: None,
            dropped: None,
            reintroduced: None,
        }
    }

    fn attempt(
        id: &'a SessionId,
        outcome: PostOutcome,
        attempts: u32,
        at: Option<f64>,
        detail: &PostDetail,
    ) -> Self {
        Self {
            attempts: Some(attempts),
            delivered: outcome == PostOutcome::Delivered,
            at,
            status: detail.status,
            error: detail.error.map(post::PostError::as_str),
            ms: detail.ms,
            dropped: detail.restated.then_some(post::RESTATEMENT_DROP),
            ..Self::new(id, outcome.as_str())
        }
    }
}

/// D78: the worker answered the done `dropped:"watchdog-restatement"`, so it has NO row for this session:
/// the hook's start never reached it (both frames failed, and the done record wiped the start's own
/// `updatePending` debt), or the row was dismissed or evicted before this turn. The worker drops a watchdog
/// done for an unknown session by design (no resurrection from bookkeeping), so re-sending it again would
/// lose the turn for good. But this debt is a REAL Stop the relay never heard, which the hook's own done
/// would have reported. So the net introduces the session the way the hook would have, all `x-cc-role:
/// watchdog`: an `op:"start"` with a fresh working blob (a watchdog start for an unknown id is discovery,
/// which the worker accepts), then the done again with a `ts` strictly above the start's. That done is a
/// working → done TRANSITION, the same frame a Claude done re-send is, so the phone's "Task finished"
/// behaves the same. Returns the last POST's outcome (the start's, when it did not land); the caller settles
/// or retries on it exactly as for a plain re-send.
async fn reintroduce(
    cx: &mut Cycle<'_>,
    id: &SessionId,
    record: &Record,
    attempts: u32,
    at: Option<f64>,
) -> PostOutcome {
    let agent = envelope::record_agent(record);
    let start_ts = cx.env.now();
    let bridge_down = cx.state.codex_bridge_down;
    let Some(mut start) = envelope::working(
        id,
        record,
        agent,
        start_ts,
        &cx.config.e2e_key,
        None,
        bridge_down,
    ) else {
        return PostOutcome::Failed; // the seal failed: retried next sweep, inside the cap
    };
    // Same key, same place: the working envelope with only its op changed.
    start.insert("op".to_owned(), "start".into());
    let (mut outcome, mut detail) = post::post_event(cx, start, post::SLOW_POST_TIMEOUT).await;
    if outcome == PostOutcome::Delivered {
        // Strictly above the start's ts: a session's ts only ever rises (and a done older than the row it
        // closes would be dropped as stale).
        let done_ts = UnixMillis(cx.env.now().0.max(start_ts.0 + 1));
        let Some(done) = envelope::done(
            id,
            record,
            agent,
            done_ts,
            &cx.config.e2e_key,
            at,
            None,
            bridge_down,
        ) else {
            return PostOutcome::Failed;
        };
        (outcome, detail) = post::post_event(cx, done, post::SLOW_POST_TIMEOUT).await;
    }
    cx.env.trace(&PendingDoneTrace {
        reintroduced: Some(true),
        ..PendingDoneTrace::attempt(id, outcome, attempts, at, &detail)
    });
    outcome
}

/// `correctPendingDone`. The session is already DECIDED done (a real Stop produced it), so the only
/// question is delivery:
///  - delivered → clear `donePending` (and `doneAttempts`) and pin the record settled done;
///  - failed    → BOUNDED retry: bump `doneAttempts`, keep the marker, retry next sweep;
///  - capped    → stop sending and clear the marker anyway, pinning the record settled: a cleared marker
///    also un-blocks the retire net so the row still resolves offline.
///
/// The re-POSTed blob's `at` is FROZEN at `record.ts` (the real event time, epoch seconds): the done
/// happened when the Stop hook fired, possibly many sweeps ago, and stamping "now" would make the phone
/// show a freshly-finished row that never ages out.
pub async fn correct(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Fix {
    if !should_pending_done_check(record) {
        return Fix::Uncorrected;
    }
    // THE COURIER GATE: the hook's done frame is still in the outbox or on its way, so the debt is being
    // paid right now. "pending", like the age grace: this net keeps owning the session for the sweep (so
    // the retire net stays off it) and re-checks next sweep. Untraced: not an attempt.
    // D77: the live check too, as the greet's (a hook's done frame queued after the courier's last scan).
    if super::courier_owns_now(cx, id) {
        return Fix::Pending;
    }
    // THE AGE GRACE: the hook's own POST may still be in flight. A non-numeric ts is NaN arithmetic in
    // TypeScript: never inside the grace.
    if let Some(ts) = record.number_field("ts") {
        let age = f64_of(now.0) - ts;
        if (0.0..PENDING_DONE_GRACE_MS).contains(&age) {
            return Fix::Pending;
        }
    }
    // THE LIVE-HOLD GATE. Re-paying the done debt over an open Allow/Deny card costs the user the only
    // frame they can answer, and the debt is DURABLE, so deferring costs one sweep and loses nothing.
    // "pending", NOT "uncorrected", and that is the load-bearing part: "pending" makes this net the
    // session's OWNER for the sweep, which is what stands the retire net down. A donePending record is
    // terminal-done by construction, so an hour-old one is retire-eligible, and a retire would DELETE the
    // row out from under the open prompt, the same P0 wearing an `op:"end"`.
    if decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now) {
        cx.env.trace(&PendingDoneTrace {
            held: Some(true),
            ..PendingDoneTrace::new(id, "held")
        });
        return Fix::Pending;
    }
    // The settled record: the debt dropped and the terminal done state pinned (the hook already wrote
    // these, but a helper rewrite since could have moved them). Only ever written after the stale-snapshot
    // guard proves the record has not moved under us.
    let mut settled = record.clone();
    settled.patch(&[
        ("lastEvent", FieldValue::Text("done")),
        ("sentDone", FieldValue::Bool(true)),
        ("op", FieldValue::Text("done")),
        ("donePending", FieldValue::Absent),
        ("doneAttempts", FieldValue::Absent),
    ]);
    // Bound against disk AND memory, so a record rewrite that never lands cannot unbound the retry.
    let attempts = cx
        .state
        .effective_done_attempts(id, persisted_done_attempts(record));
    if attempts >= PENDING_DONE_MAX_ATTEMPTS {
        let Some(write) = pending_done_settle_write(record, read_record_at(path), settled) else {
            // The record moved on (a live session owns it now): stop counting.
            cx.state.clear_done_attempts(id);
            return Fix::Pending;
        };
        // A settle that did not land keeps the in-memory count, so the cap holds on a read-only disk.
        if write_record_at(path, &write).is_ok() {
            cx.state.clear_done_attempts(id);
        }
        // The done NEVER reached the worker and never will: only the local record now says "done".
        cx.env.trace(&PendingDoneTrace {
            attempts: Some(attempts),
            ..PendingDoneTrace::new(id, "capped")
        });
        return Fix::Pending;
    }
    // A corrupt record with no numeric ts simply omits `at` (the phone then uses its own receipt time).
    let at = record.number_field("ts").map(|ts| (ts / 1000.0).floor());
    let Some(done) = envelope::done(
        id,
        record,
        envelope::record_agent(record),
        cx.env.now(),
        &cx.config.e2e_key,
        at,
        None,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected; // the seal failed: TypeScript's catch-all
    };
    let (outcome, detail) = post::post_event(cx, done, post::SLOW_POST_TIMEOUT).await;
    cx.env.trace(&PendingDoneTrace::attempt(
        id, outcome, attempts, at, &detail,
    ));
    let outcome = if outcome == PostOutcome::Delivered && detail.restated {
        reintroduce(cx, id, record, attempts, at).await
    } else {
        outcome
    };
    match outcome {
        // Pairing gone → bubble up so the loop can tear down.
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Delivered => {
            // RE-READ before writing: the POST took up to 5 s, and a prompt landing in that window already
            // flipped this record to `working`. A failed rewrite only re-POSTs the same done next sweep,
            // which the worker drops.
            if let Some(write) = pending_done_settle_write(record, read_record_at(path), settled) {
                let _ = write_record_at(path, &write);
            }
            cx.state.clear_done_attempts(id);
            Fix::Corrected
        }
        PostOutcome::Failed => {
            let retry = pending_done_retry_write(record, read_record_at(path), attempts + 1);
            // Memory first: the bound holds even if the counter write below fails.
            cx.state.note_done_attempt(id, attempts + 1);
            if let Some(retry) = retry {
                let _ = write_record_at(path, &retry);
            }
            Fix::Pending
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn f64_of(ms: i64) -> f64 {
    ms as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::Value;

    fn rec(v: &Value) -> Option<Record> {
        Record::parse(&v.to_string())
    }

    fn json(r: Option<Record>) -> String {
        r.map_or_else(|| "null".to_owned(), |r| r.to_json().unwrap())
    }

    #[test]
    fn should_pending_done_check_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            if !str_at(&row, "/name").starts_with("shouldPendingDoneCheck") {
                continue;
            }
            let record = rec(&row["input"]["record"]).unwrap();
            assert_eq!(
                Value::Bool(should_pending_done_check(&record)),
                row["expected"]
            );
            checked += 1;
        }
        assert_eq!(checked, 2);
    }

    /// `ledger-watchdog-records.json`: the whole stale-snapshot matrix, compared as JSON text so the key
    /// order counts.
    #[test]
    fn settle_and_retry_write_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-records.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            let snapshot = rec(&input["snapshot"]);
            let got = if name.starts_with("pendingDoneSettleWrite") {
                pending_done_settle_write(
                    snapshot.as_ref().unwrap(),
                    rec(&input["fresh"]),
                    rec(&input["settled"]).unwrap(),
                )
            } else if name.starts_with("pendingDoneRetryWrite") {
                let attempts = u32::try_from(input["attempts"].as_u64().unwrap()).unwrap();
                pending_done_retry_write(snapshot.as_ref().unwrap(), rec(&input["fresh"]), attempts)
            } else {
                continue;
            };
            assert_eq!(json(got), to_js_json(&row["expected"]).unwrap(), "{name}");
            checked += 1;
        }
        assert_eq!(checked, 9);
    }

    #[test]
    fn trace_lines_keep_typescript_key_order() {
        let id = SessionId::parse("s1").unwrap();
        let held = PendingDoneTrace {
            held: Some(true),
            ..PendingDoneTrace::new(&id, "held")
        };
        assert_eq!(
            to_js_json(&held).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"held","delivered":false,"held":true}"#
        );
        let capped = PendingDoneTrace {
            attempts: Some(5),
            ..PendingDoneTrace::new(&id, "capped")
        };
        assert_eq!(
            to_js_json(&capped).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"capped","attempts":5,"delivered":false}"#
        );
        let detail = PostDetail {
            status: Some(503),
            error: None,
            ms: Some(12),
            restated: false,
        };
        let line =
            PendingDoneTrace::attempt(&id, PostOutcome::Failed, 2, Some(1_700_000_000.0), &detail);
        assert_eq!(
            to_js_json(&line).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"failed","attempts":2,"delivered":false,"at":1700000000,"status":503,"ms":12}"#
        );
        let restated = PostDetail {
            status: Some(200),
            error: None,
            ms: Some(3),
            restated: true,
        };
        let dropped = PendingDoneTrace::attempt(
            &id,
            PostOutcome::Delivered,
            0,
            Some(1_700_000_000.0),
            &restated,
        );
        assert_eq!(
            to_js_json(&dropped).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"delivered","attempts":0,"delivered":true,"at":1700000000,"status":200,"ms":3,"dropped":"watchdog-restatement"}"#
        );
        let reintroduced = PendingDoneTrace {
            reintroduced: Some(true),
            ..PendingDoneTrace::attempt(
                &id,
                PostOutcome::Delivered,
                0,
                Some(1_700_000_000.0),
                &PostDetail {
                    status: Some(200),
                    ms: Some(4),
                    ..PostDetail::default()
                },
            )
        };
        assert_eq!(
            to_js_json(&reintroduced).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"delivered","attempts":0,"delivered":true,"at":1700000000,"status":200,"ms":4,"reintroduced":true}"#
        );
    }
}
