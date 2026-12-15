//! The pending-user-action backstop: a dropped blocking hook re-raised as needsAttention from the
//! transcript tail (`cc-watchdog.ts` `correctPendingApproval`, `shouldPendingApprovalCheck`;
//! `:2362-2465`).
//!
//! On Codex, needsAttention comes from `PermissionRequest` for approvals and `PreToolUse` for the
//! `request_user_input` choice UI. Codex has no upstream Notification event and is known to silently drop
//! lifecycle hooks (openai/codex#16430); when either hook drops, the phone never learns the session is
//! blocked. Claude's user-blocking tools (`AskUserQuestion` / `ExitPlanMode`) ride a `PreToolUse` that can drop
//! too. This net asks the agent's classifier (`agents/tails.rs`) whether the tail shows pending user action
//! and, if so, POSTs the same needsAttention envelope as the direct hook path.

use std::path::Path;

use serde_json::Value;

use crate::agents::tails::ApprovalTail;
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::idle_reap::{now_seconds, unmoved, write_at};
use super::interrupt::INTERRUPT_TAIL_BYTES;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// `shouldPendingApprovalCheck(record, adapter)`: only when the agent offers the classifier
/// (`has_classifier`: Claude and Codex), the transcript is readable, and the session is NOT already in a
/// state where a pending approval is meaningless or already surfaced: skip `needsAttention` (dedup — fire
/// ONCE per pending episode; the flip below closes the gate) and a `done` session. A fresh `sessionStart`
/// or `working` session CAN block on its first/next tool, so those stay checkable.
pub fn should_pending_approval_check(record: &Record, has_classifier: bool) -> bool {
    has_classifier
        && record.transcript().is_some_and(|t| !t.is_empty())
        && !matches!(record.last_event(), Some("needsAttention" | "done"))
        && record.text_field("op") != Some("done")
}

/// `correctPendingApproval`: gated by [`should_pending_approval_check`], it tails the transcript and, if
/// the tail shows a pending approval, POSTs a corrective op:update / needsAttention (the same envelope a
/// real `PermissionRequest` hook produces). On a 2xx it rewrites the record with lastEvent:"needsAttention"
/// so this net fires ONCE per pending episode (the gate now skips it) and the interrupt net picks the
/// session up (an Esc/deny that follows still gets a corrective done). A failed POST leaves the file
/// untouched for the next sweep. SCOPE: this net only OPENS the blocked state — it deliberately does NOT
/// synthesize a `working` update when the pending approval later resolves; the next real hook (or the
/// notify `done` backstop) is what clears needsAttention.
///
/// Returns `Corrected` (a needsAttention landed), `Uncorrected` (nothing to do, or a failed POST) or
/// `Revoked`. The write re-reads first and is skipped when a hook moved the record during the POST
/// (NOM-383).
pub async fn correct(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    _now: UnixMillis,
) -> Fix {
    let agent = envelope::record_agent(record);
    let Some(classifier) =
        ApprovalTail::of(agent).filter(|_| should_pending_approval_check(record, true))
    else {
        return Fix::Uncorrected;
    };
    let Some(transcript) = record.transcript() else {
        return Fix::Uncorrected;
    };
    // Transcript missing / cold-compressed → nothing to check.
    let Ok(tail) = fsx::read_suffix(Path::new(transcript), INTERRUPT_TAIL_BYTES) else {
        return Fix::Uncorrected;
    };
    if !classifier.pending(&tail) {
        return Fix::Uncorrected;
    }
    let user_input = classifier.user_input(&tail);
    // Just-detected block → `at` is the OBSERVED now (epoch seconds).
    let attn_now = cx.env.now();
    let Some(attention) = envelope::needs_attention(
        id,
        record,
        agent,
        attn_now,
        &cx.config.e2e_key,
        Some(now_seconds(attn_now)),
        user_input.as_ref().and_then(|u| u.detail.as_deref()),
        user_input.is_some(),
        None,
        None,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    let blob = attention
        .get("blob")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match post::post_event(cx, attention, post::POST_TIMEOUT).await.0 {
        PostOutcome::Revoked => return Fix::Revoked,
        PostOutcome::Failed => return Fix::Uncorrected, // keep the file, retry next sweep
        PostOutcome::Delivered => {}
    }
    // A hook landed DURING the POST (the user answered at the TUI): write nothing over it. The worker may
    // briefly show the card; the session's very next hook replaces it. The hook's record is the truth.
    if !unmoved(path, record) {
        return Fix::Corrected;
    }
    // 2xx: pin the session needsAttention so this net fires once per episode and the interrupt net watches
    // it. sentDone:false so a later re-arm behaves like a live session, not a re-armed done. Heartbeats
    // must repeat the corrective attention frame, not the stale pre-question working blob. The clear
    // discriminator is written THROUGH (append-last field, NOM-44 phase 3) so the LAN frames label this
    // recovered episode exactly as the POSTed envelope does — and REMOVED when absent, which keeps a plain
    // approval from inheriting a previous question's marker.
    let mut next = record.clone();
    next.patch(&[
        ("lastEvent", FieldValue::Text("needsAttention")),
        ("op", FieldValue::Text("update")),
        ("prio", FieldValue::Int(1)),
        ("sentDone", FieldValue::Bool(false)),
    ]);
    if let Some(blob) = &blob {
        next.patch(&[("blob", FieldValue::Text(blob))]);
    }
    next.patch(&[(
        "attentionKind",
        if user_input.is_some() {
            FieldValue::Text("userInput")
        } else {
            FieldValue::Absent
        },
    )]);
    // Rewrite failed — worst case the net re-POSTs a needsAttention next sweep, which the worker drops.
    let _ = write_at(path, &next);
    Fix::Corrected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn should_pending_approval_check_vectors() {
        let mut seen = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("shouldPendingApprovalCheck") {
                continue;
            }
            let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
            let adapter = str_at(&row, "/input/adapter");
            assert_eq!(
                Some(should_pending_approval_check(
                    &record,
                    ApprovalTail::of(adapter).is_some()
                )),
                row["expected"].as_bool(),
                "{name}"
            );
            seen += 1;
        }
        assert_eq!(seen, 4);
    }

    #[test]
    fn agents_without_a_classifier_are_never_checked() {
        let r = Record::parse(r#"{"lastEvent":"working","transcript":"/t"}"#).unwrap();
        assert!(should_pending_approval_check(&r, true));
        assert!(!should_pending_approval_check(&r, false));
        let empty = Record::parse(r#"{"lastEvent":"working","transcript":""}"#).unwrap();
        assert!(!should_pending_approval_check(&empty, true));
    }
}
