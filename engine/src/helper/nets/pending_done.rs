//! The undelivered-done net (`correctPendingDone`, `shouldPendingDoneCheck`, `pendingDoneSettleWrite`,
//! `pendingDoneRetryWrite` (retired, NOM-384); `cc-watchdog.ts:2942-3156`, `:189-214`).
//!
//! The hook writes the done record BEFORE its own 2 s POST and stamps `donePending` when that POST fails;
//! this net pays the debt. SCOPE: done ONLY. An `op:"end"` DELETES the record, so a failed end has no local
//! retry handle at all; the dead-pid reap, the 24 h stale path and the worker's own eviction are its
//! backstops. A done debt is never given up (D79): after [`PENDING_DONE_FAST_ATTEMPTS`] it keeps retrying
//! on the shared resend back-off, and the 24 h stale path is the final bound. Agent-agnostic: the debt is created identically by the Claude hook, the Codex hook and the
//! codex-notify backstop, and the rebuilt done restamps the record's agent either way.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::pending_update::{backoff_ms, frame_refused, note_long_send, resend_allowed};
use super::snapshot::{is_done_state, read_record_at, record_moved_since, write_record_at};
use crate::helper::envelope;
use crate::helper::post::{self, PostDetail, PostOutcome};
use crate::helper::run::Cycle;

/// The re-POSTs made every sweep (`PENDING_DONE_FAST_ATTEMPTS`), counted in the in-memory count the interrupt
/// and idle-reap nets share (the three can never own the same record at once: this one requires a done
/// state, the other two exclude it) and in this net's own counter file, `<id>.done-attempts`. 5 sweeps ≈
/// 25 s absorbs a transient blip.
///
/// D79: past them the debt is NOT dropped. Until NOM-246 the net gave up here and pinned the record settled,
/// so a relay outage of 30 s right after a Stop left the phone showing "working" until the 75-minute retire,
/// for every agent. Now each later attempt waits for the shared resend back-off (the update-debt net's
/// clock: 5 s doubling to 60 s, pairing-wide), so a dead pairing costs at most one done per minute, and the
/// 24 h stale path is the final bound.
///
/// NOM-264: a slow try also waits out its OWN doubling (the same 5 s to 60 s, on its own count), and feeds
/// the shared clock only when its failure says the relay cannot be reached ([`frame_refused`]). A debt
/// whose frame the relay refuses (400 "bad event") used to re-arm the shared clock on every try, so each
/// time the window opened it closed it again, and the stale heartbeats of every session listed after it in
/// the sweep never went out.
pub const PENDING_DONE_FAST_ATTEMPTS: u32 = 5;

/// Age grace (`PENDING_DONE_GRACE_MS`): a debt younger than this may simply be the hook's own send still in
/// flight; re-POSTing then only duplicates it (and burns an attempt).
pub const PENDING_DONE_GRACE_MS: f64 = 4000.0;

/// The failed-try counter's file beside the record, `<id>.done-attempts` (NOM-384). TypeScript counted the
/// tries in the record (`doneAttempts`), so every failed try rewrote the record the hook owns: a prompt the
/// hook wrote between this net's re-read and its write was reverted to the old done (the phone showed
/// "done" over the new turn), a window of up to ~250 ms on Windows, where a refused rename is retried.
/// Only this net writes the file, so the failed path writes nothing the hook owns. It still survives a
/// helper restart (or a `--sweep-once` run), so a restart does not repeat the fast tries of an old debt.
/// The sweep's listing ignores it (not `.json`), and so does the LAN feed's watcher; [`prune_orphans`]
/// removes it once its record is gone.
const COUNTER_EXT: &str = "done-attempts";

/// The counter file's body: the count and the episode it was made on (the record's `ts`, like the in-memory
/// [`crate::helper::run::DoneAttempts`]): the hook's next record has a new `ts`, so an old count never
/// bounds a new debt.
#[derive(Debug, Serialize, Deserialize)]
struct StoredAttempts {
    ts: Option<f64>,
    attempts: u32,
}

/// Counter files are a few dozen bytes.
const COUNTER_READ_LIMIT: usize = 1024;

/// `<id>.json` → `<id>.done-attempts`.
fn counter_path(record_path: &Path) -> PathBuf {
    record_path.with_extension(COUNTER_EXT)
}

/// The count stored for `record`'s episode, else 0 (missing, unreadable, corrupt or another episode's).
fn stored_attempts(counter: &Path, record: &Record) -> u32 {
    let episode = record.number_field("ts").map(f64::to_bits);
    fsx::read_limited(counter, COUNTER_READ_LIMIT)
        .ok()
        .and_then(|text| serde_json::from_str::<StoredAttempts>(&text).ok())
        .filter(|stored| stored.ts.map(f64::to_bits) == episode)
        .map_or(0, |stored| stored.attempts)
}

fn store_attempts(counter: &Path, record: &Record, attempts: u32) -> io::Result<()> {
    let stored = StoredAttempts {
        ts: record.number_field("ts"),
        attempts,
    };
    let text = serde_json::to_string(&stored).map_err(io::Error::other)?;
    fsx::atomic_write(counter, text.as_bytes(), Some(MODE_OWNER_ONLY))
}

