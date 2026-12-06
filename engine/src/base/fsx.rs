//! Atomic write (temp + rename, mode), bounded reads from the start or end of a file, size-limited reads
//! of state files (`shared.ts` `atomicWrite`, `readPrefix`, `readSuffix`, `flagExists`).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The error every Windows path that is not built yet returns (NOM-319): said plainly and passed up like any
/// other I/O error (an entry traces it), never a panic and never a pretend success. `what` names the missing
/// piece and the issue that builds it.
#[cfg(windows)]
pub fn not_on_windows_yet(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what}: not supported on Windows yet"),
    )
}

/// `FILE_FLAG_OPEN_REPARSE_POINT`: open a symbolic link or junction ITSELF instead of what it points to, the
/// Windows counterpart of `O_NOFOLLOW` (a link then fails the regular-file check). A Win32 constant, no crate.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// What the state folder's privacy (owner-only folders and files, plan D88/D98) needs and Windows does not
/// have yet: an owner-only access list and an owner check by SID (NOM-326).
#[cfg(windows)]
const PRIVATE_STATE_ON_WINDOWS: &str = "owner-only state files (NOM-326)";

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
    create_dir_all_mode(path, 0o700)
}

/// `mkdir -p` with `mode` on every folder it creates (`DirBuilder::mode`, under the umask). Windows: refused
/// until folders get an owner-only access list (NOM-326).
///
/// # Errors
///
/// The `mkdir` error; on Windows always [`not_on_windows_yet`].
pub fn create_dir_all_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(path)
    }
    #[cfg(windows)]
    {
        let _ = path;
        Err(not_on_windows_yet(&format!(
            "{PRIVATE_STATE_ON_WINDOWS}, folder mode {mode:o}"
        )))
    }
}

/// `mkdir` of ONE new folder with `mode` (it must not exist yet: `AlreadyExists` otherwise). Windows: refused,
/// as [`create_dir_all_mode`].
///
/// # Errors
///
/// The `mkdir` error; on Windows always [`not_on_windows_yet`].
pub fn create_dir_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(mode).create(path)
    }
    #[cfg(windows)]
    {
        let _ = path;
        Err(not_on_windows_yet(&format!(
            "{PRIVATE_STATE_ON_WINDOWS}, folder mode {mode:o}"
        )))
    }
}

/// The mode a file created through `options` gets (`OpenOptionsExt::mode`, under the umask). Windows: refused,
/// a file mode has no meaning there and an owner-only access list comes with NOM-326.
///
/// # Errors
///
/// On Windows always [`not_on_windows_yet`].
pub fn new_file_mode(options: &mut OpenOptions, mode: u32) -> io::Result<&mut OpenOptions> {
    #[cfg(unix)]
    {
        Ok(options.mode(mode))
    }
    #[cfg(windows)]
    {
        let _ = options;
        Err(not_on_windows_yet(&format!(
            "{PRIVATE_STATE_ON_WINDOWS}, mode {mode:o}"
        )))
    }
}

/// `O_NOFOLLOW`: a link at the final path component fails the open. Windows: the link is opened as itself
/// (`FILE_FLAG_OPEN_REPARSE_POINT`), so it is never followed and fails any regular-file check.
pub fn refuse_links(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW)
    }
    #[cfg(windows)]
    {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
    }
}

/// `O_NOFOLLOW | O_NONBLOCK`: as [`refuse_links`], and a FIFO planted at the name cannot hang the open.
/// Windows has no FIFOs at file paths, so only the link rule applies there.
pub fn refuse_links_and_fifos(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
    }
    #[cfg(windows)]
    {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
    }
}

