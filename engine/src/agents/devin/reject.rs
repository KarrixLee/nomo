//! Did a Devin turn end on a tool the user rejected at Devin's own prompt (`cc-watchdog.ts`
//! `devinTurnRejected`, `devinDbMtimeMs`, `DEVIN_REJECT_SETTLE_S`)? Devin keeps no transcript, so the
//! helper's interrupt net asks its sessions.db instead (`activity/sqlite.rs` `devin_rejected_at`).

use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::base::clock::UnixMillis;
use crate::session::record::Record;

/// How long (whole seconds — Devin's `created_at`) a rejection must stay the chain head before it counts:
/// room for a model that did carry on to write its reply (one came 1.1 s after a hook block, verified).
pub const REJECT_SETTLE_S: f64 = 3.0;

/// sessions.db's last write (epoch ms, the db or its WAL, whichever is newer); 0 when unreadable.
pub fn db_mtime_ms(db: &Path) -> f64 {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    [db, Path::new(&wal)]
        .into_iter()
        .filter_map(|p| {
            let since = std::fs::metadata(p)
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?;
            Some(since.as_secs_f64() * 1000.0)
        })
        .fold(0.0, f64::max)
}

/// `devinTurnRejected`: Devin fires NO Stop after a rejection at its own prompt — the deny-without-Stop
/// case the transcript net covers for Claude. No quiet window (the chain head is definitive), so the next
/// sweep settles it once the rejection is [`REJECT_SETTLE_S`] old. Gated to needsAttention/working and to
/// a sessions.db written since the row's last event: an idle Devin writes nothing, so a long-open prompt
/// costs a stat per sweep, not a query. The rejection must postdate that event (whole seconds) — an older
/// one belongs to a previous turn, and a new prompt's hook always postdates it.
///
/// `db_mtime` and `rejected_at` (epoch seconds) are asked lazily, in that order.
pub fn turn_rejected(
    record: &Record,
    now: UnixMillis,
    rejected_at: impl FnOnce() -> Option<f64>,
    db_mtime: impl FnOnce() -> f64,
) -> bool {
    if !matches!(record.last_event(), Some("needsAttention" | "working")) {
        return false;
    }
    let Some(ts) = record.number_field("ts") else {
        return false;
    };
    if db_mtime() < ts {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let now_s = (now.0 as f64 / 1000.0).floor();
    rejected_at().is_some_and(|at| at >= (ts / 1000.0).floor() && now_s - at >= REJECT_SETTLE_S)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn devin_turn_rejected_vectors() {
        let mut seen = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("devinTurnRejected") {
                continue;
            }
            let input = &row["input"];
            let record = Record::parse(&input["record"].to_string()).unwrap();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            let now = UnixMillis(input["now"].as_f64().unwrap() as i64);
            let got = turn_rejected(
                &record,
                now,
                || input["rejectedAtSec"].as_f64(),
                || input["dbMtimeMs"].as_f64().unwrap(),
            );
            assert_eq!(Some(got), row["expected"].as_bool(), "{name}");
            seen += 1;
        }
        assert_eq!(seen, 8);
    }

    #[test]
    fn the_db_mtime_is_the_newer_of_db_and_wal() {
        let dir = crate::base::fsx::testdir::TestDir::new("devinmtime");
        let db = dir.path().join("sessions.db");
        assert!(db_mtime_ms(&db).abs() < f64::EPSILON, "absent → 0");
        std::fs::write(&db, b"x").unwrap();
        let m = db_mtime_ms(&db);
        assert!(m > 0.0);
    }
}
