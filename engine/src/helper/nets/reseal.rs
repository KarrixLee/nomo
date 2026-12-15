//! The re-pair reseal (`resealForPairing`, `shouldReseal`; `cc-watchdog.ts:3264-3341`).
//!
//! NOM-174: a re-pair rotates pairingId + e2eKey and the new pairing's worker row list starts empty. Every
//! record on disk still holds a blob sealed under the OLD key, so the heartbeat's key-rotation guard refuses
//! it (correctly: the phone cannot open it) and the greet beat, heartbeat and pending-update nets all send
//! nothing. A busy session reappeared on its next hook; an idle one never did. This net rebuilds the
//! record's CURRENT state from its local fields (the title-repair plaintext every corrective uses), seals
//! it under the CURRENT key, POSTs it to the CURRENT pairing, and restamps blob + pairingId on a 2xx. The
//! old key is never read and the old blob is never sent. Records with no pairingId are legacy (pre
//! key-rotation guard) and skipped. Shares the long timeout and the back-off with the pending-update net.

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::pending_update::{ResendTrace, armed_retry_at, note_long_send, resend_allowed};
use super::snapshot::{read_record_at, record_moved_since, write_record_at};
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// `shouldReseal`: is this record's blob sealed under a pairing other than `pairing`?
pub fn should_reseal(record: &Record, pairing: &PairingId) -> bool {
    record
        .pairing_id()
        .is_some_and(|p| !p.is_empty() && p != pairing.as_str())
        && record.number_field("ts").is_some()
}

/// `resealForPairing`. Same verdicts as the pending-update net.
pub async fn reseal_for_pairing(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Fix {
    let pairing = &cx.config.pairing_id;
    if !should_reseal(record, pairing) || !resend_allowed(&cx.state.resend, now) {
        return Fix::Uncorrected;
    }
    if decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now) {
        return Fix::Uncorrected;
    }
    let Some(fresh) = read_record_at(path) else {
        return Fix::Uncorrected;
    };
    if record_moved_since(record, &fresh) || !should_reseal(&fresh, pairing) {
        return Fix::Uncorrected;
    }
    // `at` = the record's last real event (what its last hook stamped), so an idle done row ages honestly.
    let at = fresh.number_field("ts").map(|ts| (ts / 1000.0).floor());
    let Some(rebuilt) = envelope::title_repair(
        id,
        &fresh,
        envelope::record_agent(&fresh),
        fresh.title().unwrap_or(""),
        cx.env.now(),
        &cx.config.e2e_key,
        at,
        false,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected; // the seal failed: TypeScript's catch-all
    };
    // The record keeps the sealed blob after the envelope is handed to the POST: an owned copy.
    let Some(blob) = rebuilt
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return Fix::Uncorrected;
    };
    let (outcome, detail) = post::post_event(cx, rebuilt, post::SLOW_POST_TIMEOUT).await;
    let backoff_ms = note_long_send(cx, outcome, now);
    cx.env.trace(&ResendTrace::new(
        "reseal",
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
            // A restamp that does not land costs one redundant reseal next sweep.
            if let Some(mut after) = read_record_at(path)
                && !record_moved_since(&fresh, &after)
                && should_reseal(&after, &cx.config.pairing_id)
            {
                after.patch(&[
                    ("blob", FieldValue::Text(&blob)),
                    ("pairingId", FieldValue::Text(cx.config.pairing_id.as_str())),
                    ("updatePending", FieldValue::Absent),
                ]);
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
    fn only_a_record_sealed_for_another_pairing_is_resealed() {
        let current = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let rec = |json: &str| Record::parse(json).unwrap();
        assert!(should_reseal(
            &rec(r#"{"ts":1,"pairingId":"OLD"}"#),
            &current
        ));
        assert!(!should_reseal(
            &rec(r#"{"ts":1,"pairingId":"0123456789abcdef0123456789abcdef"}"#),
            &current
        ));
        assert!(
            !should_reseal(&rec(r#"{"ts":1}"#), &current),
            "legacy: no pairingId"
        );
        assert!(!should_reseal(&rec(r#"{"ts":1,"pairingId":""}"#), &current));
        assert!(
            !should_reseal(&rec(r#"{"pairingId":"OLD"}"#), &current),
            "no ts"
        );
    }
}