/// `O_NONBLOCK`: a FIFO at the path cannot hang the open (links are followed). Nothing to add on Windows,
/// which has no FIFOs at file paths.
pub fn never_block(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NONBLOCK)
    }
    #[cfg(windows)]
    {
        options
    }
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
        new_file_mode(&mut options, mode)?;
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
///
/// A STATE file ([`Links::Refuse`]) must also be OURS (plan D98): owned by this process's effective uid,
/// one compare on the `fstat` already made. A folder that was open to other users (umask 002, D94) may
/// hold a regular file another user put there (a `config.json` with their url and key, so events would be
/// sealed to their phone); tightening the folder afterwards does not make that file ours, so it is not
/// read. An agent's or repository's file ([`Links::Follow`]) is read whoever owns it.
///
/// Windows: a link is refused the same way (opened as itself, `FILE_FLAG_OPEN_REPARSE_POINT`, it is not a
/// regular file) and there are no FIFOs at file paths, but a STATE file has no owner check yet, so it is not
/// read at all (NOM-326).
#[cfg(unix)]
fn open_regular(path: &Path, links: Links) -> io::Result<File> {
    let owner = (links == Links::Refuse).then(|| rustix::process::geteuid().as_raw());
    open_regular_owned(path, links, owner)
}

#[cfg(windows)]
fn open_regular(path: &Path, links: Links) -> io::Result<File> {
    if links == Links::Refuse {
        return Err(not_on_windows_yet(PRIVATE_STATE_ON_WINDOWS));
    }
    let file = OpenOptions::new().read(true).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_regular_owned(path: &Path, links: Links, owner: Option<u32>) -> io::Result<File> {
    use std::os::unix::fs::MetadataExt as _;
    let mut flags = libc::O_NONBLOCK;
    if links == Links::Refuse {
        flags |= libc::O_NOFOLLOW;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if owner.is_some_and(|uid| meta.uid() != uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "another user's file",
        ));
    }
    Ok(file)
}

/// Open a state-folder log for appending (the traces, `outbox-fallbacks`): created 0600, never through a link
/// (`O_NOFOLLOW`), never blocking on a planted FIFO (`O_NONBLOCK`), and only ever a regular file of ours
/// (D98), checked on the opened descriptor. `None` when it cannot be used.
///
/// ANOTHER USER'S REGULAR FILE IS REPLACED, not skipped (NOM-266). The folder already passed the guard (a real
/// 0700 folder of ours), so a foreign file in it is a leftover: an agent once run under `sudo` that kept HOME
/// leaves root's `session-trace.log`, which no later write could append to, silently, forever. Unlinking a
/// name in our own folder needs no right over the file; the new file is made `O_EXCL`, so a name re-planted in
/// between is refused, not used. Root's file is 0600, so we cannot even open it: whose it is then comes from
/// an lstat of the name. A link, a FIFO or a folder at the name is left alone.
#[cfg(unix)]
pub fn open_own_append(path: &Path) -> Option<File> {
    open_append_owned(path, rustix::process::geteuid().as_raw())
}

/// [`open_own_append`] on Windows: `None` (no log is written) until files have an owner check (NOM-326).
#[cfg(windows)]
pub fn open_own_append(_path: &Path) -> Option<File> {
    None
}

/// [`open_own_append`] for the owner `uid` (tests stand in another owner).
#[cfg(unix)]
fn open_append_owned(path: &Path, uid: u32) -> Option<File> {
    use std::os::unix::fs::MetadataExt as _;
    let open = |create: bool| {
        let mut options = OpenOptions::new();
        options
            .append(true)
            .mode(MODE_OWNER_ONLY)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        if create {
            options.create_new(true);
        } else {
            options.create(true);
        }
        options.open(path)
    };
    match open(false) {
        Ok(file) => {
            let meta = file.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            if meta.uid() == uid {
                return Some(file);
            }
        }
        // Root's 0600 leftover cannot be opened at all, so whose it is comes from the NAME (lstat, never
        // followed): only a regular file of another owner is replaced. A link fails the open with ELOOP and a
        // FIFO is not a regular file; neither reaches the unlink.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let meta = fs::symlink_metadata(path).ok()?;
            if !meta.file_type().is_file() || meta.uid() == uid {
                return None;
            }
        }
        Err(_) => return None,
    }
    fs::remove_file(path).ok()?;
    let file = open(true).ok()?;
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.uid() == uid)
        .then_some(file)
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
    #[cfg(unix)]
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
    #[cfg(unix)]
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
    #[cfg(unix)]
    pub fn at(path: &Path) -> Option<Self> {
        fs::symlink_metadata(path)
            .ok()
            .filter(fs::Metadata::is_file)
            .map(|m| Self::of(&m))
    }

    /// [`FileIdentity::at`] on Windows: always `None` ("not known", which every caller already handles by not
    /// keeping what it read). std has no stable file index or change time there yet (NOM-326).
    #[cfg(windows)]
    pub fn at(_path: &Path) -> Option<Self> {
        None
    }
}

