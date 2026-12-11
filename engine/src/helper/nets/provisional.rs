//! The idle-provisional corrective (`correctIdleProvisional`, `shouldIdleProvisionalCheck`;
//! `cc-watchdog.ts:2467-2541`).
//!
//! A discovery row advertised "working" whose TUI has no turn in flight is a stuck-"Running" ghost (field
//! case: a ChatGPT-desktop resume sat `codex-pid-91986` Running all night). Discovery classifies at
//! surface time, and THIS net keeps the verdict honest on later sweeps: a provisional still marked working
//! whose TUI no longer has a turn open gets ONE corrective `op:done` (cached title — never `title:""`, the
//! v0.8.3 rule) and its record pinned done so the net cannot re-fire. Deliberately ONE-WAY (working →
//! done, never back): when the idle TUI later gets a real prompt, the REAL hooks fire with the real session
//! id and the reconcile retires the provisional — a done → working flip here would race those hooks and
//! resurrect the ghost.

use std::path::Path;

use crate::agents::codex::turn;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::paths::{codex_home, process_env};
use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};

use super::Fix;
use super::snapshot::record_unmoved_at as unmoved;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// Does this agent's adapter offer the pid turn-state probe (`adapter.pidTurnActive`)? Codex only.
pub(crate) fn has_turn_probe(agent: &str) -> bool {
    crate::agents::codex::live::is_discovery_agent(agent)
}

/// `shouldIdleProvisionalCheck(record, adapter)`: only PROVISIONAL records (hook-fed sessions own their
/// lifecycle) of an agent with the turn-state probe, not already done (fire ONCE: the corrective's rewrite
/// closes the gate), with a probeable pid. Pure.
pub fn should_idle_provisional_check(record: &Record) -> bool {
    has_turn_probe(envelope::record_agent(record))
        && record.provisional()
        && record.text_field("op") != Some("done")
        && record.last_event() != Some("done")
        && record.number_field("pid").is_some()
}

/// `correctIdleProvisional`: a turn genuinely in flight leaves the working row alone; an idle TUI gets a
/// corrective `op:done` rebuilt from the record's cached title/machine/label (the interrupt net's
/// envelope), its `at` the OBSERVED now. On a 2xx the record is pinned done (`lastEvent`/`op` done +
/// `sentDone`); a failed POST leaves the file untouched for the next sweep. The pin is the sweep SNAPSHOT
/// spread, written only while the record on disk is still that snapshot (a hook that landed during the
/// POST wins, NOM-383).
pub async fn correct_idle_provisional(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
) -> Fix {
    if !should_idle_provisional_check(record) {
        return Fix::Uncorrected;
    }
    // Idle-biased, like discovery: a pid that cannot name a process has no provable turn.
    let active = record
        .number_field("pid")
        .and_then(Pid::from_f64)
        .is_some_and(|pid| turn::pid_turn_active(pid, &codex_home(&process_env), cx.env.now()));
    if active {
        return Fix::Uncorrected;
    }
    let idle_now = cx.env.now();
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch seconds are far inside f64's exact integer range"
    )]
    let at = idle_now.to_seconds().0 as f64;
    let Some(done) = envelope::done(
        id,
        record,
        envelope::record_agent(record),
        idle_now,
        &cx.config.e2e_key,
        Some(at),
        None,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    match post::post_done(cx, id, record, done, post::POST_TIMEOUT)
        .await
        .0
    {
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Failed => Fix::Uncorrected,
        PostOutcome::Delivered if !unmoved(path, record) => Fix::Corrected,
        PostOutcome::Delivered => {
            // Pin it done so the gate closes and the heartbeat can never re-arm "working".
            // `{...record, …}`: a new record from the snapshot, which the sweep still holds.
            let mut next = record.clone();
            next.patch(&[
                ("lastEvent", FieldValue::Text("done")),
                ("sentDone", FieldValue::Bool(true)),
                ("op", FieldValue::Text("done")),
            ]);
            // A failed rewrite: worst case the net re-POSTs a done next sweep, which the worker drops.
            if let Ok(text) = next.to_json() {
                let _ = fsx::atomic_write(path, text.as_bytes(), Some(MODE_OWNER_ONLY));
            }
            Fix::Corrected
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    /// The `shouldIdleProvisionalCheck` half of the provisional rows of `ledger-watchdog-gates.json`.
    #[test]
    fn idle_provisional_gate_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !(name.starts_with("provisional ") && name.ends_with("discovery row gates")) {
                continue;
            }
            let record = Record::parse(&row["expected"]["record"].to_string()).unwrap();
            assert_eq!(
                should_idle_provisional_check(&record),
                row["expected"]["shouldIdleProvisionalCheck"]
                    .as_bool()
                    .unwrap(),
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 2);
        let rec = |j: &str| Record::parse(j).unwrap();
        assert!(
            !should_idle_provisional_check(&rec(r#"{"provisional":true,"pid":5,"op":"start"}"#)),
            "claude has no turn probe"
        );
        assert!(
            !should_idle_provisional_check(&rec(
                r#"{"agent":"codex","provisional":true,"op":"start"}"#
            )),
            "no pid"
        );
        assert!(
            !should_idle_provisional_check(&rec(r#"{"agent":"codex","pid":5,"op":"start"}"#)),
            "a real session"
        );
    }
}
