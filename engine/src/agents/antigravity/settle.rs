//! Has an Antigravity turn ended WITHOUT an event (`cc-watchdog.ts` `antigravityRunSettled`,
//! `antigravityTurnContinuing`, `antigravityOwnerGone`; `adapter.ts` `antigravityRunStatus`). The helper's
//! idle reap and its 10 s settle tick ask here before they finish an Antigravity row early.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::activity::sqlite::{
    AntigravityRunState, RunStateSnapshot, antigravity_run_states, antigravity_summaries_dbs,
};
use crate::base::clock::UnixMillis;
use crate::base::paths::EnvLookup;
use crate::base::procs::Pid;
use crate::session::marker::Receipt;
use crate::session::record::Record;
use crate::session::{ConversationId, SessionId};

use super::hook::{Surface, stop_requested};
use super::inbox::{nudged_recently, read_receipts};

/// How long a working Antigravity row must be hook-quiet before its database status may settle it
/// (`ANTIGRAVITY_SETTLE_GRACE_MS`): room for the turn's own Stop (which Antigravity writes alongside the
/// IDLE status) to land first.
pub const SETTLE_GRACE_MS: f64 = 10_000.0;

/// How far before the turn's (whole-second) `turnStartedAt` its prompt's `last_user_input_time` may sit
/// (`ANTIGRAVITY_TURN_INPUT_SLACK_MS`).
const TURN_INPUT_SLACK_MS: f64 = 5_000.0;

/// The run status that means the conversation is idle.
const RUN_STATUS_IDLE: &str = "CASCADE_RUN_STATUS_IDLE";

/// One database row plus when the database was last confirmed unchanged since the copy it came from
/// (`readAt`, never older than the read itself).
#[derive(Debug, Clone, PartialEq)]
pub struct ProbedRun {
    pub run: AntigravityRunState,
    pub read_at: f64,
}

/// The run-state snapshots, one per summaries database (the app's and the CLI's: two at most, so the cache
/// is bounded by construction). Owned by the helper's loop.
#[derive(Debug, Default)]
pub struct RunStateCache {
    snapshots: HashMap<PathBuf, RunStateSnapshot>,
}

impl RunStateCache {
    /// `antigravityRunStatus(sessionId, transcriptPath, now)`: the transcript's own database, else both;
    /// the first that has the conversation wins. `None` on any failure.
    pub fn run_status(
        &mut self,
        session_id: &SessionId,
        transcript: Option<&str>,
        now: UnixMillis,
        env: &impl EnvLookup,
    ) -> Option<ProbedRun> {
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far inside f64's exact integer range"
        )]
        let now = now.0 as f64;
        antigravity_summaries_dbs(transcript, env)
            .into_iter()
            .find_map(|db| self.probe(&db, session_id, now))
    }

    fn probe(&mut self, db: &Path, session_id: &SessionId, now: f64) -> Option<ProbedRun> {
        // A failed read drops the snapshot: the next read simply copies again.
        let snap = antigravity_run_states(db, now, self.snapshots.remove(db))?;
        let found = snap.rows.get(session_id.as_str()).map(|run| ProbedRun {
            run: run.clone(),
            read_at: snap.read_at,
        });
        self.snapshots.insert(db.to_path_buf(), snap);
        found
    }
}

fn is_antigravity(record: &Record) -> bool {
    record.agent_literal() == Some("antigravity")
}

/// `isDoneState`: `op === "done" || lastEvent === "done"`.
fn is_done_state(record: &Record) -> bool {
    record.text_field("op") == Some("done") || record.last_event() == Some("done")
}