/// [`read_limited`] plus the identity of the version read, taken from the open file before and after the
/// read. `None` when the two differ (the file was written in place while being read): the text is still
/// returned, but no caller may keep it under an identity it might not match.
///
/// # Errors
///
/// As [`read_limited`].
#[cfg(unix)]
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

/// [`read_limited_identified`] on Windows: the text with no identity (see [`FileIdentity::at`]).
///
/// # Errors
///
/// As [`read_limited`].
#[cfg(windows)]
pub fn read_limited_identified(
    path: &Path,
    limit: usize,
) -> Result<(String, Option<FileIdentity>), ReadError> {
    Ok((read_limited(path, limit)?, None))
}

/// Why a folder of the state tree must not be used (plan D93).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirProblem {
    /// A symbolic link where a real folder belongs.
    Link,
    /// Something other than a folder (a file, a FIFO, a socket).
    NotDir,
    /// A folder another user owns (an agent run under `sudo` that keeps HOME, or a folder swapped in).
    Owner,
    /// It cannot be opened, or its mode could not be tightened.
    Unreadable,
    /// A relative state root (`NOMO_CC_DIR=rel`): it would name a folder inside whatever project the agent
    /// runs in (security read F6).
    Relative,
    /// Windows, until the state folder can be checked there (owner by SID, owner-only access list; NOM-326).
    #[cfg(windows)]
    NotOnWindowsYet,
}

impl DirProblem {
    pub const fn as_str(self) -> &'static str {
        match self {
            DirProblem::Link => "link",
            DirProblem::NotDir => "not-dir",
            DirProblem::Owner => "owner",
            DirProblem::Unreadable => "unreadable",
            DirProblem::Relative => "relative",
            #[cfg(windows)]
            DirProblem::NotOnWindowsYet => "not-on-windows-yet",
        }
    }
}

/// Why a state FILE is not read (plan D16): what [`read_limited`] refuses, said out loud by `status-cmd`
/// and `pair` (hooks stay silent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileProblem {
    /// A symbolic link (a dotfile manager's `config.json`, or a planted one).
    Link,
    /// A FIFO, a socket, a device or a folder where a file belongs.
    NotRegular,
    /// A regular file another user owns (put there while the folder was open to them, D98).
    Owner,
    /// A regular file root owns: a leftover of an agent once run under `sudo` that kept HOME (NOM-266).
    RootOwned,
    /// Windows, where no state file is read until files have an owner check (NOM-326).
    #[cfg(windows)]
    NotOnWindowsYet,
}

/// Why the state file at `path` would not be read, `None` when it is a regular file or absent. One
/// `lstat`, for the commands that explain; the reads themselves refuse on their own (`O_NOFOLLOW`).
#[cfg(unix)]
pub fn state_file_problem(path: &Path) -> Option<FileProblem> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::symlink_metadata(path).ok()?;
    file_problem(
        meta.file_type(),
        meta.uid(),
        rustix::process::geteuid().as_raw(),
    )
}

/// [`state_file_problem`] on Windows: a link or a non-file is named as on Unix; any other file that is there is
/// refused, because the reads refuse it (NOM-326).
#[cfg(windows)]
pub fn state_file_problem(path: &Path) -> Option<FileProblem> {
    let kind = fs::symlink_metadata(path).ok()?.file_type();
    Some(if kind.is_symlink() {
        FileProblem::Link
    } else if !kind.is_file() {
        FileProblem::NotRegular
    } else {
        FileProblem::NotOnWindowsYet
    })
}

/// [`state_file_problem`]'s verdict on what the lstat saw: a file of type `kind` owned by `owner`, read by `me`.
/// Apart so a test can name root's file without a root-owned file to point at (none can be made without root).
#[cfg(unix)]
fn file_problem(kind: fs::FileType, owner: u32, me: u32) -> Option<FileProblem> {
    if kind.is_symlink() {
        Some(FileProblem::Link)
    } else if !kind.is_file() {
        Some(FileProblem::NotRegular)
    } else if owner != me {
        Some(if owner == 0 {
            FileProblem::RootOwned
        } else {
            FileProblem::Owner
        })
    } else {
        None
    }
}

