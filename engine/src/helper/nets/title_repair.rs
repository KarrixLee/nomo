//! Title repair (`repairTitle`, `shouldRepairTitle`, `titleRepairedRecord`; `cc-watchdog.ts:3499-3635`).
//!
//! Codex dispatches `SessionStart` BEFORE the first prompt is recorded to the rollout, and that hook's
//! payload carries no prompt, so every title source is empty at `SessionStart` and the blob ships `title:""`.
//! Normally the next `UserPromptSubmit` hook corrects it, but Codex silently drops lifecycle hooks
//! (openai/codex#16430), so the blank title can become PERMANENT. This net re-runs the title resolution on
//! each sweep (by sweep time the `session_index` `thread_name` is written, ~30-40 s, and the `user_message` line
//! is flushed to the rollout) and, once a title resolves, caches it on the record and POSTs a corrective
//! blob at the SAME op/status with only the title fixed. Idempotent: a record that already holds a
//! non-empty title is skipped. Which records are due, and where the title comes from, is the agent's seam
//! (`agents/title_repair.rs`): Cursor, Antigravity and Devin look a DONE row up for a short window and
//! re-POST only when the name differs from the record's.

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::base::paths::process_env;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::snapshot::{read_record_at, record_moved_since, write_record_at};
use crate::agents::title_repair;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// `shouldRepairTitle`: the agent's own rule, and never a provisional discovery row (those carry a
/// cwd-basename title).
pub fn should_repair_title(record: &Record, now: UnixMillis) -> bool {
    !record.provisional() && title_repair::due(record, now)
}

/// `titleRepairedRecord`: the resolved title, the freshly sealed blob, AND the pairing that blob was sealed
/// under. The pairingId restamp is load-bearing: the repair seals under the CURRENT key, so a legacy record
/// whose pairingId is absent or stale would otherwise hold a now-decryptable blob that the heartbeat's
/// key-rotation guard still refuses, and the corrected title would never be heartbeated.
pub fn title_repaired_record(record: &Record, title: &str, blob: &str, pairing: &str) -> Record {
    // A new record built from the borrowed snapshot: the copy is the write.
    let mut out = record.clone();
    out.patch(&[
        ("title", FieldValue::Text(title)),
        ("blob", FieldValue::Text(blob)),
    ]);
    if !pairing.is_empty() {
        out.patch(&[("pairingId", FieldValue::Text(pairing))]);
    }
    out
}

/// The stale-snapshot guard (no seam): this re-POSTs the snapshot's op/status, so a record a hook moved
/// since the sweep read it must not be answered with its old state. An unreadable re-read counts as moved.
fn unmoved(path: &Path, record: &Record) -> bool {
    read_record_at(path).is_some_and(|fresh| !record_moved_since(record, &fresh))
}

/// `repairTitle`. No title yet (pre-thread_name, empty rollout, no chat name) or nothing new → nothing, and
/// the next sweep retries. A failed POST changes nothing (the old record stays, retried next sweep).
pub async fn repair_title(cx: &mut Cycle<'_>, path: &Path, id: &SessionId, record: &Record) -> Fix {
    if !should_repair_title(record, cx.env.now()) {
        return Fix::Uncorrected;
    }
    let Some(title) =
        title_repair::resolve(id, record, &process_env).filter(|t| record.title() != Some(t))
    else {
        return Fix::Uncorrected;
    };
    if title.is_empty() || !unmoved(path, record) {
        return Fix::Uncorrected;
    }
    // Re-POSTing the CURRENT state with the title fixed → `at` is the OBSERVED now (epoch seconds), and the
    // envelope `ts` is now too, NOT record.ts + 1: the worker's lastTs is advanced past record.ts by a
    // helper-reported finish (the interrupt / idle / done-debt nets post their done at "now" and leave
    // record.ts on the last real event), so a record-derived stamp is strictly older there and the title
    // frame of a helper-finished row would be dropped as stale, on a 2xx, so never retried.
    let repair_now = cx.env.now();
    let held = record.text_field("attentionKind") == Some("userInput")
        && decision_hold_is_live(&cx.env.paths.sessions_dir(), id, repair_now);
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch seconds are far inside f64's exact integer range"
    )]
    let at = repair_now.to_seconds().0 as f64;
    let Some(repair) = envelope::title_repair(
        id,
        record,
        envelope::record_agent(record),
        &title,
        repair_now,
        &cx.config.e2e_key,
        Some(at),
        held,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected; // the seal failed: TypeScript's catch-all
    };
    // The record keeps the sealed blob after the envelope is handed to the POST: an owned copy.
    let Some(blob) = repair
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return Fix::Uncorrected;
    };
    match post::post_event(cx, repair, post::POST_TIMEOUT).await.0 {
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Failed => Fix::Uncorrected,
        PostOutcome::Delivered => {
            // The heartbeat re-sends record.blob verbatim, so a stale blank-title blob left in place would
            // let a later beat re-push the very title:"" just fixed. A rewrite that fails only re-resolves
            // and re-POSTs next sweep (the worker dedupes the frame).
            if unmoved(path, record) {
                let repaired =
                    title_repaired_record(record, &title, &blob, cx.config.pairing_id.as_str());
                let _ = write_record_at(path, &repaired);
            }
            Fix::Corrected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::config::PairingId;
    use crate::base::json::to_js_json;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::Value;

    #[test]
    fn should_repair_title_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("shouldRepairTitle") {
                continue;
            }
            let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
            let now = UnixMillis(row["input"]["now"].as_i64().unwrap());
            assert_eq!(
                Value::Bool(should_repair_title(&record, now)),
                row["expected"],
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 3);
    }

    /// `ledger-watchdog-records.json` `titleRepairedRecord` rows, key order included; the last row also
    /// proves the rewritten record passes the heartbeat's key-rotation guard.
    #[test]
    fn title_repaired_record_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-records.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("titleRepairedRecord") {
                continue;
            }
            let input = &row["input"];
            let record = Record::parse(&input["record"].to_string()).unwrap();
            let title = str_at(input, "/title");
            let blob = str_at(input, "/blob");
            if let Some(beat) = input.get("heartbeat") {
                // The vector's ids are not the 32-hex wire shape: a stand-in pairing plays "current".
                let current = PairingId::parse(&format!("{:0>32}", "c")).unwrap();
                let repaired = title_repaired_record(&record, title, blob, current.as_str());
                let sid = SessionId::parse(str_at(beat, "/sessionId")).unwrap();
                let now = UnixMillis(beat["now"].as_i64().unwrap());
                assert!(envelope::heartbeat(&sid, &record, now, Some(&current), false).is_none());
                let after =
                    envelope::heartbeat(&sid, &repaired, now, Some(&current), false).unwrap();
                assert_eq!(
                    to_js_json(&after).unwrap(),
                    to_js_json(&row["expected"]["heartbeatAfter"]).unwrap(),
                    "{name}"
                );
            } else {
                let repaired =
                    title_repaired_record(&record, title, blob, str_at(input, "/pairingId"));
                assert_eq!(
                    repaired.to_json().unwrap(),
                    to_js_json(&row["expected"]).unwrap(),
                    "{name}"
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 4);
    }
}
