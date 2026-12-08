//! The folder doorbell: rings when something in a folder changes, says nothing about what (the caller
//! re-reads the folder). Shared by the courier (`outbox/`) and the LAN frame store (`sessions/`, CC's
//! `~/.claude/sessions`). Replaces `notify`'s `FSEvents` backend on macOS (NOM-244).
//!
//! macOS: one kqueue `EVFILT_VNODE` watch on the folder itself, which fires when an entry is created,
//! removed or renamed in or out (every writer of ours renames a finished temp file into place). Linking
//! `FSEvents` cost every start of this binary, hooks included, about 1.25 ms of dyld work for a watcher only
//! the helper runs. A folder whose files may be rewritten IN PLACE (CC's own session files, a record an
//! older writer or a test fixture rewrote) also gets one watch per matching file ([`Files::AlsoWritesTo`]), bounded at [`MAX_FILE_WATCHES`].
//!
//! Everything else: `notify` (inotify on Linux, `ReadDirectoryChangesW` on Windows, NOM-343). On Windows the
//! parent folder is watched too, only to see the folder itself go.
//!
//! Hostile input (RUST-STYLE 6, plan D36): the folder is opened by this module with `O_NOFOLLOW` and
//! checked to be a real directory (never a link or junction) and, on Unix, owned by this user, so a
//! foreign folder is never watched there. Windows has no owner check: the state folder's privacy is the
//! profile's access list (NOM-326). A watched file is opened `O_NOFOLLOW|O_NONBLOCK` (a FIFO planted there can neither block nor be watched)
//! and kept only if it is a regular file. Nothing here reads a byte of any file.

use std::path::Path;

/// The most files watched one by one in a folder (one descriptor each): CC keeps one session file per live
/// process and our `sessions/` one record (and maybe a hold) per tracked session, a few dozen at most. Past
/// it the extra files are not watched; entries appearing and going still ring, and the sweep's reconcile
/// still reads every file.
pub const MAX_FILE_WATCHES: usize = 128;

/// Which writes inside the folder ring, besides entries appearing, disappearing or being renamed.
#[derive(Debug, Clone, Copy)]
pub enum Files {
    /// Only the folder's entries (every writer renames its file into place).
    FolderOnly,
    /// Also in-place writes to the files whose names match.
    AlsoWritesTo(fn(&str) -> bool),
}

/// A live folder watch. Dropping it stops the watch.
#[derive(Debug)]
pub struct FolderWatch(imp::Watch);

impl FolderWatch {
    /// Watch `dir` and call `ring` (from another thread) on every change. `None` when the folder is
    /// missing, is a link or junction, is not a directory or (on Unix) is not this user's, or the watch could not be set up.
    pub fn new(dir: &Path, files: Files, ring: impl Fn() + Send + 'static) -> Option<Self> {
        imp::Watch::start(dir, files, ring).ok().map(Self)
    }