/// A folder that passed [`secure_own_dir`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirCheck {
    /// Not there: whoever needs it creates it owner-only ([`create_private_dir_all`]).
    Absent,
    /// A real folder of ours, already owner-only.
    Private,
    /// A real folder of ours that other users could enter; now 0700 (plan D94). `from` is the old mode.
    Tightened { from: u32 },
}

/// The guard every state folder passes before an entry touches it (plan D93, D94): a REAL folder (never a
/// link), owned by `uid`, and owner-only. A group- or world-accessible folder of ours is tightened to 0700
/// on the spot, so a user with umask 002 keeps working while the `staff` group loses the right to enter it
/// and swap its entries.
///
/// The common case costs one `lstat` (measured on APFS: about 1 µs a folder, against about 11-12 µs for an
/// open, `fstat` and close; a hook runs this for three folders on every start). Only a folder that needs
/// tightening is opened (`O_DIRECTORY | O_NOFOLLOW`): `fstat` on that descriptor must show the very folder
/// `lstat` saw (device and inode), and `fchmod` tightens that descriptor, so a link at the name is never
/// followed, not even by the `chmod`, and a folder swapped in between is refused, not tightened.
///
/// # Errors
///
/// The [`DirProblem`] that makes the folder unusable.
#[cfg(unix)]
pub fn secure_own_dir(path: &Path, uid: u32) -> Result<DirCheck, DirProblem> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(DirCheck::Absent),
        Err(_) => return Err(DirProblem::Unreadable),
    };
    if meta.file_type().is_symlink() {
        return Err(DirProblem::Link);
    }
    if !meta.is_dir() {
        return Err(DirProblem::NotDir);
    }
    if meta.uid() != uid {
        return Err(DirProblem::Owner);
    }
    let mode = meta.mode() & 0o7777;
    #[expect(
        clippy::verbose_bit_mask,
        reason = "`mode & 0o077` reads as \"no group or other bits\"; `trailing_zeros() >= 6` hides that"
    )]
    if mode & 0o077 == 0 {
        return Ok(DirCheck::Private);
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| DirProblem::Unreadable)?;
    let opened = dir.metadata().map_err(|_| DirProblem::Unreadable)?;
    if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) || opened.uid() != uid {
        return Err(DirProblem::Unreadable); // swapped between the lstat and the open
    }
    dir.set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|_| DirProblem::Unreadable)?;
    Ok(DirCheck::Tightened { from: mode })
}

/// [`secure_own_dir`] on Windows: a missing folder is still [`DirCheck::Absent`] (whoever needs it creates it,
/// and that is refused too), anything there is refused until it can be checked (NOM-326).
///
/// # Errors
///
/// [`DirProblem::NotOnWindowsYet`] for any folder that exists, [`DirProblem::Unreadable`] when it cannot be
/// looked at.
#[cfg(windows)]
pub fn secure_own_dir(path: &Path, _uid: u32) -> Result<DirCheck, DirProblem> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(DirCheck::Absent),
        Err(_) => Err(DirProblem::Unreadable),
        Ok(_) => Err(DirProblem::NotOnWindowsYet),
    }
}

/// The (device, inode) of the real folder at `path` now, `None` when it is missing, a link or not a folder:
/// a folder re-made or swapped under the same name has another one.
///
/// Windows: always `None` (std has no stable file index there yet; NOM-326), which callers read as "not
/// known", as for a missing folder.
#[cfg(windows)]
pub fn dir_id(_path: &Path) -> Option<(u64, u64)> {
    None
}

/// The (device, inode) of the real folder at `path` now, `None` when it is missing, a link or not a folder:
/// a folder re-made or swapped under the same name has another one.
#[cfg(unix)]
pub fn dir_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    fs::symlink_metadata(path)
        .ok()
        .filter(fs::Metadata::is_dir)
        .map(|m| (m.dev(), m.ino()))
}

/// The file's inode number (`st_ino`, Node's `stat.ino`): the activity cursor tells a replaced file from an
/// appended one by it.
///
/// # Errors
///
/// None on Unix. On Windows always [`not_on_windows_yet`]: std has no stable file index there yet, and the
/// activity scan comes to Windows with NOM-330.
pub fn inode(meta: &fs::Metadata) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(meta.ino())
    }
    #[cfg(windows)]
    {
        let _ = meta;
        Err(not_on_windows_yet(
            "file identity for the activity scan (NOM-330)",
        ))
    }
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

