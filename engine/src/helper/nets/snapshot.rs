//! The stale-snapshot guard the nets share (`readRecordAt`, `recordMovedSince`, `isDoneState`, the persisted
//! half of `effectiveDoneAttempts`; `cc-watchdog.ts:128-214`).
//!
//! Every net receives the record SNAPSHOT the sweep read at the top of its iteration, then awaits a POST (a
//! few seconds at most) before rewriting the file. A real hook can land in that window (a user prompt
//! flipping the session to `working`, a Stop, a `SessionEnd` delete), and a blind `{...snapshot, …}` rewrite
//! would RESURRECT the pre-POST state, stamping a live session back to `done` and silencing every self-heal
//! net that gates itself off on a done record. The rule: RE-READ immediately before writing. A re-read that
//! finds no record counts as moved: a `SessionEnd` deleted it, and writing would resurrect the row (TypeScript's
//! done-debt settle wrote its snapshot there; Rust writes nothing, NOM-384).

use std::io;
use std::path::Path;

use serde_json::Value;

use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::helper::sweep::RECORD_READ_LIMIT;
use crate::session::record::Record;

/// `readRecordAt`: the record straight from disk, or `None` when absent, unreadable or not an object.
pub fn read_record_at(path: &Path) -> Option<Record> {
    fsx::read_limited(path, RECORD_READ_LIMIT)
        .ok()
        .and_then(|text| Record::parse(&text))
}

/// The nets' record rewrite: owner-only (0600) and atomic, like the hook's `trackSession`.
///
/// # Errors
///
/// The serialisation or atomic write's I/O error.
pub fn write_record_at(path: &Path, record: &Record) -> io::Result<()> {
    let text = record.to_json().map_err(io::Error::other)?;
    fsx::atomic_write(path, text.as_bytes(), Some(MODE_OWNER_ONLY))
}

/// `recordMovedSince`: has the on-disk record MOVED since the snapshot? Keyed on the three fields a real
/// hook always rewrites: the event clock and the two state fields, compared with JavaScript's `!==`.
pub fn record_moved_since(snapshot: &Record, fresh: &Record) -> bool {
    ["ts", "lastEvent", "op"]
        .iter()
        .any(|key| !js_strict_eq(snapshot.field(key), fresh.field(key)))
}

/// THE STALE-SNAPSHOT GUARD: is the record on disk still what the snapshot says? A record that is GONE or
/// unreadable counts as moved: a `SessionEnd` deleted it, and writing would resurrect the row. A re-read
/// right before the write, not a lock (the hook path takes none), so the guard can only ever REDUCE
/// clobber, never add it.
pub fn record_unmoved_at(path: &Path, snapshot: &Record) -> bool {
    read_record_at(path).is_some_and(|fresh| !record_moved_since(snapshot, &fresh))
}

/// `a === b` over two parsed JSON values (`None` = `undefined`): numbers by value, objects and arrays never
/// equal (two parses are two references).
pub fn js_strict_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) | (Some(Value::Null), Some(Value::Null)) => true,
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x == y,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(Value::String(x)), Some(Value::String(y))) => x == y,
        _ => false,
    }
}

/// `isDoneState`: the terminal done state every corrective-done net pins.
pub fn is_done_state(record: &Record) -> bool {
    record.text_field("op") == Some("done") || record.last_event() == Some("done")
}

