//! Atomic write (temp + rename, mode), bounded reads from the start or end of a file, size-limited reads
//! of state files (`shared.ts` `atomicWrite`, `readPrefix`, `readSuffix`, `flagExists`).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Owner-only, for every credential- or content-bearing file (config, records, markers, traces).
pub const MODE_OWNER_ONLY: u32 = 0o600;

/// Per-write sequence for temp names. A process-wide counter is the honest shape here: uniqueness is a
/// property of the process (TypeScript's module-level `atomicWriteSeq`), and two writes of the same file
/// from one process (the courier and the sweep both rewriting a record) must never share a temp file, or
/// a shorter record written over a longer one leaves a mixed, unparseable file.
static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Crash-safe write: a fully written temp file renamed over the target, so a concurrent reader never sees
/// half a record. The temp is `<path>.<pid>.<seq>.tmp` (every reader skips `.tmp`, and the courier's
/// temp cleanup keys on that shape). `mode` applies to the new inode and survives the rename; `None`
/// leaves the umask default, which some files deliberately keep (plan 5.1: `free-mode`, `gone-strikes`,
/// `last-send`, `last-hook-*`, `watchdog.pid`). A missing parent directory is created as `mkdir -p` does,
/// owner-only ([`create_private_dir_all`], plan D88).
///
/// The temp is opened `O_CREAT|O_EXCL`: it can never follow a symlink planted at that name, and a stale
/// temp left by a dead process with the same pid is removed and the write retried once.
///
/// # Errors
///
/// Any I/O error creating the parent, writing the temp or renaming it; the temp is removed first.
pub fn atomic_write(path: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()> {
    atomic_write_creating_parent(path, data, mode, create_private_dir_all)
}

/// `mkdir -p` with every folder it CREATES owner-only (0700; plan D88, RUST-STYLE 6: "0600 files in a 0700
/// folder"). TypeScript's `mkdir(dirname(path), {recursive: true})` used the umask (0755 by default), so a
/// state folder a hook created before `run.sh` first ran (its `chmod 700`) was world-listable. A folder that
/// already exists keeps its mode.
///
/// # Errors
///
/// The `mkdir` error.
pub fn create_private_dir_all(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// [`atomic_write`], with the caller's way of creating a missing parent (a folder that must be created
/// with its own mode, like `outbox/`).
///
/// THE PARENT IS CREATED ONLY WHEN IT IS MISSING, which the temp's open reports as `NotFound`; the write is
/// then retried once. The result on disk is exactly what creating it up front gave (the folder exists
/// afterwards, made the same way), but the common case, a folder that is already there, skips the `mkdir`
/// and `stat` that `create_dir_all` costs on every call: a status hook makes three atomic writes, hundreds
/// of times an hour (measured: about 20 µs each on APFS).
///
/// # Errors
///
/// As [`atomic_write`], or the error `create_parent` returned.
pub fn atomic_write_creating_parent(
    path: &Path,
    data: &[u8],
    mode: Option<u32>,
    create_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = temp_path(path);
    let mut result = write_temp(&tmp, data, mode);
    if result
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
    {
        create_parent(parent)?;
        result = write_temp(&tmp, data, mode);
    }
    let result = result.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        // A unique name would otherwise be left behind forever.
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn temp_path(path: &Path) -> PathBuf {
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(path.as_os_str());
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// The temp, written whole; a stale temp at that name (a dead process with our pid) is removed and the write
/// retried once.
fn write_temp(tmp: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()> {
    write_new(tmp, data, mode).or_else(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            let _ = fs::remove_file(tmp);
            write_new(tmp, data, mode)
        } else {
            Err(e)
        }
    })
}

fn write_new(tmp: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let mut file = options.open(tmp)?;
    file.write_all(data)
}

/// Whether a read may follow a symbolic link at the final path component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    /// State files under `CC_DIR`: never follow a link planted where the engine reads (NOM-235).
    Refuse,
    /// Files owned by the agents or the user's repository (transcripts, `.git`, `HEAD`), which may
    /// legitimately be links (an old git writes a symlinked `HEAD`).
    Follow,
}

/// Open a file for reading only if it is a REGULAR file. `O_NONBLOCK` keeps a FIFO planted at the path
/// from blocking the open (a hook must never hang), and the `fstat` check refuses it, a directory or a
/// device before a byte is read; `O_NOFOLLOW` refuses a link when asked.
fn open_regular(path: &Path, links: Links) -> io::Result<File> {
    let mut flags = libc::O_NONBLOCK;
    if links == Links::Refuse {
        flags |= libc::O_NOFOLLOW;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Up to `max_bytes` from the START of a file, UTF-8 decoded with replacement characters (a transcript's
/// title lines sit near the top; one small read instead of a multi-MB file).
///
/// # Errors
///
/// The I/O error when the file cannot be opened or read.
pub fn read_prefix(path: &Path, max_bytes: usize) -> io::Result<String> {
    let file = open_regular(path, Links::Follow)?;
    let mut buf = Vec::with_capacity(max_bytes.min(1 << 20));
    file.take(u64::try_from(max_bytes).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Up to `max_bytes` from the END of a file, UTF-8 decoded with replacement characters (a cut through a
/// multi-byte character at the start becomes U+FFFD, as Node's decoder does).
///
/// # Errors
///
/// The I/O error when the file cannot be opened, measured or read.
pub fn read_suffix(path: &Path, max_bytes: usize) -> io::Result<String> {
    let mut file = open_regular(path, Links::Follow)?;
    let size = file.metadata()?.len();
    let want = u64::try_from(max_bytes).unwrap_or(u64::MAX).min(size);
    if want == 0 {
        return Ok(String::new());
    }
    file.seek(SeekFrom::Start(size - want))?;
    let mut buf = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    file.take(want).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Up to `max_bytes` from the start of a STATE file (under `CC_DIR`): never through a link, never a
/// FIFO or device (`readFileNoFollow`), UTF-8 decoded with replacement characters. A larger file is not an
/// error: its first `max_bytes` come back, so a caller can tell "oversized" from "unreadable".
///
/// # Errors
///
/// The I/O error when the file is missing, a link, not a regular file, or unreadable.
pub fn read_state_prefix(path: &Path, max_bytes: usize) -> io::Result<String> {
    let file = open_regular(path, Links::Refuse)?;
    let mut buf = Vec::with_capacity(max_bytes.min(1 << 16));
    file.take(u64::try_from(max_bytes).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Why a size-limited read failed.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("read: {0}")]
    Io(#[from] io::Error),
    /// The file is larger than its format can legitimately be: refused unread (RUST-STYLE section 6).
    #[error("read: file exceeds {limit} bytes")]
    TooLarge { limit: usize },
}

/// A whole STATE file (under `CC_DIR`) as text, refused when larger than `limit`, when it is a symbolic
/// link, or when it is not a regular file (see [`open_regular`]). TypeScript read these files whole; a
/// limit far above any real file keeps a corrupted or planted giant from being loaded into memory.
///
/// # Errors
///
/// [`ReadError::Io`] when the file cannot be opened or read (a link or a non-regular file is an
/// error), [`ReadError::TooLarge`] past `limit`.
pub fn read_limited(path: &Path, limit: usize) -> Result<String, ReadError> {
    read_limited_at(path, limit, Links::Refuse)
}

/// [`read_limited`] for a file owned by an agent or the user's repository, which may be a link.
///
/// # Errors
///
/// As [`read_limited`], except that a link is followed.
pub fn read_limited_following(path: &Path, limit: usize) -> Result<String, ReadError> {
    read_limited_at(path, limit, Links::Follow)
}

fn read_limited_at(path: &Path, limit: usize, links: Links) -> Result<String, ReadError> {
    let file = open_regular(path, links)?;
    let size = file.metadata()?.len();
    read_text(&file, size, limit)
}

/// The rest of `file` as text, at most `limit` bytes (`size` sizes the buffer).
fn read_text(mut file: &File, size: u64, limit: usize) -> Result<String, ReadError> {
    // Sized from the file up front: no growth means no stray copy of a secret-bearing file (the config)
    // left in freed memory, and the valid-UTF-8 fast path below hands this very buffer to the caller.
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    let mut buf = Vec::with_capacity(size.min(limit).saturating_add(1));
    Read::by_ref(&mut file)
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err(ReadError::TooLarge { limit });
    }
    Ok(match String::from_utf8(buf) {
        Ok(text) => text,
        Err(e) => {
            let bytes = zeroize::Zeroizing::new(e.into_bytes());
            String::from_utf8_lossy(&bytes).into_owned()
        }
    })
}

/// One version of a file: device, inode, size, and the modification and status-change times to the
/// nanosecond. Any write changes it: an atomic write is a new inode (its temp exists beside the file it
/// replaces, so the two can never share an inode), and an in-place write moves `ctime`, which no caller
/// can set back (`mtime` can be, with `utimes`, and that too moves `ctime`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileIdentity {
    fn of(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    /// This identity with both times moved by `secs`: an earlier version of the same inode and size.
    #[cfg(test)]
    pub(crate) fn with_times_shifted(self, secs: i64) -> Self {
        Self {
            mtime: (self.mtime.0 + secs, self.mtime.1),
            ctime: (self.ctime.0 + secs, self.ctime.1),
            ..self
        }
    }

    /// When this version was made (its ctime), `None` before the epoch.
    pub fn changed_at(&self) -> Option<std::time::SystemTime> {
        let secs = u64::try_from(self.ctime.0).ok()?;
        let nanos = u32::try_from(self.ctime.1).ok()?;
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
    }

    /// The identity of the regular file at `path` now, `None` on any error. Links are not followed: a link
    /// has its own inode, so it never matches the identity of a file read with [`read_limited_identified`].
    pub fn at(path: &Path) -> Option<Self> {
        fs::symlink_metadata(path)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|m| Self::of(&m))
    }
}

/// [`read_limited`] plus the identity of the version read, taken from the open file before and after the
/// read. `None` when the two differ (the file was written in place while being read): the text is still
/// returned, but no caller may keep it under an identity it might not match.
///
/// # Errors
///
/// As [`read_limited`].
pub fn read_limited_identified(
    path: &Path,
    limit: usize,
) -> Result<(String, Option<FileIdentity>), ReadError> {
    let file = open_regular(path, Links::Refuse)?;
    let before = FileIdentity::of(&file.metadata()?);
    let text = read_text(&file, before.size, limit)?;
    let after = FileIdentity::of(&file.metadata()?);
    Ok((text, (before == after).then_some(before)))
}

/// Is `path` a real directory (not a link) owned by `euid`? The guard the helper's outbox and courier
/// apply before touching a state dir (NOM-235 L1): a root helper run with someone else's HOME, or a
/// planted link, must not make it move or delete files there.
pub fn is_own_real_dir(path: &Path, euid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == euid)
}

/// `fs.access(path)` succeeds: the zero-byte flag files (`no-hold`, `no-outbox`). Any error, including a
/// dangling symlink, reads as absent.
pub fn flag_exists(path: &Path) -> bool {
    fs::metadata(path).is_ok()
}

/// `unlink(path).catch(() => {})`: removal where "already gone" and every other failure are equally fine.
/// Returns whether a file was removed, for callers that trace it.
pub fn remove_if_present(path: &Path) -> bool {
    fs::remove_file(path).is_ok()
}

#[cfg(test)]
pub(crate) mod testdir {
    //! A throwaway directory per test, removed on drop. No crate needed for twenty lines.
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug)]
    pub struct TestDir(PathBuf);

    impl TestDir {
        pub fn new(tag: &str) -> Self {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("nomo-rs-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::create_dir_all(&dir);
            Self(dir)
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testdir::TestDir;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn atomic_write_sets_the_mode_creates_parents_and_leaves_no_temp() -> io::Result<()> {
        let dir = TestDir::new("fsx");
        let target = dir.path().join("a/b/record.json");
        atomic_write(&target, b"{\"x\":1}", Some(MODE_OWNER_ONLY))?;
        atomic_write(&target, b"{}", Some(MODE_OWNER_ONLY))?;
        assert_eq!(fs::read(&target)?, b"{}");
        assert_eq!(fs::metadata(&target)?.permissions().mode() & 0o777, 0o600);
        let names: Vec<_> = fs::read_dir(dir.path().join("a/b"))?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        // D88: every folder the write created is owner-only; one that already existed keeps its mode.
        for created in ["a", "a/b"] {
            let mode = fs::metadata(dir.path().join(created))?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{created}");
        }
        fs::create_dir(dir.path().join("open"))?;
        fs::set_permissions(dir.path().join("open"), fs::Permissions::from_mode(0o755))?;
        atomic_write(&dir.path().join("open/x"), b"", None)?;
        assert_eq!(
            fs::metadata(dir.path().join("open"))?.permissions().mode() & 0o777,
            0o755
        );
        Ok(())
    }

    #[test]
    fn atomic_write_never_follows_a_planted_temp_symlink() -> io::Result<()> {
        let dir = TestDir::new("fsx-link");
        let target = dir.path().join("config.json");
        let victim = dir.path().join("victim");
        fs::write(&victim, b"keep")?;
        // Plant a symlink at the next temp name this process would use.
        let seq = WRITE_SEQ.load(Ordering::Relaxed);
        for n in seq..seq + 64 {
            let _ = std::os::unix::fs::symlink(
                &victim,
                dir.path()
                    .join(format!("config.json.{}.{n}.tmp", std::process::id())),
            );
        }
        atomic_write(&target, b"new", Some(MODE_OWNER_ONLY))?;
        assert_eq!(fs::read(&victim)?, b"keep");
        assert_eq!(fs::read(&target)?, b"new");
        Ok(())
    }

    #[test]
    fn state_reads_refuse_links_and_fifos() -> io::Result<()> {
        let dir = TestDir::new("fsx-safe");
        let target = dir.path().join("secret");
        fs::write(&target, b"{\"planted\":true}")?;
        let link = dir.path().join("config.json");
        std::os::unix::fs::symlink(&target, &link)?;
        assert!(
            read_limited(&link, 100).is_err(),
            "a planted link is not followed"
        );
        assert_eq!(
            read_limited_following(&link, 100).map_err(|e| io::Error::other(e.to_string()))?,
            "{\"planted\":true}"
        );
        let fifo = dir.path().join("free-mode");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        let started = std::time::Instant::now();
        assert!(read_limited(&fifo, 100).is_err(), "a FIFO is refused");
        assert!(read_prefix(&fifo, 100).is_err());
        assert!(read_suffix(&fifo, 100).is_err());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "and never blocks the open"
        );
        assert!(
            read_limited(dir.path(), 100).is_err(),
            "a directory is refused"
        );
        Ok(())
    }

    #[test]
    fn own_real_dir_guard() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let dir = TestDir::new("fsx-own");
        let me = fs::metadata(dir.path())?.uid();
        assert!(is_own_real_dir(dir.path(), me));
        assert!(!is_own_real_dir(dir.path(), me + 1), "another user's dir");
        let link = dir.path().join("state");
        std::os::unix::fs::symlink(dir.path(), &link)?;
        assert!(
            !is_own_real_dir(&link, me),
            "a link to a dir is not a real dir"
        );
        assert!(!is_own_real_dir(&dir.path().join("absent"), me));
        Ok(())
    }

    #[test]
    fn bounded_reads() -> io::Result<()> {
        let dir = TestDir::new("fsx-read");
        let path = dir.path().join("t.jsonl");
        fs::write(&path, "héllo world".as_bytes())?;
        assert_eq!(read_prefix(&path, 2)?, "h\u{FFFD}");
        assert_eq!(read_suffix(&path, 5)?, "world");
        assert_eq!(read_suffix(&path, 1000)?, "héllo world");
        assert!(matches!(
            read_limited(&path, 4),
            Err(ReadError::TooLarge { limit: 4 })
        ));
        assert_eq!(
            read_limited(&path, 100).map_err(|e| io::Error::other(e.to_string()))?,
            "héllo world"
        );
        assert!(flag_exists(&path));
        assert!(remove_if_present(&path));
        assert!(!flag_exists(&path));
        Ok(())
    }
}
