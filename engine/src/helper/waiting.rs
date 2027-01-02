//! The rows of an agent the phone's app cannot draw yet (Muse Code, `agents/app_gate.rs`). Its hooks keep them in
//! `sessions-waiting/`, where no net sends them: they only count in "coding now" (`presence.rs`). Once the app says
//! that it knows the agent, a session that is running right now moves to `sessions/` and appears on the phone at
//! once, without waiting for its next prompt. A pairing with an app that does not know it moves them back.
//!
//! They follow the clocks of every other row: a turn with no event for 30 minutes is over, and a finished row goes
//! after 75.

use std::path::Path;
use std::rc::Rc;

use super::nets::idle_reap::CLAUDE_IDLE_REAP_MS;
use super::nets::retire::is_retire_eligible;
use super::nets::snapshot::{is_done_state, record_unmoved_at};
use super::record_cache::RecordCache;
use super::sweep::{Verdict, classify_session};
use crate::agents::{Agent, app_gate};
use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::record::{Record, record_path};

/// What the helper keeps between two looks.
#[derive(Debug, Default)]
pub struct WaitingRows {
    /// The pairing and its gate at the last look at `sessions/`.
    looked: Option<(PairingId, bool)>,
    /// The waiting rows, each read again only when its file changed. BOUND: pruned to every look's listing.
    records: RecordCache,
}

impl WaitingRows {
    /// Put every waiting agent's rows where they belong. Returns how many live ones still wait: the helper stays
    /// for them. Without Muse this is one `readdir` of a folder that is not there and one look at the gate:
    /// `sessions` (the records of `sessions/`) is read only when the pairing or the gate has changed, or when
    /// there is a waiting folder.
    pub fn sync(
        &mut self,
        paths: &StatePaths,
        pairing: &PairingId,
        now: UnixMillis,
        alive: &dyn Fn(Pid) -> bool,
        sessions: &mut RecordCache,
    ) -> usize {
        let (shown_dir, waiting_dir) = (paths.sessions_dir(), paths.sessions_waiting_dir());
        let open = app_gate::open(paths, pairing, Agent::Muse);
        let changed = self
            .looked
            .as_ref()
            .is_none_or(|(p, o)| (p, *o) != (pairing, open));
        if changed {
            // Cloned on purpose: kept between the looks.
            self.looked = Some((pairing.clone(), open));
        }
        if !open && (changed || waiting_dir.exists()) {
            for (id, record) in muse_rows(&shown_dir, sessions) {
                move_row(&shown_dir, &waiting_dir, &id, &record, None);
            }
        }
        let mut left = 0;
        let mut listed = Vec::new();
        for (id, record) in muse_rows(&waiting_dir, &mut self.records) {
            let path = record_path(&waiting_dir, &id);
            listed.push(format!("{}.json", id.as_str()));
            if classify_session(Some(&record), now, alive) != Verdict::Keep
                || is_retire_eligible(&record, now)
            {
                fsx::remove_if_present(&path);
                continue;
            }
            let done = is_done_state(&record);
            if !done && silent(&record, now) {
                finish(&waiting_dir, &id, &record);
                left += 1;
                continue;
            }
            // A turn that ended before the app knew Muse is no news: that row appears with its next prompt. One
            // the phone had before goes back as it was.
            let told = !record.done_pending();
            if open && (!done || told) {
                move_row(&waiting_dir, &shown_dir, &id, &record, Some(!done));
            } else {
                left += 1;
            }
        }
        self.records.retain_listed(&listed);
        left
    }
}

/// No event for as long as the idle net waits. A question counts too: nobody sees this row's yellow hand.
fn silent(record: &Record, now: UnixMillis) -> bool {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let now = now.0 as f64;
    record
        .number_field("ts")
        .is_some_and(|ts| now - ts >= CLAUDE_IDLE_REAP_MS)
}

/// The turn is over, as far as anyone can tell. Its clock stays, and its next tool opens it again.
fn finish(dir: &Path, id: &SessionId, record: &Record) {
    // A copy: the cache keeps the row as it was read.
    let mut over = record.clone();
    over.set_value("op", "done".into());
    over.set_value("lastEvent", "done".into());
    over.set_value("donePending", true.into());
    // A hook may have written or ended it meanwhile. A write that fails is tried again at the next look.
    if record_unmoved_at(&record_path(dir, id), record) {
        let _ = over.write(dir, id);
    }
}