    /// `false` once the watch has ended: the folder was deleted, renamed or revoked (a re-made folder is a
    /// new one, so the caller watches again), or the watch failed.
    pub fn is_alive(&self) -> bool {
        self.0.is_alive()
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    use kqueue::{EventData, EventFilter, FilterFlag, Ident, Vnode};

    use super::{Files, MAX_FILE_WATCHES};

    /// The folder itself: a write is an entry change; delete, rename and revoke end the watch.
    const FOLDER_FLAGS: FilterFlag = FilterFlag::NOTE_WRITE
        .union(FilterFlag::NOTE_EXTEND)
        .union(FilterFlag::NOTE_DELETE)
        .union(FilterFlag::NOTE_RENAME)
        .union(FilterFlag::NOTE_REVOKE);
    /// A file rewritten in place.
    const FILE_FLAGS: FilterFlag = FilterFlag::NOTE_WRITE
        .union(FilterFlag::NOTE_EXTEND)
        .union(FilterFlag::NOTE_DELETE)
        .union(FilterFlag::NOTE_RENAME);

    #[derive(Debug)]
    pub struct Watch {
        /// Closing it wakes the watch thread (EOF on its end), which then exits.
        stop: Option<UnixStream>,
        thread: Option<JoinHandle<()>>,
        dead: Arc<AtomicBool>,
    }

    impl Watch {
        pub fn start(
            dir: &Path,
            files: Files,
            ring: impl Fn() + Send + 'static,
        ) -> io::Result<Self> {
            let folder = open_owned_folder(dir)?;
            let (stop, stop_rx) = UnixStream::pair()?;
            let mut kq = kqueue::Watcher::new()?;
            kq.add_fd(folder.as_raw_fd(), EventFilter::EVFILT_VNODE, FOLDER_FLAGS)?;
            kq.add_fd(
                stop_rx.as_raw_fd(),
                EventFilter::EVFILT_READ,
                FilterFlag::empty(),
            )?;
            let mut file_watches = FileWatches {
                dir: dir.to_path_buf(),
                matches: match files {
                    Files::FolderOnly => None,
                    Files::AlsoWritesTo(matches) => Some(matches),
                },
                open: HashMap::new(),
            };
            file_watches.sync(&mut kq);
            kq.watch()?;
            let dead = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&dead);
            let thread = std::thread::Builder::new()
                .name("nomo-folder-watch".to_owned())
                .spawn(move || {
                    let ended = run(&mut kq, &folder, &stop_rx, &mut file_watches, &ring);
                    if ended == Ended::Gone {
                        flag.store(true, Ordering::Relaxed);
                        ring();
                    }
                })?;
            Ok(Self {
                stop: Some(stop),
                thread: Some(thread),
                dead,
            })
        }

        pub fn is_alive(&self) -> bool {
            !self.dead.load(Ordering::Relaxed)
                && self.thread.as_ref().is_some_and(|t| !t.is_finished())
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            drop(self.stop.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Ended {
        /// The owner dropped the watch.
        Stopped,
        /// The folder went away, or kqueue failed: the owner should watch again.
        Gone,
    }

    fn run(
        kq: &mut kqueue::Watcher,
        folder: &File,
        stop: &UnixStream,
        files: &mut FileWatches,
        ring: &impl Fn(),
    ) -> Ended {
        let folder_fd = folder.as_raw_fd();
        let stop_fd = stop.as_raw_fd();
        loop {
            // `None` only before `watch()` succeeded, which `start` made sure of.
            let Some(event) = kq.poll_forever(None) else {
                return Ended::Gone;
            };
            match (event.ident, event.data) {
                (Ident::Fd(fd), _) if fd == stop_fd => return Ended::Stopped,
                (Ident::Fd(fd), EventData::Vnode(change)) if fd == folder_fd => match change {
                    Vnode::Delete | Vnode::Rename | Vnode::Revoke => return Ended::Gone,
                    _ => {
                        if files.sync(kq) && kq.watch().is_err() {
                            return Ended::Gone;
                        }
                        ring();
                    }
                },
                // A watched file was written (or went away: the folder's own event re-syncs the list).
                (_, EventData::Vnode(_)) => ring(),
                // A late event for a file watch already closed, or an interrupted wait: nothing to do.
                (_, EventData::Error(e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::Interrupted
                    ) => {}
                // kqueue itself failed: never spin on it.
                (_, EventData::Error(_)) => return Ended::Gone,
                _ => {}
            }
        }
    }

    /// The folder, opened without following a link and only to be watched (`O_EVTONLY`: it never keeps a
    /// volume from unmounting), refused unless it is a directory owned by this user (plan D36). `std` with
    /// `libc` flags, as `fsx` opens state files (rustix has no `O_EVTONLY`).
    fn open_owned_folder(dir: &Path) -> io::Result<File> {
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_EVTONLY)
            .open(dir)?;
        let meta = folder.metadata()?;
        if !meta.is_dir() || meta.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not a directory of ours",
            ));
        }
        Ok(folder)
    }

