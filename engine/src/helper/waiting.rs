//! The rows of an agent the phone's app cannot draw yet (Muse Code, `agents/app_gate.rs`). Its hooks keep them in
//! `sessions-waiting/`, where no net sends them: they only count in "coding now" (`presence.rs`). Once the app says
//! that it knows the agent, a session that is running right now moves to `sessions/` and appears on the phone at
//! once, without waiting for its next prompt. A pairing with an app that does not know it moves them back.

use std::path::Path;

use super::sweep::{Verdict, classify_session};
use crate::agents::{Agent, app_gate};
use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::record::{Record, record_path};
use crate::wire::envelope::Op;

/// Put every waiting agent's rows where they belong. Returns how many live ones still wait: the helper stays
/// for them. The common case is one `readdir` of an absent folder and, with the gate closed, one of `sessions/`.
pub fn sync(
    paths: &StatePaths,
    pairing: &PairingId,
    now: UnixMillis,
    alive: &dyn Fn(Pid) -> bool,
) -> usize {
    let (sessions, waiting) = (paths.sessions_dir(), paths.sessions_waiting_dir());
    let open = app_gate::open(paths, pairing, Agent::Muse);
    if !open {
        for (id, record) in muse_rows(&sessions) {
            move_row(&sessions, &waiting, &id, record, None);
        }
    }
    let mut left = 0;
    for (id, record) in muse_rows(&waiting) {
        if classify_session(Some(&record), now, alive) != Verdict::Keep {
            fsx::remove_if_present(&record_path(&waiting, &id));
            continue;
        }
        let done = record.op() == Some(Op::Done) || record.last_event() == Some("done");
        // A turn that ended before the app knew Muse is no news: that row appears with its next prompt. One the
        // phone had before goes back as it was.
        let told = !record.done_pending();
        if open && (!done || told) {
            move_row(&waiting, &sessions, &id, record, Some(!done));
        } else {
            left += 1;
        }
    }
    left
}

fn muse_rows(dir: &Path) -> Vec<(SessionId, Record)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = SessionId::parse(name.strip_suffix(".json")?)?;
            let record = Record::read(dir, &id)?;
            (record.agent_literal() == Some(Agent::Muse.as_str())).then_some((id, record))
        })
        .collect()
}

/// The newer of the two stays. `owed`: the phone must be sent this row (`nets/pending_update.rs` does).
fn move_row(from: &Path, to: &Path, id: &SessionId, mut record: Record, owed: Option<bool>) {
    let newer = Record::read(to, id).is_some_and(|there| there.ts() >= record.ts());
    if !newer {
        if let Some(owed) = owed {
            record.set_value("updatePending", owed.into());
        }
        if record.write(to, id).is_err() {
            return; // it stays where it is, and the next cycle tries again
        }
    }
    fsx::remove_if_present(&record_path(from, id));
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
        let sync = || sync(&paths, &pairing, NOW, &|_| true);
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
}