fn muse_rows(dir: &Path, records: &mut RecordCache) -> Vec<(SessionId, Rc<Record>)> {
    records
        .read_all(dir)
        .into_iter()
        .filter(|(_, record)| record.agent_literal() == Some(Agent::Muse.as_str()))
        .filter_map(|(stem, record)| Some((SessionId::parse(&stem)?, record)))
        .collect()
}

/// The newer of the two stays. `owed`: the phone must be sent this row (`nets/pending_update.rs` does).
fn move_row(from: &Path, to: &Path, id: &SessionId, record: &Record, owed: Option<bool>) {
    let source = record_path(from, id);
    let newer = Record::read(to, id).is_some_and(|there| there.ts() >= record.ts());
    if !newer {
        // A copy: the cache keeps the row as it was read.
        let mut moved = record.clone();
        if let Some(owed) = owed {
            moved.set_value("updatePending", owed.into());
        }
        // A hook wrote or ended it since it was read: the next look takes what is there then.
        if !record_unmoved_at(&source, record) {
            return;
        }
        if moved.write(to, id).is_err() {
            return; // it stays where it is, and the next cycle tries again
        }
        if !source.exists() {
            take_back(&record_path(to, id), &moved);
        }
    }
    fsx::remove_if_present(&source);
}

/// The session of the row just written ended right then: that row must not come back. One that a hook has written
/// there since is the session's next turn, and stays.
fn take_back(target: &Path, written: &Record) {
    if record_unmoved_at(target, written) {
        fsx::remove_if_present(target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    const NOW: UnixMillis = UnixMillis(1_790_000_000_000);

    fn row(dir: &Path, id: &str, agent: &str, event: &str, ts: i64) {
        std::fs::create_dir_all(dir).unwrap();
        let op = if event == "done" { "done" } else { "update" };
        let text = serde_json::json!({
            "agent": agent, "op": op, "lastEvent": event, "ts": ts, "pid": std::process::id(), "blob": "b",
            "donePending": event == "done",
        });
        std::fs::write(dir.join(format!("{id}.json")), text.to_string()).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        all
    }

    /// The gate opens: the running session goes to the phone, a finished one and a dead one do not. It closes
    /// again (another phone): every Muse row, and only those, leaves the folder whose rows are sent.
    #[test]
    fn rows_follow_the_gate() {
        let dir = TestDir::new("waiting-rows");
        let paths = StatePaths::at(dir.path());
        let pairing = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let (sessions, waiting) = (paths.sessions_dir(), paths.sessions_waiting_dir());
        let at = |ago: i64| NOW.0 - ago;
        row(&waiting, "runs", "muse", "working", at(1_000));
        row(&waiting, "over", "muse", "done", at(1_000));
        row(&waiting, "old", "muse", "working", at(25 * 3_600_000));
        row(&sessions, "other", "claude", "working", at(1_000));
        let (mut rows, mut records) = (WaitingRows::default(), RecordCache::default());
        let mut sync = || rows.sync(&paths, &pairing, NOW, &|_| true, &mut records);
        assert_eq!(
            sync(),
            2,
            "closed: both live rows wait, the old one is gone"
        );
        assert_eq!(names(&waiting), ["over.json", "runs.json"]);

        app_gate::remember(&paths, &pairing, &["muse".to_owned()]).unwrap();
        assert_eq!(sync(), 1);
        assert_eq!(names(&waiting), ["over.json"]);
        assert_eq!(names(&sessions), ["other.json", "runs.json"]);
        let runs = Record::read(&sessions, &SessionId::parse("runs").unwrap()).unwrap();
        assert!(runs.update_pending(), "the next sweep sends it");

        // A hook wrote the row anew in `sessions/` meanwhile: that one stays.
        row(&waiting, "runs", "muse", "needsAttention", at(2_000));
        assert_eq!(sync(), 1);
        let runs = Record::read(&sessions, &SessionId::parse("runs").unwrap()).unwrap();
        assert_eq!(runs.last_event(), Some("working"));

        app_gate::remember(&paths, &pairing, &[]).unwrap();
        assert_eq!(sync(), 2);
        assert_eq!(names(&sessions), ["other.json"]);
        assert_eq!(names(&waiting), ["over.json", "runs.json"]);
    }

    #[test]
    fn only_the_row_just_written_is_taken_back() {
        let dir = TestDir::new("waiting-back");
        row(dir.path(), "s", "muse", "working", NOW.0);
        let id = SessionId::parse("s").unwrap();
        let target = record_path(dir.path(), &id);
        let written = Record::read(dir.path(), &id).unwrap();
        row(dir.path(), "s", "muse", "working", NOW.0 + 5);
        take_back(&target, &written);
        assert_eq!(names(dir.path()), ["s.json"], "a hook's own");
        row(dir.path(), "s", "muse", "working", NOW.0);
        take_back(&target, &written);
        assert_eq!(names(dir.path()), [""; 0]);
    }

    /// 30 minutes without an event: the turn is over and counts no more. 75 minutes: the row is gone. One whose
    /// process nobody found is ended by the same two clocks, never as a dead one.
    #[test]
    fn a_waiting_row_follows_the_idle_clocks() {
        const MINUTE: i64 = 60_000;
        let dir = TestDir::new("waiting-clocks");
        let paths = StatePaths::at(dir.path());
        let pairing = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let waiting = paths.sessions_waiting_dir();
        row(&waiting, "busy", "muse", "working", NOW.0 - 29 * MINUTE);
        row(&waiting, "quiet", "muse", "working", NOW.0 - 31 * MINUTE);
        row(
            &waiting,
            "asks",
            "muse",
            "needsAttention",
            NOW.0 - 31 * MINUTE,
        );
        row(&waiting, "over", "muse", "done", NOW.0 - 76 * MINUTE);
        let lost = SessionId::parse("busy").unwrap();
        let mut record = Record::read(&waiting, &lost).unwrap();
        record.set_value("pid", 1.into());
        record.write(&waiting, &lost).unwrap();
        let on_windows = |p: Pid| p != Pid(1);
        let (mut rows, mut records) = (WaitingRows::default(), RecordCache::default());
        let mut sync = |now: i64| {
            let now = UnixMillis(NOW.0 + now);
            rows.sync(&paths, &pairing, now, &on_windows, &mut records)
        };
        let event = |id: &str| {
            let id = SessionId::parse(id).unwrap();
            let record = Record::read(&waiting, &id)?;
            record.last_event().map(str::to_owned)
        };
        assert_eq!(sync(0), 3);
        assert_eq!(event("busy").as_deref(), Some("working"));
        assert_eq!(event("quiet").as_deref(), Some("done"));
        assert_eq!(event("asks").as_deref(), Some("done"));
        assert_eq!(names(&waiting), ["asks.json", "busy.json", "quiet.json"]);
        assert_eq!(sync(2 * MINUTE), 3);
        assert_eq!(event("busy").as_deref(), Some("done"));
        assert_eq!(sync(45 * MINUTE), 1, "the two silent ones are gone");
        assert_eq!(sync(47 * MINUTE), 0);
        assert_eq!(names(&waiting), [""; 0]);
    }

    /// Without Muse the records of `sessions/` are read at the first look and when the gate changes, and never
    /// again (a row that turns up in between is a stand-in for "was it read").
    #[test]
    fn without_muse_nothing_is_read_twice() {
        let dir = TestDir::new("waiting-cost");
        let paths = StatePaths::at(dir.path());
        let pairing = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        let other = PairingId::parse("fedcba9876543210fedcba9876543210").unwrap();
        let sessions = paths.sessions_dir();
        row(&sessions, "one", "claude", "working", NOW.0);
        let (mut rows, mut records) = (WaitingRows::default(), RecordCache::default());
        let mut sync =
            |pairing: &PairingId| rows.sync(&paths, pairing, NOW, &|_| true, &mut records);
        assert_eq!(sync(&pairing), 0);
        row(&sessions, "seen", "muse", "working", NOW.0);
        assert_eq!(sync(&pairing), 0);
        assert_eq!(names(&sessions), ["one.json", "seen.json"], "not looked at");
        assert_eq!(sync(&other), 1, "another pairing: looked at");
        assert_eq!(names(&sessions), ["one.json"]);
    }
}