/// Housekeeping off the sweep's one listing: remove every counter file whose record is gone (a `SessionEnd`
/// deleted it, or the sweep's own reap). Counter files exist only while a debt failed, so this is
/// usually a scan that matches nothing.
pub fn prune_orphans(dir: &Path, names: &[String]) {
    for name in names {
        // `s1.done-attempts` → `s1.`, the stem of `s1.json`.
        let Some(stem) = name.strip_suffix(COUNTER_EXT) else {
            continue;
        };
        if !names
            .iter()
            .any(|other| other.strip_suffix("json") == Some(stem))
        {
            // Best-effort: one already gone is fine.
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
}

/// `shouldPendingDoneCheck`: only the pessimistic marker matters (the record is already terminal done).
/// Provisional discovery rows are excluded: discovery POSTs their done BEFORE writing the record, so they
/// never carry the marker, and re-POSTing for one would fight the reconcile machinery.
pub fn should_pending_done_check(record: &Record) -> bool {
    record.done_pending() && !record.provisional()
}

/// `pendingDoneSettleWrite(snapshot, fresh, settled)`: what to WRITE after a delivered done.
///  - re-read unavailable → nothing: a record that is GONE counts as moved (a `SessionEnd` deleted it during
///    the POST, and writing would resurrect the row), as in [`super::snapshot::record_unmoved_at`].
///    TypeScript wrote `settled` here; deliberately changed (NOM-384). A record that was there but could not
///    be read keeps its debt, so the next sweep re-posts the same done, which the worker drops;
///  - unchanged → `settled`;
///  - moved and no longer done (a prompt landed mid-POST) → nothing: stamping the snapshot back would flip
///    a live `working` session to `done` and self-silence every net;
///  - moved but still done → clear ONLY the debt on the FRESH record, and only while it still carries one.
pub fn pending_done_settle_write(
    snapshot: &Record,
    fresh: Option<Record>,
    settled: Record,
) -> Option<Record> {
    let mut fresh = fresh?;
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
    /// The back-off this slow attempt armed (D79): only past the fast attempts, never on a revoke.
    #[serde(rename = "backoffMs", skip_serializing_if = "Option::is_none")]
    backoff_ms: Option<f64>,
    /// When the next slow try may go (epoch ms): the sweep's own time plus `backoffMs`, only when a failed
    /// slow try armed it. The line itself is written after the POST, so its `ts` says nothing about when
    /// the wait started.
    #[serde(rename = "retryAt", skip_serializing_if = "Option::is_none")]
    retry_at: Option<i64>,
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
            backoff_ms: None,
            retry_at: None,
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
            ..Self::new(id, outcome.as_str())
        }
    }
}

/// `correctPendingDone`. The session is already DECIDED done (a real Stop produced it), so the only
/// question is delivery:
///  - delivered → clear `donePending` (and `doneAttempts`) and pin the record settled done;
///  - failed    → bump the count (in memory and in `<id>.done-attempts`, never in the record the hook owns,
///    NOM-384), keep the marker, retry: every sweep for the first [`PENDING_DONE_FAST_ATTEMPTS`], then
///    whenever the shared resend back-off allows (D79). Never dropped: the open debt keeps the retire net
///    off the row, and the 24 h stale path is the final bound.
///
/// The done goes out through [`post::post_done`], so a relay with no row for the session gets it introduced
/// first (D78).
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
    // Bound against disk AND memory, so a counter write that never lands cannot reset the count. The
    // record's own `doneAttempts` still counts: a record an older helper wrote carries it.
    let counter = counter_path(path);
    let attempts = cx
        .state
        .effective_done_attempts(id, record)
        .max(stored_attempts(&counter, record));
    // D79: past the fast attempts, one try per window of the shared back-off. "pending" (untraced: not an
    // attempt): the net keeps owning the session, so the retire net stays off a done the relay never got.
    let slow = attempts >= PENDING_DONE_FAST_ATTEMPTS;
    if slow && !(resend_allowed(&cx.state.resend, now) && cx.state.done_retry_due(id, record, now))
    {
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
    let (outcome, detail) = post::post_done(cx, id, record, done, post::SLOW_POST_TIMEOUT).await;
    let next = attempts.saturating_add(1);
    // Only a slow attempt is paced: the fast ones are this net's own every-sweep retries.
    let backoff_ms = if slow {
        note_slow_try(cx, outcome, &detail, next, now)
    } else {
        None
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a back-off of at most 60 s in ms fits i64 exactly"
    )]
    let retry_at = backoff_ms
        .filter(|_| outcome == PostOutcome::Failed)
        .map(|wait| UnixMillis(now.0 + wait as i64));
    cx.env.trace(&PendingDoneTrace {
        backoff_ms,
        retry_at: retry_at.map(|t| t.0),
        ..PendingDoneTrace::attempt(id, outcome, attempts, at, &detail)
    });
    match outcome {
        // Pairing gone → bubble up so the loop can tear down.
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Delivered => {
            // RE-READ before writing: the POST took up to 5 s, and a prompt landing in that window already
            // flipped this record to `working`, or a `SessionEnd` deleted it. A failed rewrite only re-POSTs
            // the same done next sweep, which the worker drops. The counter file goes below either way.
            if let Some(write) = pending_done_settle_write(record, read_record_at(path), settled) {
                let _ = write_record_at(path, &write);
            }
            cx.state.clear_done_attempts(id);
            // Already gone (no try ever failed) is the common case.
            let _ = std::fs::remove_file(&counter);
            Fix::Corrected
        }
        PostOutcome::Failed => {
            // Memory first: the count holds even if the counter write below fails. Counted on the
            // snapshot's episode: a prompt that landed meanwhile has a new `ts`, so the count stays behind.
            cx.state.note_done_attempt(id, record, next);
            if let Some(at) = retry_at {
                cx.state.delay_done_retry(id, at);
            }
            let _ = store_attempts(&counter, record, next);
            Fix::Pending
        }
    }
}

