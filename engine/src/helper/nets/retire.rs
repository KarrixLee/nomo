//! The idle-done retire (`retireDoneStale`, `isRetireEligible`, `RETIRE_AFTER_MS`; `cc-watchdog.ts:3343-3497`).
//!
//! v1.1.6 froze the reap's blob `at` so a resumed-but-idle session AGES OUT of the phone's display, but
//! that is only a phone-side VISUAL filter: the worker row the reap left behind (an `op:done`) still counts
//! against the per-pairing session cap, so enough idle-open TUIs and NEW sessions could no longer appear.
//! This net closes that gap: a session that is genuinely DONE whose last REAL event is over 1 h 15 min old
//! (pid still alive, so the dead-pid reaper never touches it) is RETIRED with a blob-less `op:end` (the
//! worker DELETES the row, unlike a passively-evicting done) carrying the FROZEN real-last-event `at`.
//! Claude and headless Codex records are deleted; an interactive Codex TUI leaves a blob-less local owner
//! marker so discovery cannot recreate it.
//!
//! Revival is intact by construction: the next genuine hook rebuilds a record whole, dropping any owner
//! marker and recreating the worker row. Working / needsAttention are NEVER retired merely for age (a
//! silent 2-h build, an unanswered permission prompt).

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::base::clock::UnixMillis;
use crate::base::json::JsonObject;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::marker::{forget_devin_grants, forget_muse_ask_lock};
use crate::session::record::Record;

use super::Retire;
use super::snapshot::{read_record_at, record_moved_since, write_record_at};
use crate::helper::codex_tui::locate_codex_owned_tui;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// `PLAN_PICKER_PENDING_MAX_MS` (1 h), the Plan-picker hard TTL, owned by the Plan-picker nets.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the constant is exactly 3_600_000.0, a whole number far inside i64"
)]
const PLAN_PICKER_PENDING_MAX_MS: i64 = super::plan_picker::PLAN_PICKER_PENDING_MAX_MS as i64;

/// How long a DONE session may sit event-idle before it is retired (`RETIRE_AFTER_MS`, 1 h 15 min). It
/// tracks the phone's own display-age filter, sits FAR above the 5 min heartbeat and the worker's one-hour
/// eviction, and well below the 24 h stale cap (the backstop for NON-done sessions).
///
/// DERIVED, NEVER LITERAL: it must stay STRICTLY GREATER than the Plan-picker hard TTL. Both were once
/// written as 1 h, and that collision was a real defect: the picker settle settled a picker exactly at its
/// TTL, so the resulting done was BORN past this horizon and the next sweep retired it (the worker deleted
/// the row) seconds later. The settle now re-stamps ts, and this margin makes the trap unreachable even if
/// a future pended-then-settled path forgets to.
pub const RETIRE_AFTER_MS: i64 = PLAN_PICKER_PENDING_MAX_MS + 15 * 60_000;

/// `isRetireEligible`: a real session or Codex provisional (never a non-Codex provisional or an existing
/// owner marker), in a terminal done state (`op` OR `lastEvent` done), whose last REAL event (`ts`, which a
/// heartbeat never rewrites) is at least [`RETIRE_AFTER_MS`] old. No numeric ts → never (the sweep's
/// un-ageable path deletes it instead).
pub fn is_retire_eligible(record: &Record, now: UnixMillis) -> bool {
    if record.retired_at().is_some() {
        return false;
    }
    // Codex provisionals are real visible done rows too: retirement turns them into the owner marker that
    // keeps discovery from recreating them while the idle TUI stays open.
    if record.provisional() && record.agent_literal() != Some("codex") {
        return false;
    }
    if record.text_field("op") != Some("done") && record.last_event() != Some("done") {
        return false;
    }
    record
        .number_field("ts")
        .is_some_and(|ts| f64_of(now.0) - ts >= f64_of(RETIRE_AFTER_MS))
}

