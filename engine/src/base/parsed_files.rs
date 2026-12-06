//! Parsed files reused only while each file is the same version (no TypeScript counterpart: TypeScript
//! re-reads and re-parses every file at every read; NOM-246).
//!
//! The helper reads every session record several times per 5 s (reconcile, the sweep, the Antigravity
//! settle tick, presence): with 200 records, ~700 open/read/parse rounds while nothing changed. A file's
//! [`FileIdentity`] (device, inode, size, mtime and ctime to the nanosecond) is taken from the open file
//! before and after each read, and checked with one `lstat` on EVERY later use: a match is the same bytes,
//! so the parse is the same; any write (atomic rename: a new inode; in place: a new ctime), any `stat`
//! error, or a read whose identity moved under it, means a fresh read. This is reading state, not caching
//! events: a lookup returns exactly what a fresh read would.
//!
//! The helper's own writes need no hook: they are atomic renames, and a renamed-in temp can never share the
//! replaced file's inode (both exist at once until the rename).
//!
//! A version younger than [`SETTLED`] is never kept ("racy git"): file times come from a clock that can be
//! coarse (Linux stamps ctime from the ~1-10 ms tick, HFS+ to the second), so a same-size in-place write in
//! the same tick as the version just read would carry the very same identity. A kept version is at least
//! that old when read, so any later write is stamped with a later time.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::fsx::{self, FileIdentity};

/// How old (by ctime) a file version must be before it is kept: past any filesystem's time granularity.
const SETTLED: Duration = Duration::from_secs(2);

/// Parsed files of one folder by file name. BOUND: the owner calls [`ParsedFiles::retain_listed`] with each
/// fresh listing, so it holds at most one entry per file the folder last showed (plus files read since).
#[derive(Debug)]
pub struct ParsedFiles<T> {
    /// `None`: that version did not parse (kept, so a corrupt file is not re-parsed at every read).
    entries: HashMap<String, (FileIdentity, Option<T>)>,
}

impl<T> Default for ParsedFiles<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}

impl<T: Clone> ParsedFiles<T> {
    /// `parse` of a fresh [`fsx::read_limited`] of `dir/name`, or the kept result for this very version:
    /// `None` when absent, unreadable, larger than `limit`, a link, or when `parse` says so.
    pub fn read(
        &mut self,
        dir: &Path,
        name: &str,
        limit: usize,
        parse: impl FnOnce(&str) -> Option<T>,
    ) -> Option<T> {
        self.read_at(dir, name, limit, parse, SystemTime::now())
    }

    /// [`ParsedFiles::read`] with the wall clock's `now` given.
    fn read_at(
        &mut self,
        dir: &Path,
        name: &str,
        limit: usize,
        parse: impl FnOnce(&str) -> Option<T>,
        now: SystemTime,
    ) -> Option<T> {
        let path = dir.join(name);
        if let Some(current) = FileIdentity::at(&path)
            && let Some((seen, parsed)) = self.entries.get(name)
            && *seen == current
        {
            return parsed.clone();
        }
        let Ok((text, identity)) = fsx::read_limited_identified(&path, limit) else {
            self.entries.remove(name);
            return None;
        };
        let parsed = parse(&text);
        // Written while being read, or too recently to tell the next write apart: the result is what a
        // fresh read gave, but it is kept nowhere.
        let settled = identity.filter(|id| {
            id.changed_at()
                .and_then(|t| t.checked_add(SETTLED))
                .is_some_and(|t| t <= now)
        });
        match settled {
            Some(identity) => {
                self.entries
                    .insert(name.to_owned(), (identity, parsed.clone()));
            }
            None => {
                self.entries.remove(name);
            }
        }
        parsed
    }

    /// Drop every entry whose file `names` (a fresh listing) does not show.
    pub fn retain_listed(&mut self, names: &[String]) {
        let listed: HashSet<&str> = names.iter().map(String::as_str).collect();
        self.entries
            .retain(|name, _| listed.contains(name.as_str()));
    }

    #[cfg(unix)]
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
// Unix only for now: the parse cache keys on file identity (dev/inode/ctime), not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::io::Write as _;

    const LIMIT: usize = 1 << 16;

    /// A clock far past every file's ctime, so every version read is old enough to keep.
    fn later() -> SystemTime {
        SystemTime::now() + Duration::from_secs(3600)
    }