/// Pace one slow try: the wait before this debt's next one (its own doubling: 0 once delivered), or
/// `None` for a revoke. The pairing-wide clock hears a delivery (the relay is reachable) and a failure that
/// says it is not; a frame the relay refused says nothing about the other sessions' sends.
fn note_slow_try(
    cx: &Cycle<'_>,
    outcome: PostOutcome,
    detail: &PostDetail,
    next: u32,
    now: UnixMillis,
) -> Option<f64> {
    if outcome == PostOutcome::Revoked {
        return None;
    }
    if !frame_refused(detail) {
        note_long_send(cx, outcome, now);
    }
    Some(if outcome == PostOutcome::Delivered {
        0.0
    } else {
        backoff_ms(
            next.saturating_sub(PENDING_DONE_FAST_ATTEMPTS),
            cx.env.seams.poll_ms,
            cx.env.seams.time_scale,
        )
    })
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

    /// `ledger-watchdog-records.json`: the settle write's stale-snapshot matrix, compared as JSON text so the
    /// key order counts. (TypeScript's `pendingDoneRetryWrite` rows are gone: a failed try no longer writes
    /// the record, NOM-384.)
    #[test]
    fn settle_write_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-records.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            let snapshot = rec(&input["snapshot"]);
            if !name.starts_with("pendingDoneSettleWrite") {
                continue;
            }
            let got = pending_done_settle_write(
                snapshot.as_ref().unwrap(),
                rec(&input["fresh"]),
                rec(&input["settled"]).unwrap(),
            );
            assert_eq!(json(got), to_js_json(&row["expected"]).unwrap(), "{name}");
            checked += 1;
        }
        assert_eq!(checked, 5);
    }

    /// The counter file counts only its own episode, and goes once its record is gone (NOM-384).
    #[test]
    fn the_counter_file_keeps_its_episode_and_follows_its_record() {
        let dir = crate::base::fsx::testdir::TestDir::new("done-attempts");
        let record_path = dir.path().join("s1.json");
        let counter = counter_path(&record_path);
        assert_eq!(counter, dir.path().join("s1.done-attempts"));
        let stop = Record::parse(r#"{"ts":1700000000123,"op":"done","donePending":true}"#).unwrap();
        assert_eq!(stored_attempts(&counter, &stop), 0);
        store_attempts(&counter, &stop, 3).unwrap();
        assert_eq!(stored_attempts(&counter, &stop), 3);
        let next_turn =
            Record::parse(r#"{"ts":1700000009999,"op":"done","donePending":true}"#).unwrap();
        assert_eq!(stored_attempts(&counter, &next_turn), 0);
        let untimed = Record::parse(r#"{"op":"done"}"#).unwrap();
        store_attempts(&counter, &untimed, 2).unwrap();
        assert_eq!(stored_attempts(&counter, &untimed), 2);
        assert_eq!(stored_attempts(&counter, &stop), 0);

        let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        std::fs::write(&record_path, "{}").unwrap();
        prune_orphans(dir.path(), &names(&["s1.json", "s1.done-attempts"]));
        assert!(counter.exists());
        std::fs::remove_file(&record_path).unwrap();
        prune_orphans(
            dir.path(),
            &names(&["s1.done-attempts", "s10.json", "s1.hold"]),
        );
        assert!(!counter.exists());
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
        let slow = PendingDoneTrace {
            backoff_ms: Some(10_000.0),
            retry_at: Some(1_700_000_010_000),
            ..PendingDoneTrace::attempt(&id, PostOutcome::Failed, 6, Some(1_700_000_000.0), &detail)
        };
        assert_eq!(
            to_js_json(&slow).unwrap(),
            r#"{"event":"pending-done","sessionId":"s1","outcome":"failed","attempts":6,"delivered":false,"at":1700000000,"status":503,"ms":12,"backoffMs":10000,"retryAt":1700000010000}"#
        );
    }
}