/// The persisted half of `effectiveDoneAttempts`: a finite numeric `doneAttempts`, else 0. A fractional or
/// negative count (only a corrupt file has one) is floored into `0..=u32::MAX`: it reaches the cap after
/// the same number of POSTs as JavaScript's float arithmetic would.
pub fn persisted_done_attempts(record: &Record) -> u32 {
    record.number_field("doneAttempts").map_or(0, |n| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped into u32's range first; a saturating float-to-int cast is the intent"
        )]
        let n = n.floor().clamp(0.0, f64::from(u32::MAX)) as u32;
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    fn rec(v: &Value) -> Record {
        Record::parse(&v.to_string()).unwrap()
    }

    #[test]
    fn record_moved_since_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-records.json") {
            if !str_at(&row, "/name").starts_with("recordMovedSince") {
                continue;
            }
            let got = record_moved_since(
                &rec(&row["input"]["snapshot"]),
                &rec(&row["input"]["fresh"]),
            );
            assert_eq!(
                Value::Bool(got),
                row["expected"],
                "{}",
                str_at(&row, "/name")
            );
            checked += 1;
        }
        assert_eq!(checked, 5);
    }

    #[test]
    fn strict_equality_follows_javascript() {
        let rec = |json: &str| Record::parse(json).unwrap();
        let objects = (
            rec(r#"{"ts":1,"op":{"x":1}}"#),
            rec(r#"{"ts":1.0,"op":{"x":1}}"#),
        );
        assert!(
            record_moved_since(&objects.0, &objects.1),
            "two objects are never ==="
        );
        let int = rec(r#"{"ts":1}"#);
        assert!(
            !record_moved_since(&rec(r#"{"ts":1.0}"#), &int),
            "1 === 1.0"
        );
        let null = rec(r#"{"ts":1,"lastEvent":null}"#);
        assert!(record_moved_since(&int, &null), "undefined !== null");
    }

    #[test]
    fn persisted_attempts_are_floored_and_clamped() {
        for (json, want) in [
            (r#"{"doneAttempts":3}"#, 3),
            (r#"{"doneAttempts":4.5}"#, 4),
            (r#"{"doneAttempts":-2}"#, 0),
            (r#"{"doneAttempts":"3"}"#, 0),
            (r"{}", 0),
            (r#"{"doneAttempts":1e300}"#, u32::MAX),
        ] {
            assert_eq!(
                persisted_done_attempts(&Record::parse(json).unwrap()),
                want,
                "{json}"
            );
        }
    }

    /// WDA-08: `readRecordAt` is the nets' default re-read seam: the record straight from disk, `None` when
    /// the file is absent, unreadable, oversized, corrupt JSON or not an object.
    #[cfg(unix)] // Windows: asserts Unix file modes
    #[test]
    fn read_record_at_is_none_unless_the_file_is_a_readable_object() {
        use crate::base::fsx::testdir::TestDir;
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new("read-record-at");
        let at = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path
        };

        let valid = at("valid.json", r#"{"sessionId":"s1","ts":7}"#);
        let got = read_record_at(&valid).unwrap();
        assert_eq!(got.text_field("sessionId"), Some("s1"));
        assert_eq!(got.number_field("ts"), Some(7.0));

        assert!(
            read_record_at(&dir.path().join("absent.json")).is_none(),
            "absent"
        );
        assert!(
            read_record_at(&at("corrupt.json", r#"{"ts":"#)).is_none(),
            "corrupt JSON"
        );
        for (name, body) in [
            ("array.json", "[1]"),
            ("string.json", r#""x""#),
            ("null.json", "null"),
        ] {
            assert!(
                read_record_at(&at(name, body)).is_none(),
                "not an object: {name}"
            );
        }
        // Valid JSON, but one byte past the record read cap.
        let oversized = format!("{{}}{}", " ".repeat(RECORD_READ_LIMIT - 1));
        assert_eq!(oversized.len(), RECORD_READ_LIMIT + 1);
        assert!(
            read_record_at(&at("oversized.json", &oversized)).is_none(),
            "oversized"
        );
        let at_cap = format!("{{}}{}", " ".repeat(RECORD_READ_LIMIT - 2));
        assert!(
            read_record_at(&at("at-cap.json", &at_cap)).is_some(),
            "exactly the cap still reads"
        );
        assert!(
            read_record_at(dir.path()).is_none(),
            "a directory is unreadable"
        );
        let locked = at("locked.json", r#"{"ts":1}"#);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads a 0000 file anyway; the case only means something for an ordinary user.
        if std::fs::read(&locked).is_err() {
            assert!(read_record_at(&locked).is_none(), "unreadable");
        }
    }
}