/// `antigravityRunSettled`. A user interrupt / app Stop skips `PostInvocation` and Stop, and a headless
/// auto-deny exits with neither (verified 2026-10, agy 1.4.8) — but Antigravity still records the
/// conversation as `CASCADE_RUN_STATUS_IDLE`. True iff ALL of:
///  - a working antigravity row, hook-quiet for [`SETTLE_GRACE_MS`];
///  - the database says IDLE and NOT `not_fully_idle` — while Antigravity waits on its OWN permission
///    prompt it says RUNNING + `not_fully_idle=1` (verified on real agy 1.4.9, NOM-96), so that wait never
///    reads as idle;
///  - the database state was confirmed current AFTER the row's last event (`readAt` > record.ts): a copy
///    taken before a newer hook can never settle that hook's state;
///  - the IDLE is THIS turn's: `last_user_input_time` (when known) is this turn's prompt, and either
///    `last_modified_time` is at/after the row's last event or that prompt is (a Stop flips the status
///    WITHOUT bumping `last_modified_time`, which stays ~0.6 s BEFORE the `PreInvocation` stamp — field case
///    01e48c30). A previous turn's IDLE never counts; an unparseable time never counts (the 30-min reap
///    remains). A dead `agy` CLI OWNER is [`owner_gone`]'s case.
///
/// `probe` is asked only once the row's own gates pass (it may copy a database).
pub fn run_settled(
    record: &Record,
    now: UnixMillis,
    probe: impl FnOnce() -> Option<ProbedRun>,
) -> bool {
    if !is_antigravity(record) {
        return false;
    }
    if !matches!(record.last_event(), Some("working" | "sessionStart")) {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let now = now.0 as f64;
    let Some(ts) = record
        .number_field("ts")
        .filter(|ts| now - ts >= SETTLE_GRACE_MS)
    else {
        return false;
    };
    let Some(ProbedRun { run, read_at }) = probe() else {
        return false;
    };
    if run.status != RUN_STATUS_IDLE || run.not_fully_idle == Some(true) {
        return false;
    }
    if read_at <= ts {
        return false;
    }
    let turn_input = match (run.last_user_input_ms, record.number_field("turnStartedAt")) {
        (Some(input), Some(started)) => {
            if input < started * 1000.0 - TURN_INPUT_SLACK_MS {
                return false; // a previous turn's prompt
            }
            true
        }
        _ => false,
    };
    run.last_modified_ms.is_some_and(|m| m >= ts) || turn_input
}

/// `antigravityTurnContinuing`: is something about to continue this turn, so a database IDLE must not
/// settle it? A phone Stop flag is pending (the hook's interrupt path owns that settle — never
/// double-post), a Stop hook just answered `continue` for a queued reply (the next invocation is
/// starting), or a resumed run has not reached its first step yet (`w` receipts). An id that cannot name
/// a conversation file is not provably idle.
pub fn turn_continuing(sessions_dir: &Path, session_id: &SessionId, now: UnixMillis) -> bool {
    if stop_requested(sessions_dir, session_id, now) {
        return true;
    }
    let Some(conv) = ConversationId::parse(session_id.as_str()) else {
        return true;
    };
    nudged_recently(sessions_dir, &conv, now)
        || read_receipts(sessions_dir, &conv, now)
            .iter()
            .any(|(_, receipt)| *receipt == Receipt::Waking)
}

/// `antigravityOwnerGone`: a non-done `agy` CLI row whose owner process is gone. The sweep keeps such a
/// row (a phone reply resumes the conversation headless), so the idle reap settles it done at once — the
/// same done a Stop would have left.
pub fn owner_gone(record: &Record, alive: impl Fn(Pid) -> bool) -> bool {
    is_antigravity(record)
        && !is_done_state(record)
        && Surface::of(record.transcript()) == Some(Surface::Cli)
        && record
            .number_field("pid")
            .is_some_and(|pid| !Pid::from_f64(pid).is_some_and(alive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    fn run_of(v: &serde_json::Value) -> Option<ProbedRun> {
        let v = v.as_object()?;
        let n = |k: &str| v.get(k).and_then(serde_json::Value::as_f64);
        Some(ProbedRun {
            run: AntigravityRunState {
                status: v.get("status")?.as_str()?.to_owned(),
                last_modified_ms: n("lastModifiedMs"),
                last_user_input_ms: n("lastUserInputMs"),
                not_fully_idle: v.get("notFullyIdle").and_then(serde_json::Value::as_bool),
            },
            read_at: n("readAt")?,
        })
    }

    #[test]
    fn antigravity_settle_vectors() {
        for row in rows("ledger-antigravity-settle.json") {
            let name = str_at(&row, "/name");
            let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            let now = UnixMillis(row["input"]["now"].as_f64().unwrap() as i64);
            let run = &row["input"]["run"];
            assert_eq!(
                Some(run_settled(&record, now, || run_of(run))),
                row["expected"].as_bool(),
                "{name}"
            );
        }
    }

    #[test]
    fn an_agy_cli_row_whose_owner_died() {
        let cli = r#""transcript":"/h/.gemini/antigravity-cli/brain/c/t.jsonl""#;
        let rec = |extra: &str| {
            Record::parse(&format!(
                r#"{{"agent":"antigravity","lastEvent":"working","pid":7,{cli}{extra}}}"#
            ))
            .unwrap()
        };
        let dead = |_: Pid| false;
        assert!(owner_gone(&rec(""), dead));
        assert!(!owner_gone(&rec(""), |_| true), "alive");
        assert!(!owner_gone(&rec(r#","op":"done""#), dead), "done");
        let app = Record::parse(
            r#"{"agent":"antigravity","lastEvent":"working","pid":7,"transcript":"/h/.gemini/antigravity/brain/c/t.jsonl"}"#,
        )
        .unwrap();
        assert!(!owner_gone(&app, dead), "the app surface outlives nothing");
        let no_pid = Record::parse(&format!(r#"{{"agent":"antigravity",{cli}}}"#)).unwrap();
        assert!(!owner_gone(&no_pid, dead));
    }
}