/// `{event:"retire", reason:"idle-done", sessionId, recordTs, ageMs?, tuiPid?, outcome}`: retirement
/// DELETES the row on both sides, so without this line a vanished session is indistinguishable from one
/// that was never sent (the born-expired Plan-picker incident was invisible in the log).
#[derive(Debug, Serialize)]
struct RetireTrace<'a> {
    event: &'static str,
    reason: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    #[serde(rename = "recordTs", skip_serializing_if = "Option::is_none")]
    record_ts: Option<&'a Value>,
    #[serde(rename = "ageMs", skip_serializing_if = "Option::is_none")]
    age_ms: Option<f64>,
    #[serde(rename = "tuiPid", skip_serializing_if = "Option::is_none")]
    tui_pid: Option<u32>,
    outcome: &'static str,
}

fn breadcrumb(
    cx: &Cycle<'_>,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
    tui: Option<Pid>,
    outcome: &'static str,
) {
    cx.env.trace(&RetireTrace {
        event: "retire",
        reason: "idle-done",
        session_id: id.as_str(),
        record_ts: record.field("ts"),
        age_ms: record.number_field("ts").map(|ts| f64_of(now.0) - ts),
        tui_pid: tui.map(|p| p.0),
        outcome,
    });
}

/// A finite pid that is alive (`kill(pid, 0)`).
fn live_pid(pid: Option<f64>) -> Option<Pid> {
    pid.and_then(Pid::from_f64).filter(|p| procs::alive(*p))
}

/// The minimal retired-owner marker, exactly `{pid, machine?, label?, ts, agent:"codex", tuiPid,
/// retiredAt}` in this order: it stays in the known-record set discovery consults, but has no blob, op or
/// full text, so neither worker nor LAN can serve it.
fn owner_marker(record: &Record, tui: Pid, now: UnixMillis) -> Record {
    let mut obj = JsonObject::new();
    obj.insert("pid".to_owned(), tui.0.into());
    for key in ["machine", "label", "ts"] {
        if let Some(v) = record.field(key) {
            obj.insert(key.to_owned(), v.clone());
        }
    }
    obj.insert("agent".to_owned(), "codex".into());
    obj.insert("tuiPid".to_owned(), tui.0.into());
    obj.insert("retiredAt".to_owned(), now.0.into());
    Record::from_object(obj)
}

