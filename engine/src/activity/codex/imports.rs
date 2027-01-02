//! Takes out of the hot Codex rows what older engines counted for imported chats. The Codex app
//! writes another agent's chats as rollouts stamped with the import's time, so importing a few hundred
//! chats looked like a few hundred sessions that day.
//!
//! WHAT GOES: the imported turns (their ids name them); the zero-usage token event at the end of each
//! import; the session of an imported chat on every day before the person's first own work in it; the
//! 5-minute bits only imports set, when every other event of that day is still in a rollout here; and a row
//! with nothing left. Token sums never change: imported chats carry none.
//!
//! WHAT STAYS, because it cannot be told from real work: frozen rows (no hashes left), the session of an
//! imported chat whose rollout is gone, and the bits of a day with any event no rollout explains.
//!
//! WHEN: before a scan, while a hot row still holds the first imported turn. Taking that out is what ends
//! it, in the same file write as the rest, so a stopped or crashed run starts over and a finished one is
//! never repeated. A state with nothing to clean costs one hash per row.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::{ForkBuffers, Line, each_rollout_line, rollout_uuid};
use crate::activity::Agent;
use crate::activity::scan::Scan;
use crate::activity::state::{BITS_LEN, Key, State, h12, set_slot};
use crate::agents::codex::rollout::{IMPORT_TURN_PREFIX, is_import_turn};
use crate::agents::title::parse_iso_ms;
use crate::base::json::{from_object_text, js_number_text};

/// Codex numbers an imported chat's turns from 1. Ids are matched up to this number: far
/// past any real chat, and it bounds the work.
const MAX_IMPORT_TURN: u32 = 10_000;
/// A rollout is read at most this far here; past it, its later events are simply not known.
const MAX_BYTES: u64 = super::FORK_PARENT_MAX_BYTES;

fn import_turn(n: u32) -> Key {
    Key::Hash(h12(&format!("cx:t:{IMPORT_TURN_PREFIX}{n}")))
}

/// What the rollouts say about one hot row.
struct Day {
    /// The row's ids that are a real event of this day in some rollout.
    known: HashSet<Key>,
    /// The slots of those events, and the slots of imports.
    real: [u8; BITS_LEN],
    imported: [u8; BITS_LEN],
}

/// Written out: the standard library has no default for an array this long.
impl Default for Day {
    fn default() -> Self {
        Self {
            known: HashSet::new(),
            real: [0; BITS_LEN],
            imported: [0; BITS_LEN],
        }
    }
}

/// What the rollouts say about the hot rows.
#[derive(Default)]
struct Found {
    days: HashMap<String, Day>,
    /// The zero-usage token events imports wrote.
    empty_events: HashSet<Key>,
    /// An imported chat's session → the first day of the person's own work in it.
    sessions: HashMap<Key, Option<String>>,
}

/// Clean the rows once (module notes). A stopping helper leaves them as they were, for the next scan.
pub(super) fn clean(files: &[String], scan: &mut Scan<'_>) {
    let first = import_turn(1);
    if !hot_ids(scan.state).any(|(_, ids)| ids.contains(&first)) {
        return;
    }
    let mut found = Found {
        days: hot_ids(scan.state)
            .map(|(d, _)| (d.to_owned(), Day::default()))
            .collect(),
        ..Found::default()
    };
    let oldest = found.days.keys().min().cloned().unwrap_or_default();
    let mut bufs = ForkBuffers::default();
    for file in files {
        if scan.stopping() {
            return;
        }
        if written_since(file, &oldest, scan.state) {
            found.read(file, scan.state, &mut bufs);
        }
    }
    found.apply(scan.state);
}

/// The days of the hot Codex rows with the ids each counted.
fn hot_ids(state: &State) -> impl Iterator<Item = (&str, &indexmap::IndexSet<Key>)> {
    state
        .rows()
        .filter(|r| r.a == Agent::Codex.as_str())
        .filter_map(|r| Some((r.d.as_str(), &r.hot.as_ref()?.k)))
}

