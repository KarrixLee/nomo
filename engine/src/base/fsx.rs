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
/// `last-send`, `last-hook-*`, `watchdog.pid`). The parent directory is created as `mkdir -p` does, with
/// the umask default.
///
/// The temp is opened `O_CREAT|O_EXCL`: it can never follow a symlink planted at that name, and a stale
/// temp left by a dead process with the same pid is removed and the write retried once.
///
/// # Errors
///
/// Any I/O error creating the parent, writing the temp or renaming it; the temp is removed first.
pub fn atomic_write(path: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path(path);
    let result = write_new(&tmp, data, mode).or_else(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            let _ = fs::remove_file(&tmp);
            write_new(&tmp, data, mode)
        } else {
            Err(e)
        }
    });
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

fn write_new(tmp: &Path, data: &[u8], mode: Option<u32>) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let mut file = options.open(tmp)?;
    file.write_all(data)
}

/// Up to `max_bytes` from the START of a file, UTF-8 decoded with replacement characters (a transcript's
/// title lines sit near the top; one small read instead of a multi-MB file).
///
/// # Errors
///
/// The I/O error when the file cannot be opened or read.
pub fn read_prefix(path: &Path, max_bytes: usize) -> io::Result<String> {
    let file = File::open(path)?;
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
    let mut file = File::open(path)?;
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

/// Why a size-limited read failed.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("read: {0}")]
    Io(#[from] io::Error),
    /// The file is larger than its format can legitimately be: refused unread (RUST-STYLE section 6).
    #[error("read: file exceeds {limit} bytes")]
    TooLarge { limit: usize },
}

/// A whole state file as text, refused when larger than `limit`. TypeScript read these files whole;
/// a limit far above any real file keeps a corrupted or planted giant from being loaded into memory.
///
/// # Errors
///
/// [`ReadError::Io`] when the file cannot be opened or read, [`ReadError::TooLarge`] past `limit`.
pub fn read_limited(path: &Path, limit: usize) -> Result<String, ReadError> {
    let file = File::open(path)?;
    let mut buf = Vec::new();
    file.take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err(ReadError::TooLarge { limit });
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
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