/// `retireDoneStale`: POST a best-effort blob-less `op:end` with the frozen `at`, then retire locally
/// whatever the answer (the worker's eviction backstops a dropped end). "retired" (the end 2xx'd),
/// "retired-offline" (it failed), "skip" (not eligible, or woken), "revoked" (404/410: the record is LEFT
/// for the teardown, like the stale path's revoke bail).
pub async fn retire_done_stale(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Retire {
    // The not-eligible return is untraced: it is every kept session on every sweep.
    if !is_retire_eligible(record, now) {
        return Retire::Skip;
    }
    let codex = record.agent_literal() == Some("codex");
    let mut tui = None;
    if codex {
        tui = live_pid(record.number_field("tuiPid"));
        if tui.is_none() {
            // No trustworthy interactive owner → an ordinary delete.
            tui = locate_codex_owned_tui(cx.env, id, record).filter(|p| procs::alive(*p));
        }
    }
    // STALE-SNAPSHOT GUARD (before the POST): the correctives ahead of us already awaited POSTs. If a real
    // hook landed since (the user woke this session up), the row is no longer a settled old done, and both
    // the end and the delete would be a lie (deleting the record also orphans the live session: no reap
    // file, no heartbeat). An unreadable re-read keeps the pre-guard behaviour.
    if let Some(before) = read_record_at(path)
        && (record_moved_since(record, &before) || !is_retire_eligible(&before, now))
    {
        breadcrumb(cx, id, record, now, tui, "skip-woken");
        return Retire::Skip;
    }
    let at = record.number_field("ts").map(|ts| (ts / 1000.0).floor());
    let end = envelope::end(id, now, Some(record), at);
    let (outcome, _detail) = post::post_event(cx, end, post::POST_TIMEOUT).await;
    if outcome == PostOutcome::Revoked {
        breadcrumb(cx, id, record, now, tui, "revoked");
        return Retire::Revoked;
    }
    // …and again immediately before the DELETE: the POST took up to 2 s, plenty for a prompt to land. The
    // end just sent is superseded by that hook's own frame; the RECORD must survive so the woken session
    // keeps its reap/heartbeat handle.
    if let Some(after) = read_record_at(path)
        && record_moved_since(record, &after)
    {
        breadcrumb(cx, id, record, now, tui, "skip-woken-post");
        return Retire::Skip;
    }
    // Dropping the row drops its heartbeat throttle and retry memory, like the sweep's own delete.
    cx.state.heartbeat_at.remove(id);
    cx.state.clear_done_attempts(id);
    if let Some(tui) = tui {
        // Durable recreation-loop break. A genuine hook rewrites this file whole and revives the session;
        // TUI death makes the sweep delete it. A marker that cannot be written is TypeScript's throw:
        // "skip", no line.
        if write_record_at(path, &owner_marker(record, tui, now)).is_err() {
            return Retire::Skip;
        }
    } else {
        // Already gone (a SessionEnd hook raced us) is fine.
        let _ = std::fs::remove_file(path);
        forget_devin_grants(path);
        forget_muse_ask_lock(path);
    }
    let (verdict, line) = if outcome == PostOutcome::Delivered {
        (Retire::Retired, "retired")
    } else {
        (Retire::RetiredOffline, "retired-offline")
    };
    breadcrumb(cx, id, record, now, tui, line);
    verdict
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

    #[test]
    fn the_horizon_is_derived_from_the_plan_picker_ttl() {
        assert_eq!(RETIRE_AFTER_MS, 4_500_000);
        const { assert!(RETIRE_AFTER_MS > PLAN_PICKER_PENDING_MAX_MS) };
    }

    #[test]
    fn is_retire_eligible_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("isRetireEligible") {
                continue;
            }
            let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
            let now = UnixMillis(row["input"]["now"].as_i64().unwrap());
            assert_eq!(
                Value::Bool(is_retire_eligible(&record, now)),
                row["expected"],
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 9);
    }

    #[test]
    fn the_owner_marker_has_exactly_seven_keys_in_order() {
        let record = Record::parse(
            r#"{"pid":1,"machine":"m","label":"proj","ts":1000,"agent":"codex","blob":"B","op":"done","title":"T"}"#,
        )
        .unwrap();
        let marker = owner_marker(&record, Pid(42), UnixMillis(5000));
        assert_eq!(
            marker.to_json().unwrap(),
            r#"{"pid":42,"machine":"m","label":"proj","ts":1000,"agent":"codex","tuiPid":42,"retiredAt":5000}"#
        );
        let bare = Record::parse(r#"{"pid":1,"ts":1000,"agent":"codex"}"#).unwrap();
        assert_eq!(
            owner_marker(&bare, Pid(42), UnixMillis(5000))
                .to_json()
                .unwrap(),
            r#"{"pid":42,"ts":1000,"agent":"codex","tuiPid":42,"retiredAt":5000}"#,
            "an undefined machine/label is dropped"
        );
    }

    #[test]
    fn the_breadcrumb_keeps_typescript_key_order() {
        let ts = Value::from(1000);
        let line = RetireTrace {
            event: "retire",
            reason: "idle-done",
            session_id: "s1",
            record_ts: Some(&ts),
            age_ms: Some(4_600_000.0),
            tui_pid: None,
            outcome: "retired",
        };
        assert_eq!(
            to_js_json(&line).unwrap(),
            r#"{"event":"retire","reason":"idle-done","sessionId":"s1","recordTs":1000,"ageMs":4600000,"outcome":"retired"}"#
        );
    }
}