    /// The whole text, or `None` for an empty file (a torn in-place write).
    fn whole(text: &str) -> Option<String> {
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn read(files: &mut ParsedFiles<String>, dir: &Path, name: &str) -> Option<String> {
        files.read_at(dir, name, LIMIT, whole, later())
    }

    /// Rewrite `path` IN PLACE (same inode, truncate + write), as a non-atomic writer would.
    fn write_in_place(path: &Path, body: &str) {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    #[test]
    fn a_hit_skips_the_parse_and_a_missing_file_is_none() {
        let dir = TestDir::new("pf-hit");
        fsx::atomic_write(&dir.path().join("a"), b"one", None).unwrap();
        let mut files = ParsedFiles::default();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("one"));
        let parsed_again = files.read_at(dir.path(), "a", LIMIT, |_| panic!("re-parsed"), later());
        assert_eq!(parsed_again.as_deref(), Some("one"));
        std::fs::remove_file(dir.path().join("a")).unwrap();
        assert_eq!(read(&mut files, dir.path(), "a"), None);
        assert_eq!(files.len(), 0, "a failed read drops the entry");
    }

    /// Same inode, same size, same second: only the nanosecond times move. With ctime and mtime left out of
    /// the identity this serves the old text.
    #[test]
    fn an_in_place_rewrite_of_the_same_size_in_the_same_second_is_read_fresh() {
        let dir = TestDir::new("pf-inplace");
        let path = dir.path().join("a");
        std::fs::write(&path, "aaaa").unwrap();
        let mut files = ParsedFiles::default();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("aaaa"));
        write_in_place(&path, "bbbb");
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("bbbb"));
    }

    /// An in-place rewrite whose mtime is then set back to the old value (same inode and size): only ctime
    /// tells the versions apart. Dropping ctime from the identity fails here.
    #[test]
    fn a_rewrite_with_its_mtime_set_back_is_read_fresh() {
        let dir = TestDir::new("pf-mtime");
        let path = dir.path().join("a");
        std::fs::write(&path, "aaaa").unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut files = ParsedFiles::default();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("aaaa"));
        write_in_place(&path, "bbbb");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("bbbb"));
    }

    /// The helper's (and every hook's) atomic write: a new inode renamed over the old name, same size.
    #[test]
    fn a_rename_over_is_read_fresh() {
        let dir = TestDir::new("pf-rename");
        let path = dir.path().join("a");
        fsx::atomic_write(&path, b"aaaa", None).unwrap();
        let mut files = ParsedFiles::default();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("aaaa"));
        fsx::atomic_write(&path, b"bbbb", None).unwrap();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("bbbb"));
    }

    /// A file deleted and re-created under the same name with the SAME inode number and size. APFS rarely
    /// reuses inodes, so the reuse is staged: the kept identity is the new file's except for its times.
    #[test]
    fn a_recreated_file_reusing_the_inode_is_read_fresh() {
        let dir = TestDir::new("pf-reuse");
        let path = dir.path().join("a");
        std::fs::write(&path, "bbbb").unwrap();
        let now = FileIdentity::at(&path).unwrap();
        let mut files = ParsedFiles::default();
        files.entries.insert(
            "a".to_owned(),
            (now.with_times_shifted(-7), Some("aaaa".to_owned())),
        );
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("bbbb"));
        // And a real delete + re-create, whatever inode it gets.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "cccc").unwrap();
        assert_eq!(read(&mut files, dir.path(), "a").as_deref(), Some("cccc"));
    }

    /// A version made just now is not kept: the next read parses again.
    #[test]
    fn a_version_younger_than_the_settle_time_is_not_kept() {
        let dir = TestDir::new("pf-young");
        fsx::atomic_write(&dir.path().join("a"), b"one", None).unwrap();
        let mut files = ParsedFiles::default();
        assert!(files.read(dir.path(), "a", LIMIT, whole).is_some());
        assert_eq!(files.len(), 0);
        assert!(read(&mut files, dir.path(), "a").is_some());
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn a_link_is_never_followed_even_after_a_hit() {
        let dir = TestDir::new("pf-link");
        let real = dir.path().join("real");
        std::fs::write(&real, "x").unwrap();
        let mut files = ParsedFiles::default();
        assert!(read(&mut files, dir.path(), "real").is_some());
        std::fs::remove_file(&real).unwrap();
        std::fs::write(dir.path().join("elsewhere"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &real).unwrap();
        assert_eq!(read(&mut files, dir.path(), "real"), None);
    }

    #[test]
    fn a_failed_parse_is_kept_and_the_listing_prunes() {
        let dir = TestDir::new("pf-prune");
        std::fs::write(dir.path().join("a"), "a").unwrap();
        std::fs::write(dir.path().join("empty"), "").unwrap();
        let mut files = ParsedFiles::default();
        assert!(read(&mut files, dir.path(), "a").is_some());
        assert_eq!(read(&mut files, dir.path(), "empty"), None);
        assert_eq!(
            files.len(),
            2,
            "a version that does not parse is kept as such"
        );
        files.retain_listed(&["a".to_owned()]);
        assert_eq!(files.len(), 1, "pruned to the listing");
    }

    /// Hooks rewriting files (atomically and in place) while the helper reads them in a loop: every read is
    /// a whole version some writer wrote (or a torn empty one, as a fresh read could see), and once the
    /// writers stop every read agrees with a fresh read.
    #[test]
    fn concurrent_writes_during_reads_never_leave_a_stale_version() {
        let dir = TestDir::new("pf-race");
        let names: Vec<String> = (0..8).map(|i| format!("s{i}")).collect();
        for n in &names {
            std::fs::write(dir.path().join(n), "v0000").unwrap();
        }
        let root = dir.path().to_owned();
        let writer_names = names.clone();
        let writer = std::thread::spawn(move || {
            for round in 1..=400usize {
                for (i, n) in writer_names.iter().enumerate() {
                    let body = format!("v{round:04}");
                    if (round + i).is_multiple_of(2) {
                        fsx::atomic_write(&root.join(n), body.as_bytes(), None).unwrap();
                    } else {
                        write_in_place(&root.join(n), &body);
                    }
                }
            }
        });
        let mut files = ParsedFiles::default();
        while !writer.is_finished() {
            for n in &names {
                if let Some(text) = read(&mut files, dir.path(), n) {
                    assert!(text.len() == 5 && text.starts_with('v'), "{text}");
                }
            }
        }
        writer.join().unwrap();
        for n in &names {
            assert_eq!(
                read(&mut files, dir.path(), n).as_deref(),
                Some("v0400"),
                "{n}"
            );
        }
    }
}