    /// The per-file watches of a [`Files::AlsoWritesTo`] folder, kept in step with its entries.
    struct FileWatches {
        dir: PathBuf,
        matches: Option<fn(&str) -> bool>,
        /// Name → the open file and its `(dev, ino)` (a file renamed over the name is a new one).
        open: HashMap<OsString, (File, (u64, u64))>,
    }

    impl FileWatches {
        /// Watch the matching files now in the folder and drop the watches of those gone or replaced.
        /// `true` when the set changed (the caller re-registers it with `watch()`).
        fn sync(&mut self, kq: &mut kqueue::Watcher) -> bool {
            let Some(matches) = self.matches else {
                return false;
            };
            let mut present: HashMap<OsString, (u64, u64)> = HashMap::new();
            if let Ok(entries) = std::fs::read_dir(&self.dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if present.len() >= MAX_FILE_WATCHES || !name.to_str().is_some_and(matches) {
                        continue;
                    }
                    if let Ok(meta) = entry.metadata()
                        && meta.is_file()
                    {
                        present.insert(name, (meta.dev(), meta.ino()));
                    }
                }
            }
            let before = self.open.len();
            let mut changed = false;
            self.open.retain(|name, (file, id)| {
                let keep = present.get(name) == Some(id);
                if !keep {
                    let _ = kq.remove_fd(file.as_raw_fd(), EventFilter::EVFILT_VNODE);
                }
                keep
            });
            changed |= self.open.len() != before;
            for (name, id) in present {
                if self.open.contains_key(&name) {
                    continue;
                }
                if let Some(file) = open_regular_for_events(&self.dir.join(&name), id)
                    && kq
                        .add_fd(file.as_raw_fd(), EventFilter::EVFILT_VNODE, FILE_FLAGS)
                        .is_ok()
                {
                    self.open.insert(name, (file, id));
                    changed = true;
                }
            }
            changed
        }
    }

    /// A file to watch: never through a link, never blocking on a FIFO, and only the regular file that the
    /// listing saw (`id`).
    fn open_regular_for_events(path: &Path, id: (u64, u64)) -> Option<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_EVTONLY)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        (meta.is_file() && (meta.dev(), meta.ino()) == id).then_some(file)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use notify::Watcher as _;

    use super::Files;
    use crate::base::fsx;

    #[derive(Debug)]
    pub struct Watch {
        _watcher: notify::RecommendedWatcher,
        /// Set by the watcher's thread when the watch ended: an error, or the folder itself deleted or moved
        /// away (Linux: `IN_DELETE_SELF`/`IN_MOVE_SELF`, after which inotify drops the watch with `IN_IGNORED`
        /// and goes quiet; Windows: the parent folder's watch sees the entry go).
        dead: Arc<AtomicBool>,
        /// The folder and its identity at start ([`fsx::dir_id`]): a backstop for a self event lost to a queue
        /// overflow. Not enough alone: Linux file systems hand a re-made folder the freed inode number at
        /// once, so a deleted-and-re-made folder can show the same `(dev, ino)` (seen on ext4 in CI).
        dir: PathBuf,
        id: (u64, u64),
    }

    impl Watch {
        /// inotify and `ReadDirectoryChangesW` both report writes inside a non-recursive folder watch, so
        /// `files` needs nothing more here.
        pub fn start(
            dir: &Path,
            _files: Files,
            ring: impl Fn() + Send + 'static,
        ) -> io::Result<Self> {
            let id = folder_of_ours(dir)?;
            let dead = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&dead);
            // The folder as an absolute path, and the path it is watched by: notify 9 reports events in the
            // form the watch was given (an entry inside as `root/<name>`), so the checks below compare like
            // with like.
            let root = if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                std::env::current_dir()?.join(dir)
            };
            let folder = root.clone();
            #[cfg(windows)]
            let parent = root.parent().map(Path::to_path_buf);
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    match event {
                        // Opening or reading a file (our own scans) is no change: ignoring it keeps a scan
                        // from ringing for the next one (inotify reports opens).
                        Ok(e) if e.kind.is_access() => return,
                        // Windows: the parent folder's watch (below) reports every entry beside ours too.
                        #[cfg(windows)]
                        Ok(e) if about_a_sibling(&e, &root) => return,
                        // The folder itself was deleted (`Remove`) or moved away (`Modify(Name)`): the watch
                        // is over, as kqueue's NOTE_DELETE/NOTE_RENAME end it on macOS.
                        Ok(e) if ends_the_watch(&e, &root) => flag.store(true, Ordering::Relaxed),
                        Ok(_) => {}
                        Err(_) => flag.store(true, Ordering::Relaxed),
                    }
                    ring();
                })
                .map_err(io::Error::other)?;
            watcher
                .watch(&folder, notify::RecursiveMode::NonRecursive)
                .map_err(io::Error::other)?;
            // Windows: `ReadDirectoryChangesW` says nothing about the watched folder ITSELF, and notify drops
            // the watch of a deleted folder in silence. The parent's watch sees the folder's entry removed or
            // renamed, so the watch ends and rings at once, as inotify's self events do on Linux, instead of
            // waiting for the sweep to notice.
            #[cfg(windows)]
            if let Some(parent) = &parent {
                watcher
                    .watch(parent, notify::RecursiveMode::NonRecursive)
                    .map_err(io::Error::other)?;
            }
            Ok(Self {
                _watcher: watcher,
                dead,
                dir: dir.to_path_buf(),
                id,
            })
        }

        pub fn is_alive(&self) -> bool {
            !self.dead.load(Ordering::Relaxed) && fsx::dir_id(&self.dir) == Some(self.id)
        }
    }

    /// The folder's identity when it is a real folder (not a link or junction) of ours: on Unix owned by this
    /// user (plan D36); Windows has no owner check (the state folder's privacy is the profile's access list,
    /// NOM-326).
    fn folder_of_ours(dir: &Path) -> io::Result<(u64, u64)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::symlink_metadata(dir)?;
            if meta.uid() != rustix::process::geteuid().as_raw() {
                return Err(not_ours());
            }
        }
        fsx::dir_id(dir).ok_or_else(not_ours)
    }

    fn not_ours() -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, "not a directory of ours")
    }

    /// An event about the watched folder ITSELF going away: removed, or renamed (inotify's `IN_MOVE_SELF`
    /// arrives as a rename "from" on the folder's own path; on Windows the parent's watch reports a rename
    /// of the entry, either way, and a folder renamed OVER the name is a new folder too).
    fn ends_the_watch(event: &notify::Event, root: &Path) -> bool {
        use notify::event::{EventKind, ModifyKind};
        matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
        ) && event.paths.iter().any(|p| p == root)
    }

    /// An event of the parent's watch about another entry of the parent folder.
    #[cfg(windows)]
    fn about_a_sibling(event: &notify::Event, root: &Path) -> bool {
        !event.paths.is_empty()
            && event
                .paths
                .iter()
                .all(|p| p != root && p.parent() == root.parent())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn counter() -> (Arc<AtomicUsize>, impl Fn() + Send + 'static) {
        let rings = Arc::new(AtomicUsize::new(0));
        let r = Arc::clone(&rings);
        (rings, move || {
            r.fetch_add(1, Ordering::SeqCst);
        })
    }

    /// Wait (bounded) until `cond` holds.
    fn eventually(cond: impl Fn() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cond()
    }

    #[test]
    fn a_file_renamed_into_the_folder_rings() {
        let dir = TestDir::new("watch-ring");
        let (rings, ring) = counter();
        let watch = FolderWatch::new(dir.path(), Files::FolderOnly, ring).unwrap();
        std::fs::write(dir.path().join("f.tmp"), "x").unwrap();
        std::fs::rename(dir.path().join("f.tmp"), dir.path().join("f.json")).unwrap();
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 0));
        assert!(watch.is_alive());
    }

    /// A deleted folder ends the watch (and rings, so the owner looks); a re-made folder is watched again.
    #[test]
    fn a_replaced_folder_ends_the_watch_and_a_new_one_works() {
        let dir = TestDir::new("watch-replace");
        let folder = dir.path().join("outbox");
        std::fs::create_dir(&folder).unwrap();
        let (rings, ring) = counter();
        let watch = FolderWatch::new(&folder, Files::FolderOnly, ring).unwrap();
        std::fs::remove_dir(&folder).unwrap();
        assert!(eventually(|| !watch.is_alive()));
        // The last ring arrives from the watch's thread, possibly after `is_alive` already reads false.
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 0));
        std::fs::create_dir(&folder).unwrap();
        let (rings, ring) = counter();
        let again = FolderWatch::new(&folder, Files::FolderOnly, ring).unwrap();
        std::fs::write(folder.join("a.json"), "x").unwrap();
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 0));
        assert!(again.is_alive());
    }

    /// Entries changing BESIDE the watched folder never ring (on Windows the parent folder is watched too, to
    /// see the folder itself go: its other entries, such as the state folder's trace log, are not ours).
    #[test]
    fn changes_beside_the_folder_do_not_ring() {
        let dir = TestDir::new("watch-sibling");
        let folder = dir.path().join("outbox");
        std::fs::create_dir(&folder).unwrap();
        let (rings, ring) = counter();
        let watch = FolderWatch::new(&folder, Files::FolderOnly, ring).unwrap();
        std::fs::write(dir.path().join("trace.log"), "x").unwrap();
        std::fs::write(dir.path().join("trace.log"), "xy").unwrap();
        std::fs::create_dir(dir.path().join("other")).unwrap();
        std::fs::remove_file(dir.path().join("trace.log")).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(rings.load(Ordering::SeqCst), 0);
        assert!(watch.is_alive());
        // And the folder's own entries still ring.
        std::fs::write(folder.join("a.json"), "x").unwrap();
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 0));
    }

    #[test]
    fn links_files_and_missing_folders_are_refused() {
        let dir = TestDir::new("watch-refuse");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // A junction: the folder link any Windows user can make (a symbolic link needs a privilege).
        #[cfg(windows)]
        crate::base::fsx::testdir::junction(&link, &real);
        std::fs::write(dir.path().join("file"), "x").unwrap();
        for path in [link, dir.path().join("file"), dir.path().join("missing")] {
            assert!(
                FolderWatch::new(&path, Files::FolderOnly, || {}).is_none(),
                "{path:?}"
            );
        }
    }

    /// CC rewrites its session files in place: a matching file's write rings, a planted FIFO (Unix) is never
    /// opened in a way that blocks, and a file created after the watch started is picked up.
    #[test]
    fn in_place_writes_to_matching_files_ring() {
        let dir = TestDir::new("watch-files");
        let existing = dir.path().join("1.json");
        std::fs::write(&existing, "{}").unwrap();
        #[cfg(unix)]
        make_fifo(&dir.path().join("2.json"));
        let (rings, ring) = counter();
        let _watch = FolderWatch::new(
            dir.path(),
            Files::AlsoWritesTo(|n| Path::new(n).extension().is_some_and(|e| e == "json")),
            ring,
        )
        .unwrap();
        // Written and closed, as CC writes its files (`writeFileSync`): Windows reports an in-place write to
        // a file still open only when its handle closes (or the cache is flushed), not at the write.
        append_one_byte(&existing);
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 0));
        // A file created later: its creation rings, then an in-place write to it rings again.
        let later = dir.path().join("3.json");
        std::fs::write(&later, "{}").unwrap();
        assert!(eventually(|| rings.load(Ordering::SeqCst) > 1));
        std::thread::sleep(Duration::from_millis(50));
        let before = rings.load(Ordering::SeqCst);
        append_one_byte(&later);
        assert!(eventually(|| rings.load(Ordering::SeqCst) > before));
    }

    /// Open `path`, append one byte, close it.
    fn append_one_byte(path: &Path) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(b" ").unwrap();
    }

    /// A FIFO for the test, made by `mkfifo(1)` (the engine has no `mkfifo` call of its own).
    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }
}