// Unix only: every case here is about modes, links, FIFOs and owners, or reads a state file, which Windows
// refuses until NOM-326.
#[cfg(test)]
#[cfg(unix)]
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
    fn secure_own_dir_refuses_links_files_and_strangers_and_tightens_ours() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let dir = TestDir::new("fsx-own");
        let me = fs::metadata(dir.path())?.uid();
        let mode = |p: &Path| fs::metadata(p).map(|m| m.mode() & 0o7777);
        let state = dir.path().join("state");
        fs::create_dir(&state)?;
        fs::set_permissions(&state, fs::Permissions::from_mode(0o775))?;
        // D94: umask 002's group-writable folder is tightened, not refused, and only then reads as private.
        assert_eq!(
            secure_own_dir(&state, me),
            Ok(DirCheck::Tightened { from: 0o775 })
        );
        assert_eq!(mode(&state)?, 0o700);
        assert_eq!(secure_own_dir(&state, me), Ok(DirCheck::Private));
        fs::set_permissions(&state, fs::Permissions::from_mode(0o705))?;
        assert_eq!(
            secure_own_dir(&state, me),
            Ok(DirCheck::Tightened { from: 0o705 })
        );
        // D93: another user's folder is refused and left exactly as it is.
        fs::set_permissions(&state, fs::Permissions::from_mode(0o777))?;
        assert_eq!(secure_own_dir(&state, me + 1), Err(DirProblem::Owner));
        assert_eq!(mode(&state)?, 0o777);
        // A link to a real folder of ours is refused, and its target's mode is never touched.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&state, &link)?;
        assert_eq!(secure_own_dir(&link, me), Err(DirProblem::Link));
        assert_eq!(mode(&state)?, 0o777);
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling)?;
        assert_eq!(secure_own_dir(&dangling, me), Err(DirProblem::Link));
        let file = dir.path().join("file");
        fs::write(&file, b"")?;
        assert_eq!(secure_own_dir(&file, me), Err(DirProblem::NotDir));
        let fifo = dir.path().join("fifo");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        assert_eq!(secure_own_dir(&fifo, me), Err(DirProblem::NotDir));
        assert_eq!(
            secure_own_dir(&dir.path().join("absent"), me),
            Ok(DirCheck::Absent)
        );
        Ok(())
    }

    /// NOM-266: a log another user owns in our folder (root's, from an old sudo run) is replaced by a fresh file,
    /// never left to swallow every later line. The owner is stood in for, as no test can chown.
    #[test]
    fn a_foreign_log_is_replaced_not_skipped() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt as _;
        let dir = TestDir::new("fsx-append");
        let path = dir.path().join("session-trace.log");
        fs::write(&path, b"root's old lines\n")?;
        let me = fs::metadata(&path)?.uid();
        let before = fs::metadata(&path)?.ino();
        // Ours: appended to in place.
        let mut file = open_append_owned(&path, me).ok_or_else(|| io::Error::other("refused"))?;
        file.write_all(b"x\n")?;
        drop(file);
        assert_eq!(fs::read(&path)?, b"root's old lines\nx\n");
        // Another owner's: unlinked and made again, empty and 0600. (Made by us, it is still not the stand-in
        // owner's, so this call answers `None`; the real owner check passes it.) A second name holds the old
        // inode alive, so the new file can never reuse its number (Linux hands a freed inode straight back).
        let held = dir.path().join("old-inode");
        fs::hard_link(&path, &held)?;
        assert!(open_append_owned(&path, me + 1).is_none());
        let after = fs::metadata(&path)?;
        assert_ne!(after.ino(), before);
        assert_eq!(fs::read(&held)?, b"root's old lines\nx\n"); // the old file was unlinked, never written
        assert_eq!((after.len(), after.mode() & 0o777), (0, 0o600));
        assert!(open_own_append(&path).is_some());
        // A link or a FIFO at the name is never replaced, written or followed.
        let victim = dir.path().join("victim");
        fs::write(&victim, b"v")?;
        let link = dir.path().join("permission-trace.log");
        std::os::unix::fs::symlink(&victim, &link)?;
        assert!(open_append_owned(&link, me + 1).is_none());
        assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
        assert_eq!(fs::read(&victim)?, b"v");
        Ok(())
    }

    /// The real sudo leftover: root's log is 0600, so we cannot even open it. It is still replaced (lstat, not
    /// the failed open, tells whose it is). Stood in for by a file of ours at 000 and another owner's uid; a
    /// FIFO we cannot open is never touched, nor is a 000 file that IS ours.
    #[test]
    fn an_unopenable_foreign_log_is_replaced() -> io::Result<()> {
        use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
        let dir = TestDir::new("fsx-append-locked");
        let path = dir.path().join("session-trace.log");
        fs::write(&path, b"root's old lines\n")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        let me = fs::metadata(&path)?.uid();
        let before = fs::metadata(&path)?.ino();
        let held = dir.path().join("old-inode");
        fs::hard_link(&path, &held)?;
        // Ours at 000: left alone (not a leftover).
        assert!(open_append_owned(&path, me).is_none());
        assert_eq!(fs::metadata(&path)?.ino(), before);
        // Another owner's: unlinked and made again, empty and 0600.
        assert!(open_append_owned(&path, me + 1).is_none());
        let after = fs::metadata(&path)?;
        assert_ne!(after.ino(), before);
        assert_eq!((after.len(), after.mode() & 0o777), (0, 0o600));
        assert!(open_own_append(&path).is_some());
        // A FIFO we cannot open is never replaced.
        let fifo = dir.path().join("permission-trace.log");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .args(["-m", "000"])
                .arg(&fifo)
                .status()?
                .success()
        );
        assert!(open_append_owned(&fifo, me + 1).is_none());
        assert!(fs::symlink_metadata(&fifo)?.file_type().is_fifo());
        Ok(())
    }

    #[test]
    fn state_file_problem_names_what_the_reads_refuse() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt as _;
        let dir = TestDir::new("fsx-fileproblem");
        let real = dir.path().join("real.json");
        fs::write(&real, b"{}")?;
        assert_eq!(state_file_problem(&real), None);
        assert_eq!(state_file_problem(&dir.path().join("absent")), None);
        let link = dir.path().join("config.json");
        std::os::unix::fs::symlink(&real, &link)?;
        assert_eq!(state_file_problem(&link), Some(FileProblem::Link));
        assert!(read_limited(&link, 100).is_err(), "and the read refuses it");
        assert_eq!(
            state_file_problem(dir.path()),
            Some(FileProblem::NotRegular)
        );
        // Root's file (NOM-266: a leftover of a run under sudo) is told apart from another user's plant. No
        // system file stands in for root's (on NixOS `/etc/hosts` is a link, NOM-282): the owner is named.
        let meta = fs::symlink_metadata(&real)?;
        let (kind, me) = (meta.file_type(), meta.uid());
        assert_eq!(file_problem(kind, me, me), None);
        assert_eq!(file_problem(kind, 0, me), Some(FileProblem::RootOwned));
        assert_eq!(file_problem(kind, me + 1, me), Some(FileProblem::Owner));
        let link_kind = fs::symlink_metadata(&link)?.file_type();
        assert_eq!(file_problem(link_kind, 0, me), Some(FileProblem::Link));
        Ok(())
    }

    #[test]
    fn a_state_file_another_user_owns_is_not_read() -> io::Result<()> {
        use std::os::unix::fs::MetadataExt as _;
        // D98 (security read F1): no test can chown without root, so the owner the read expects is moved.
        let dir = TestDir::new("fsx-owner");
        let path = dir.path().join("config.json");
        fs::write(&path, b"{}")?;
        let me = fs::metadata(&path)?.uid();
        assert!(open_regular_owned(&path, Links::Refuse, Some(me)).is_ok());
        let refused = open_regular_owned(&path, Links::Refuse, Some(me + 1)).map(drop);
        assert_eq!(
            refused.map_err(|e| e.kind()),
            Err(io::ErrorKind::PermissionDenied)
        );
        // The real entry points ask for this process's euid: our own file passes.
        assert!(read_limited(&path, 100).is_ok());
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