/// Whether the file changed on `day` or later (an unreadable time counts as yes).
fn written_since(file: &str, day: &str, state: &State) -> bool {
    let written = std::fs::metadata(Path::new(file))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|t| state.tz.local_date(t.as_secs_f64() * 1000.0));
    written.is_none_or(|d| d.to_string().as_str() >= day)
}

impl Found {
    /// Take in one rollout. The ids are the ones older engines counted, zero-usage events included.
    fn read(&mut self, file: &str, state: &State, bufs: &mut ForkBuffers) {
        let sid = rollout_uuid(file).unwrap_or(file);
        let ids: HashMap<&str, _> = hot_ids(state).collect();
        let mut importing = false;
        let mut imported = false;
        let mut first_own: Option<String> = None;
        let mut take = |text: &str| {
            if !text.contains("\"task_started\"") && !text.contains("\"token_count\"") {
                return;
            }
            let mut scratch = None;
            let Some(line) = from_object_text::<Line<'_>>(text, &mut scratch) else {
                return;
            };
            let (Some("event_msg"), Some(p), Some(stamp)) =
                (line.ty.get(), line.payload.get(), line.timestamp.as_str())
            else {
                return;
            };
            #[expect(
                clippy::cast_precision_loss,
                reason = "epoch milliseconds are far inside f64's exact range"
            )]
            let Some((day, minute)) = parse_iso_ms(stamp).and_then(|ms| state.tz.local(ms as f64))
            else {
                return;
            };
            let (id, import) = match p.ty.get() {
                Some("task_started") => {
                    importing = p.turn_id.as_str().is_some_and(is_import_turn);
                    let id = if p.turn_id.is_nullish() {
                        format!("cx:t:{sid}:{stamp}")
                    } else {
                        format!("cx:t:{}", p.turn_id.template())
                    };
                    (id, importing)
                }
                Some("token_count") => {
                    let info = p.info.get();
                    let Some(total) = info
                        .and_then(|i| i.total_token_usage.get())
                        .and_then(|t| t.total_tokens.as_num())
                    else {
                        return;
                    };
                    let used = info
                        .and_then(|i| i.last_token_usage.get())
                        .is_some_and(|u| u.input_tokens.num() + u.output_tokens.num() != 0.0);
                    let id = format!("cx:u:{sid}:{}", js_number_text(total));
                    (id, importing && !used)
                }
                _ => return,
            };
            let day = day.to_string();
            let key = Key::Hash(h12(&id));
            let row = self.days.get_mut(&day);
            if import {
                imported = true;
                if let Some(row) = row {
                    set_slot(&mut row.imported, minute);
                }
                if p.ty.get() == Some("token_count") {
                    self.empty_events.insert(key);
                }
                return;
            }
            if let Some(row) = row
                && ids.get(day.as_str()).is_some_and(|k| k.contains(&key))
            {
                set_slot(&mut row.real, minute);
                row.known.insert(key);
            }
            if first_own.as_ref().is_none_or(|first| day < *first) {
                first_own = Some(day);
            }
        };
        // A file that stops being readable half-way has told what it could: what is missing only keeps more.
        let whole = each_rollout_line(file, MAX_BYTES, bufs, &mut take).is_ok();
        if imported && whole {
            // A thread can have two files (archived while it was read): its earliest own work counts.
            let known = self.sessions.entry(Key::Hash(h12(sid))).or_default();
            *known = match (known.take(), first_own) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
    }

    fn apply(&self, state: &mut State) {
        let turns: HashSet<Key> = (0..=MAX_IMPORT_TURN).map(import_turn).collect();
        for row in state.rows_mut().filter(|r| r.a == Agent::Codex.as_str()) {
            let Some(hot) = row.hot.as_mut() else {
                continue;
            };
            let (ids, sessions) = (hot.k.len(), hot.ss.len());
            hot.k.retain(|id| !turns.contains(id));
            row.t -= i64::try_from(ids - hot.k.len()).unwrap_or(0);
            hot.k.retain(|id| !self.empty_events.contains(id));
            hot.ss.retain(|s| match self.sessions.get(s) {
                Some(Some(first_own)) => row.d >= *first_own,
                Some(None) => false,
                None => true,
            });
            if hot.k.len() == ids && hot.ss.len() == sessions {
                continue;
            }
            row.s = i64::try_from(hot.ss.len()).unwrap_or(i64::MAX);
            if let Some(day) = self.days.get(&row.d)
                && hot.k.iter().all(|id| day.known.contains(id))
            {
                for ((bits, imported), real) in row.bits.iter_mut().zip(day.imported).zip(day.real)
                {
                    *bits &= !(imported & !real);
                }
            }
            row.drop_empty_models();
        }
        state.drop_empty_rows(Agent::Codex);
        // The next upload does not wait its 6 hours, as after a plugin update.
        state.last_version.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::super::read_codex;
    use super::*;
    use crate::activity::scan::Cursor;
    use crate::activity::state::{Row, Zone};
    use crate::activity::{Event, Kind, Timing, Tokens};
    use crate::base::fsx::testdir::TestDir;

    const IMPORT_ONLY: &str = "11111111-1111-4111-8111-111111111111";
    const WENT_ON: &str = "22222222-2222-4222-8222-222222222222";
    const OWN: &str = "33333333-3333-4333-8333-333333333333";
    const GONE: &str = "44444444-4444-4444-8444-444444444444";

    fn turn(at: &str, id: &str) -> String {
        format!(
            r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"task_started","turn_id":"{id}"}}}}"#
        )
    }

    fn tokens(at: &str, total: u32, input: u32) -> String {
        format!(
            r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":{input},"output_tokens":0}}}}}}}}"#
        )
    }

    fn write(dir: &TestDir, sid: &str, lines: &[String]) {
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let path = sessions.join(format!("rollout-1-{sid}.jsonl"));
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    /// Fold in one event as older engines did, imports included.
    fn old(state: &mut State, at: &str, sid: &str, id: &str, input: Option<f64>) {
        #[expect(clippy::cast_precision_loss, reason = "a test's epoch milliseconds")]
        let ts = parse_iso_ms(at).unwrap() as f64;
        state.add_event(&Event {
            ts,
            timing: Timing::Own,
            agent: Agent::Codex,
            session_id: sid.into(),
            kind: if input.is_some() {
                Kind::Assistant
            } else {
                Kind::Turn
            },
            id: id.to_owned(),
            model: input.map(|i| if i == 0.0 { "zero" } else { "gpt-5" }.into()),
            tokens: input.map(|i| Tokens {
                i,
                ..Tokens::default()
            }),
        });
    }

    fn scan(dir: &TestDir, state: &mut State, stop: bool) {
        let stop = AtomicBool::new(stop);
        let mut checkpoint = |_: &State, _: &Cursor| {};
        let mut scan = Scan::new(state, &stop, &mut checkpoint);
        read_codex(
            dir.path().to_str().unwrap(),
            &mut Cursor::new(),
            &mut scan,
            0.0,
        );
    }

    fn row<'s>(state: &'s State, day: &str) -> Option<&'s Row> {
        state.rows().find(|r| r.d == day)
    }

    fn slots(row: &Row) -> u32 {
        row.bits.iter().map(|b| b.count_ones()).sum()
    }

    /// Two imports on the 5th beside own work, one of them gone on with on the 6th; a day of imports only on
    /// the 8th.
    fn fixture(dir: &TestDir) -> State {
        let import =
            |at: &str, total: u32| vec![turn(at, "external-import-turn-1"), tokens(at, total, 0)];
        write(dir, IMPORT_ONLY, &import("2026-12-05T10:00:00.000Z", 900));
        let mut went_on = import("2026-12-05T10:01:00.000Z", 50);
        went_on.push(turn("2026-12-06T09:00:00.000Z", "t-went-on"));
        went_on.push(tokens("2026-12-06T09:01:00.000Z", 60, 10));
        write(dir, WENT_ON, &went_on);
        write(
            dir,
            OWN,
            &[
                turn("2026-12-05T15:00:00.000Z", "t-own"),
                tokens("2026-12-05T15:01:00.000Z", 100, 100),
            ],
        );

        let mut s = State::empty(Zone::named("UTC").unwrap());
        let turn1 = "cx:t:external-import-turn-1";
        for (at, sid, total) in [
            ("2026-12-05T10:00:00.000Z", IMPORT_ONLY, 900),
            ("2026-12-05T10:01:00.000Z", WENT_ON, 50),
        ] {
            old(&mut s, at, sid, turn1, None);
            old(&mut s, at, sid, &format!("cx:u:{sid}:{total}"), Some(0.0));
        }
        let at = "2026-12-06T09:00:00.000Z";
        old(&mut s, at, WENT_ON, "cx:t:t-went-on", None);
        let at = "2026-12-06T09:01:00.000Z";
        old(
            &mut s,
            at,
            WENT_ON,
            &format!("cx:u:{WENT_ON}:60"),
            Some(10.0),
        );
        old(&mut s, "2026-12-05T15:00:00.000Z", OWN, "cx:t:t-own", None);
        let at = "2026-12-05T15:01:00.000Z";
        old(&mut s, at, OWN, &format!("cx:u:{OWN}:100"), Some(100.0));
        s
    }

    #[test]
    fn imports_leave_the_rows_and_real_work_stays() {
        let dir = TestDir::new("codex-imports");
        let mut s = fixture(&dir);
        // The 8th: only an import, which a row must not outlive.
        let only = "55555555-5555-4555-8555-555555555555";
        let at = "2026-12-08T10:00:00.000Z";
        let lines = [turn(at, "external-import-turn-1"), tokens(at, 7, 0)];
        write(&dir, only, &lines);
        old(&mut s, at, only, "cx:t:external-import-turn-1", None);
        old(&mut s, at, only, &format!("cx:u:{only}:7"), Some(0.0));
        s.last_version = "x".to_owned();
        let before = row(&s, "2026-12-05").unwrap();
        assert_eq!((before.s, before.t, slots(before)), (3, 2, 2));
        assert_eq!(before.u.len(), 2);

        scan(&dir, &mut s, false);
        let day = row(&s, "2026-12-05").unwrap();
        assert_eq!((day.s, day.t, slots(day)), (1, 1, 1));
        assert_eq!(day.u.len(), 1, "the imports' empty model entry is gone");
        assert!((day.u[0].1.i - 100.0).abs() < f64::EPSILON);
        assert!(day.quarters_add_up());
        let next = row(&s, "2026-12-06").unwrap();
        assert_eq!((next.s, next.t), (1, 1), "gone on with: real that day");
        assert!(row(&s, "2026-12-08").is_none(), "nothing real was left");
        assert_eq!(s.last_version, "", "the next upload is due at once");

        // A second run, and the scan after it, change nothing.
        let once = s.serialize();
        scan(&dir, &mut s, false);
        assert_eq!(s.serialize(), once);
    }

    #[test]
    fn what_no_rollout_explains_stays() {
        let dir = TestDir::new("codex-imports-gone");
        let mut s = fixture(&dir);
        // A chat whose rollout is gone, imported or not: its session stays, and so do that day's bits.
        let at = "2026-12-05T20:00:00.000Z";
        old(&mut s, at, GONE, &format!("cx:u:{GONE}:1"), Some(1.0));
        scan(&dir, &mut s, false);
        let day = row(&s, "2026-12-05").unwrap();
        assert_eq!((day.s, day.t, slots(day)), (2, 1, 3));
    }

    #[test]
    fn a_stopped_run_and_a_frozen_row_change_nothing() {
        let dir = TestDir::new("codex-imports-stop");
        let mut s = fixture(&dir);
        let before = s.serialize();
        scan(&dir, &mut s, true);
        assert_eq!(s.serialize(), before);

        // 41 days later the rows are frozen: no hashes, nothing to tell apart.
        #[expect(clippy::cast_precision_loss, reason = "a test's epoch milliseconds")]
        let later = parse_iso_ms("2027-01-20T00:00:00.000Z").unwrap() as f64;
        s.freeze(later);
        let frozen = s.serialize();
        scan(&dir, &mut s, false);
        assert_eq!(s.serialize(), frozen);
    }
}
