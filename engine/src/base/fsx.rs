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
use std::sync::OnceLock;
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

/// `FILE_FLAG_BACKUP_SEMANTICS`: without it Windows refuses to open a folder at all.
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

/// `FILE_ATTRIBUTE_REPARSE_POINT`: set on every symbolic link, junction and other reparse point.
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// `FILE_READ_ATTRIBUTES`: the one right a look at a file's identity needs (no read of its bytes, so a file
/// another program opened without sharing reads can still be looked at).
#[cfg(windows)]
const FILE_READ_ATTRIBUTES: u32 = 0x80;

// WINDOWS PRIVACY RULE (NOM-326, README "State folder guard"; the counterpart of the uid check and the
// 0600/0700 modes, which Windows does not have): the state folder must lie inside the user's profile folder,
// whose access list Windows already limits to the user, SYSTEM and Administrators ([`profile_problem`]); no
// folder between the profile and the state folder, no state folder and no state file may be a reparse point
// (symbolic link or junction, [`is_link`]); and the engine changes no access list: everything it creates
// inherits the profile's. No owner (SID) check: it needs `GetSecurityInfo`, i.e. `unsafe` or another crate.

/// Owner-only, for every credential- or content-bearing file (config, records, markers, traces).
pub const MODE_OWNER_ONLY: u32 = 0o600;

/// Per-write sequence for temp names. A process-wide counter is the honest shape here: uniqueness is a
/// property of the process (TypeScript's module-level `atomicWriteSeq`), and two writes of the same file
/// from one process (the courier and the sweep both rewriting a record) must never share a temp file, or
/// a shorter record written over a longer one leaves a mixed, unparseable file.
static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The state folder this process found in place when it started ([`keep_state_root`]). Process-wide like
/// [`WRITE_SEQ`]: it is a fact about this process's start, set once, and every folder the engine creates
/// goes through [`create_dir_all_mode`], which reads it.
static KEPT_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Remember `root` as a state folder that existed when this process started (plan D88): from now on no
/// write in this process creates it again. A folder removed under a running process (an uninstall, the user
/// deleting it, another folder renamed into place) used to come back empty with the next write's `mkdir -p`
/// (the helper's usage save did it within one sweep), so the user's delete was undone and the folder renamed
/// in could not take the name (BS-NEW-128). Folders below it are still created as needed. A process that
/// started with no state folder (a hook's very first run) still creates it (plan D88). Called by the entry
/// guard; a second call changes nothing.
pub fn keep_state_root(root: &Path) {
    if root.is_dir() {
        let _ = KEPT_ROOT.set(root.to_path_buf());
    }
}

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
/// Any I/O error creating the parent, writing the temp or renaming it; the temp is removed first, except on
/// Windows for a target another program still holds open after a short retry (see [`replace`]).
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

/// `mkdir -p` with `mode` on every folder it creates (`DirBuilder::mode`, under the umask). Windows: a plain
/// `mkdir -p`, `mode` unused: the folders inherit the access list of the folder they are made in, the user's
/// private profile (the Windows privacy rule above), and no access list is ever changed. Inside the kept
/// state folder ([`keep_state_root`]) only the folders below it are made, never the folder itself.
///
/// # Errors
///
/// The `mkdir` error: `NotFound` for a path inside a kept state folder that is gone.
pub fn create_dir_all_mode(path: &Path, mode: u32) -> io::Result<()> {
    create_dir_all_kept(path, mode, KEPT_ROOT.get().map(PathBuf::as_path))
}

/// [`create_dir_all_mode`] with the kept root passed in. Below `kept`, one `mkdir` per missing folder, from the
/// top down: the first fails with `NotFound` when `kept` itself is gone, in the same system call that would
/// have made the folder, so no check-then-create window lets the root come back.
fn create_dir_all_kept(path: &Path, mode: u32, kept: Option<&Path>) -> io::Result<()> {
    if let Some(root) = kept
        && let Ok(below) = path.strip_prefix(root)
    {
        let mut at = root.to_path_buf();
        for part in below.components() {
            at.push(part);
            // As std's `create_dir_all`: any error over a folder that is there is fine (Windows answers
            // access denied, not `AlreadyExists`, for some existing folders).
            match create_dir_mode(&at, mode) {
                Err(e) if !at.is_dir() => return Err(e),
                _ => {}
            }
        }
        return Ok(());
    }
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
        let _ = mode;
        fs::DirBuilder::new().recursive(true).create(path)
    }
}

/// `mkdir` of ONE new folder with `mode` (it must not exist yet: `AlreadyExists` otherwise). Windows: `mode`
/// unused, as in [`create_dir_all_mode`].
///
/// # Errors
///
/// The `mkdir` error.
pub fn create_dir_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(mode).create(path)
    }
    #[cfg(windows)]
    {
        let _ = mode;
        fs::DirBuilder::new().create(path)
    }
}

/// The mode a file created through `options` gets (`OpenOptionsExt::mode`, under the umask). Windows: no
/// file mode; the file inherits its folder's access list (the Windows privacy rule above).
///
/// # Errors
///
/// None today; a `Result` so a platform that cannot honour the mode can say so.
pub fn new_file_mode(options: &mut OpenOptions, mode: u32) -> io::Result<&mut OpenOptions> {
    #[cfg(unix)]
    {
        Ok(options.mode(mode))
    }
    #[cfg(windows)]
    {
        let _ = mode;
        Ok(options)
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
    if let Err(e) = result {
        // A unique name would otherwise be left behind forever.
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    replace(&tmp, path)
}

/// The rename that makes the write visible; on failure the temp is removed.
#[cfg(unix)]
fn replace(tmp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })
}

/// The pauses between the tries of a Windows replace: five tries over 250 ms.
#[cfg(windows)]
const REPLACE_PAUSES: [std::time::Duration; 4] = [
    std::time::Duration::from_millis(20),
    std::time::Duration::from_millis(40),
    std::time::Duration::from_millis(80),
    std::time::Duration::from_millis(110),
];

/// [`replace`] on Windows, where the rename (`MoveFileExW` with `REPLACE_EXISTING`) fails while ANOTHER program
/// has the target open without `FILE_SHARE_DELETE` (an antivirus scan, the search indexer, an editor; std and
/// so this engine always share it). That passes in milliseconds, so a sharing, lock or access error is tried
/// again, five times over 250 ms in all (bounded: a hook must never hang, and the helper's one thread does
/// this work). Still in use after that: one `atomic-write` trace line and the error to the caller, so the
/// write is never lost in silence; the temp, which holds the bytes, is left for the sweep (every reader skips
/// `.tmp`). Any other error removes the temp, as on Unix.
#[cfg(windows)]
fn replace(tmp: &Path, path: &Path) -> io::Result<()> {
    let mut pauses = REPLACE_PAUSES.iter();
    loop {
        match fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if is_in_use(&e) => {
                let Some(pause) = pauses.next() else {
                    trace_replace_gave_up(path, &e);
                    return Err(e);
                };
                std::thread::sleep(*pause);
            }
            Err(e) => {
                let _ = fs::remove_file(tmp);
                return Err(e);
            }
        }
    }
}

/// `ACCESS_DENIED`, `SHARING_VIOLATION` or `LOCK_VIOLATION`: what a rename over a file another program holds
/// open fails with (`ACCESS_DENIED` when that program opened it for deletion or mapped it). Win32 codes:
/// meaningful only on Windows (elsewhere 5 and 32 are errnos), so callers off Windows never ask.
pub(crate) fn is_in_use(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// The first pause of [`retry_while_in_use`], doubled after each try: 10 + 20 + … + 1280 ms, ~2.5 s in all, as
/// `bin/nomo-ai.mjs`'s `renameRetried`.
const IN_USE_FIRST_PAUSE: std::time::Duration = std::time::Duration::from_millis(10);
const IN_USE_PAUSES: u32 = 8;

/// `op` (a rename or a delete in the install folder), tried again while Windows says the file is in use
/// ([`is_in_use`]): a scanner (Defender) holds a freshly written `.exe` open for a moment, and an Explorer window
/// can hold the folder. Off Windows `op` runs once. Blocks this thread, so only one-shot CLI paths call it
/// (setup's install and uninstall), never a hook or the helper.
///
/// # Errors
///
/// `op`'s last error.
// ponytail: a blocking poll with backoff, bounded at ~2.5 s: nothing tells us when a scanner lets go.
pub fn retry_while_in_use<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retried(IN_USE_FIRST_PAUSE, |e| cfg!(windows) && is_in_use(e), op)
}

/// `SHARING_VIOLATION` or `LOCK_VIOLATION` only: another program holds the file. Unlike [`is_in_use`], never
/// `ACCESS_DENIED`, which on a write (a copy) is usually an antivirus refusing it, not a hold.
pub(crate) fn is_shared(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 33))
}

/// [`retry_while_in_use`] for a write: tried again only while the file is held ([`is_shared`]). A write the
/// antivirus refused is not repeated, as each try is another notification and adds to its behaviour score.
///
/// # Errors
///
/// `op`'s last error.
pub fn retry_while_shared<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retried(IN_USE_FIRST_PAUSE, |e| cfg!(windows) && is_shared(e), op)
}

/// [`retry_while_in_use`]'s loop: `op`, then up to [`IN_USE_PAUSES`] more tries while `again` says so, the pause
/// doubling from `first`.
fn retried<T>(
    first: std::time::Duration,
    again: impl Fn(&io::Error) -> bool,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut pause = first;
    for _ in 0..IN_USE_PAUSES {
        match op() {
            Err(e) if again(&e) => std::thread::sleep(pause),
            done => return done,
        }
        pause = pause.saturating_mul(2);
    }
    op()
}

/// `{event:"atomic-write",result:"busy",file,code,tries}` in this process's state folder trace, as the panic
/// hook writes it (the state folder from the process environment). Only the file's NAME: a trace never
/// carries the home folder (review N2).
#[cfg(windows)]
fn trace_replace_gave_up(path: &Path, e: &io::Error) {
    #[derive(serde::Serialize)]
    struct ReplaceBusy<'a> {
        event: &'static str,
        result: &'static str,
        file: &'a str,
        code: Option<&'static str>,
        tries: usize,
    }
    let env = crate::base::paths::process_env;
    let paths = crate::base::paths::StatePaths::from_env(&env);
    let now = crate::base::seams::Seams::from_env(&env).clock.now();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    crate::base::trace::TraceFile::new(paths.session_trace()).write(
        now,
        &ReplaceBusy {
            event: "atomic-write",
            result: "busy",
            file: &name,
            code: win32_error_name(e),
            tries: REPLACE_PAUSES.len() + 1,
        },
    );
}

/// The name of the Win32 error behind `e` (`ERROR_SHARING_VIOLATION` reads `SHARING_VIOLATION`), for a trace
/// line: on Windows `raw_os_error` is a Win32 code, not an errno. `None` for a code not listed here.
#[cfg(windows)]
pub fn win32_error_name(e: &io::Error) -> Option<&'static str> {
    Some(match e.raw_os_error()? {
        1 => "INVALID_FUNCTION",
        2 => "FILE_NOT_FOUND",
        3 => "PATH_NOT_FOUND",
        5 => "ACCESS_DENIED",
        17 => "NOT_SAME_DEVICE",
        19 => "WRITE_PROTECT",
        32 => "SHARING_VIOLATION",
        33 => "LOCK_VIOLATION",
        50 => "NOT_SUPPORTED",
        80 => "FILE_EXISTS",
        112 => "DISK_FULL",
        183 => "ALREADY_EXISTS",
        1142 => "TOO_MANY_LINKS",
        _ => return None,
    })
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
/// Windows: a link or junction is refused the same way (opened as itself, `FILE_FLAG_OPEN_REPARSE_POINT`, then
/// refused as a reparse point) and there are no FIFOs at file paths. A STATE file has no owner check there:
/// it is private by the Windows privacy rule above (inside the profile, no reparse point on the way).
#[cfg(unix)]
fn open_regular(path: &Path, links: Links) -> io::Result<File> {
    let owner = (links == Links::Refuse).then(|| rustix::process::geteuid().as_raw());
    open_regular_owned(path, links, owner)
}

#[cfg(windows)]
fn open_regular(path: &Path, links: Links) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    if links == Links::Refuse {
        refuse_links(&mut options);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || links == Links::Refuse && is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Whether `meta`, from an lstat (`symlink_metadata`) or a no-follow open, is a link: a symbolic link, and on
/// Windows any reparse point, above all a junction (a folder link any user can make without admin rights).
/// Everything the engine refuses to walk through where macOS and Linux refuse a symbolic link.
pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        meta.file_type().is_symlink()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

/// Open the file or folder at `path` ITSELF, a link or junction included, with only the right to read its
/// attributes: for a look at what it is and which file it is ([`file_key`]), never at its bytes.
#[cfg(windows)]
fn open_itself(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// (volume serial number, file index) of an open file or folder: which file it is, the Windows `(st_dev,
/// st_ino)`. A file replaced by an atomic write gets a new index.
#[cfg(windows)]
fn file_key(file: &File) -> io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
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

/// [`open_own_append`] on Windows: created if missing, never through a link or junction (opened as itself and
/// refused), and only a regular file. No owner check and so no NOM-266 replacement: a file an elevated run
/// made in the profile still inherits the profile's access list, so it never locks the user out.
#[cfg(windows)]
pub fn open_own_append(path: &Path) -> Option<File> {
    let file = refuse_links(OpenOptions::new().append(true).create(true))
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && !is_link(&meta)).then_some(file)
}

/// Empty `file`, which [`open_own_append`] opened at `path`: the append handle truncates it.
///
/// # Errors
///
/// When the file cannot be truncated (Windows: also when `path` now names another file).
#[cfg(unix)]
pub fn empty_appended(file: &File, _path: &Path) -> io::Result<()> {
    file.set_len(0)
}

/// [`empty_appended`] on Windows: an append handle has no `FILE_WRITE_DATA`, so it may not set the end of
/// the file. A second handle on `path` (opened as itself, never through a link) empties it, and only when
/// it is the very file `file` is; a file swapped in between is left alone. Lines then appended through
/// `file` land at the new end, offset 0.
///
/// # Errors
///
/// When `path` cannot be opened for writing, names another file now, or cannot be truncated.
#[cfg(windows)]
pub fn empty_appended(file: &File, path: &Path) -> io::Result<()> {
    let writer = refuse_links(OpenOptions::new().write(true)).open(path)?;
    if file_key(&writer)? != file_key(file)? {
        return Err(io::Error::other("the file at the path was replaced"));
    }
    writer.set_len(0)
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

/// Everything from byte `start` to the end of a file (from 0 when the file is now shorter), UTF-8 decoded
/// with replacement characters; `None`, unread, when more than `max_bytes` follow `start`. For "what was
/// appended since": a row that began after `start` is read whole, however long, within the cap.
///
/// # Errors
///
/// The I/O error when the file cannot be opened, measured or read.
pub fn read_from(path: &Path, start: u64, max_bytes: usize) -> io::Result<Option<String>> {
    let mut file = open_regular(path, Links::Follow)?;
    let size = file.metadata()?.len();
    let start = if start > size { 0 } else { start };
    let want = size - start;
    if want > u64::try_from(max_bytes).unwrap_or(u64::MAX) {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    file.take(want).read_to_end(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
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
///
/// Windows: the volume serial number and file index stand for (device, inode), and both times are the last
/// write time (the handle information has no change time). An atomic write is still a new file index; only
/// an in-place write of the same size whose time is then set back by hand would go unseen, and in the
/// private state folder only the user can do that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileIdentity {
    /// The identity of an open file.
    #[cfg(unix)]
    fn of_file(file: &File) -> io::Result<Self> {
        Ok(Self::of(&file.metadata()?))
    }

    #[cfg(windows)]
    fn of_file(file: &File) -> io::Result<Self> {
        let info = winapi_util::file::information(file)?;
        let written = info.last_write_time().map_or((0, 0), filetime_to_unix);
        Ok(Self {
            dev: info.volume_serial_number(),
            ino: info.file_index(),
            size: info.file_size(),
            mtime: written,
            ctime: written,
        })
    }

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

    /// [`FileIdentity::at`] on Windows: the file opened as itself (a link or junction is not followed and is no
    /// regular file), attributes only.
    #[cfg(windows)]
    pub fn at(path: &Path) -> Option<Self> {
        let file = open_itself(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || is_link(&meta) {
            return None;
        }
        Self::of_file(&file).ok()
    }
}

/// A Windows `FILETIME` (100 ns ticks since 1601) as (seconds, nanoseconds) since the Unix epoch.
#[cfg(windows)]
fn filetime_to_unix(ticks: u64) -> (i64, i64) {
    const TICKS_PER_SEC: u64 = 10_000_000;
    const SECS_1601_TO_1970: i64 = 11_644_473_600;
    // Both quotients fit an i64 by far (u64::MAX / 10^7 < 2^41).
    let secs = i64::try_from(ticks / TICKS_PER_SEC).unwrap_or(i64::MAX);
    let nanos = i64::try_from(ticks % TICKS_PER_SEC * 100).unwrap_or(0);
    (secs.saturating_sub(SECS_1601_TO_1970), nanos)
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
    let before = FileIdentity::of_file(&file)?;
    let text = read_text(&file, before.size, limit)?;
    let after = FileIdentity::of_file(&file)?;
    Ok((text, (before == after).then_some(before)))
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
    /// Windows: a state folder outside the user's profile folder, whose access list is what keeps it private
    /// there (the Windows privacy rule; `NOMO_CC_DIR` set elsewhere, or spelled with a `.` or `..` name).
    #[cfg(windows)]
    OutsideProfile,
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
            DirProblem::OutsideProfile => "outside-profile",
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

/// [`state_file_problem`] on Windows: a link, junction or other reparse point, or a non-file, as the reads
/// refuse them. No owner check there (the Windows privacy rule above).
#[cfg(windows)]
pub fn state_file_problem(path: &Path) -> Option<FileProblem> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_link(&meta) {
        Some(FileProblem::Link)
    } else if !meta.is_file() {
        Some(FileProblem::NotRegular)
    } else {
        None
    }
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

/// [`secure_own_dir`] on Windows: a REAL folder, never a symbolic link, junction or other reparse point. No
/// uid and no mode there: the folder is private because it lies inside the user's profile folder, which the
/// state-folder guard checks first ([`profile_problem`]), and nothing is ever tightened.
///
/// # Errors
///
/// The [`DirProblem`] that makes the folder unusable.
#[cfg(windows)]
pub fn secure_own_dir(path: &Path, _uid: u32) -> Result<DirCheck, DirProblem> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(DirCheck::Absent),
        Err(_) => return Err(DirProblem::Unreadable),
    };
    if is_link(&meta) {
        Err(DirProblem::Link)
    } else if !meta.is_dir() {
        Err(DirProblem::NotDir)
    } else {
        Ok(DirCheck::Private)
    }
}

/// THE WINDOWS PRIVACY CHECK of the state root (the counterpart of the uid check, see the rule at the top):
/// `root` must lie inside `profile`, the user's profile folder, and no folder from `root` up to the profile
/// may be a reparse point (a junction there would put the folder outside the profile's access list while its
/// name stays inside). `None` when it passes. Folders that do not exist yet pass: whoever needs them creates
/// them inside, inheriting the profile's access list.
///
/// The profile is recognised by WHICH folder it is (volume serial and file index), never by spelling, so an
/// 8.3 short name (`C:\Users\RUNNER~1`) or another letter case reads as the same folder. Each folder is
/// opened as itself, so a junction is seen, never followed.
///
/// The walk is lexical, so a root with a `.` or `..` name in it ([`dot_segment`]) is refused before it:
/// `C:\Users\me\..\Public\cc` names the profile on the way up yet opens a folder outside it (NOM-359). So
/// is a root spelled with another kind of prefix than the profile (`\\?\` verbatim, `\\server\share` UNC,
/// `\\.\` device, a drive letter): only the profile's own spelling is ever expected there.
#[cfg(windows)]
pub fn profile_problem(root: &Path, profile: &Path) -> Option<DirProblem> {
    if dot_segment(root) || prefix_kind(root) != prefix_kind(profile) {
        return Some(DirProblem::OutsideProfile);
    }
    let Ok(profile) = open_itself(profile).and_then(|f| file_key(&f)) else {
        return Some(DirProblem::OutsideProfile);
    };
    for dir in root.ancestors().filter(|d| !d.as_os_str().is_empty()) {
        let file = match open_itself(dir) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Some(DirProblem::Unreadable),
        };
        if file_key(&file).is_ok_and(|key| key == profile) {
            return None;
        }
        let Ok(meta) = file.metadata() else {
            return Some(DirProblem::Unreadable);
        };
        if is_link(&meta) {
            return Some(DirProblem::Link);
        }
        if !meta.is_dir() {
            return Some(DirProblem::NotDir);
        }
    }
    Some(DirProblem::OutsideProfile)
}

/// Which kind of Windows prefix `path` starts with (drive letter, UNC, verbatim, device), `None` for none.
#[cfg(windows)]
fn prefix_kind(path: &Path) -> Option<std::mem::Discriminant<std::path::Prefix<'_>>> {
    match path.components().next() {
        Some(std::path::Component::Prefix(prefix)) => Some(std::mem::discriminant(&prefix.kind())),
        _ => None,
    }
}

/// Whether `path` has a `.` or `..` name, or any name made only of dots and spaces: Windows trims trailing
/// dots and spaces from names, so rather than copy its exact rules every such name is refused. Read from the
/// raw text, because `Path::components` drops an inner `.`. Pure text, so the unit test runs on every OS.
#[cfg(any(windows, test))]
fn dot_segment(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .split(|&b| b == b'\\' || b == b'/')
        .any(|name| !name.is_empty() && name.iter().all(|&b| b == b'.' || b == b' '))
}

/// The (volume serial number, file index) of the real folder at `path` now, `None` when it is missing, a link
/// or junction, or not a folder: a folder re-made or swapped under the same name has another one.
#[cfg(windows)]
pub fn dir_id(path: &Path) -> Option<(u64, u64)> {
    let dir = open_itself(path).ok()?;
    let meta = dir.metadata().ok()?;
    if !meta.is_dir() || is_link(&meta) {
        return None;
    }
    file_key(&dir).ok()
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

/// `path`'s metadata (after links) and its inode number (`st_ino`, Node's `stat.ino`): the activity cursor
/// tells a replaced file from an appended one by it.
///
/// Windows: std has no stable file index (`windows_by_handle`), so `path` is opened once (read-attributes
/// only, sharing everything, so no writer is ever blocked) and both come from that handle. The whole 64-bit
/// index, sequence number included (the cursor keeps it exactly, NOM-353): the same number Node's
/// `statSync(path, { bigint: true }).ino` gives.
///
/// # Errors
///
/// The stat's, or on Windows the open's or the query's (the file went away).
pub fn metadata_and_inode(path: &Path) -> io::Result<(fs::Metadata, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = fs::metadata(path)?;
        let ino = meta.ino();
        Ok((meta, ino))
    }
    #[cfg(windows)]
    {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .open(path)?;
        Ok((file.metadata()?, file_key(&file)?.1))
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

    /// `mklink /J link target`: a junction, the folder link any Windows user can make without admin rights (std
    /// has no call for one). Through `cmd.exe` by its full path (`ComSpec`).
    #[cfg(windows)]
    pub fn junction(link: &Path, target: &Path) {
        let cmd = crate::base::paths::process_env("ComSpec")
            .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".to_owned());
        let out = std::process::Command::new(cmd)
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mklink /J: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

// Every OS: pure text.
#[cfg(test)]
mod text_tests {
    use super::*;

    /// The install folder's renames and deletes are tried again only while the file is in use (a scanner
    /// holding a fresh `.exe`), a bounded number of times; any other error, or success, ends it at once.
    #[test]
    fn an_in_use_file_is_tried_again_a_bounded_number_of_times() {
        let in_use = || io::Error::from_raw_os_error(32);
        let mut tries = 0;
        let got = retried(std::time::Duration::ZERO, is_in_use, || {
            tries += 1;
            if tries < 3 { Err(in_use()) } else { Ok(tries) }
        });
        assert_eq!(got.ok(), Some(3), "released on the third try");

        let mut tries = 0;
        let got: io::Result<()> = retried(std::time::Duration::ZERO, is_in_use, || {
            tries += 1;
            Err(in_use())
        });
        assert_eq!(got.map_err(|e| e.raw_os_error()), Err(Some(32)));
        assert_eq!(tries, IN_USE_PAUSES + 1, "bounded");

        let mut tries = 0;
        let got: io::Result<()> = retried(std::time::Duration::ZERO, is_in_use, || {
            tries += 1;
            Err(io::ErrorKind::NotFound.into())
        });
        assert!(got.is_err());
        assert_eq!(tries, 1, "another error is never retried");
        assert!(is_in_use(&io::Error::from_raw_os_error(5)));
        assert!(!is_in_use(&io::Error::from_raw_os_error(2)));
        assert!(is_shared(&io::Error::from_raw_os_error(32)));
        assert!(is_shared(&io::Error::from_raw_os_error(33)));
        assert!(
            !is_shared(&io::Error::from_raw_os_error(5)),
            "a refused write is not a hold"
        );
    }

    /// A copy the antivirus refused (`ACCESS_DENIED`) is tried once, on every platform.
    #[test]
    fn a_refused_write_is_not_tried_again() {
        let mut tries = 0;
        let got: io::Result<()> = retry_while_shared(|| {
            tries += 1;
            Err(io::Error::from_raw_os_error(5))
        });
        assert!(got.is_err());
        assert_eq!(tries, 1);
    }

    /// Off Windows nothing is in use in the Win32 sense: one try, whatever the code. On Windows the same code
    /// is tried again (`an_in_use_file_is_tried_again_a_bounded_number_of_times` pins the loop).
    #[cfg(not(windows))]
    #[test]
    fn off_windows_an_op_runs_once() {
        let mut tries = 0;
        let got: io::Result<()> = retry_while_in_use(|| {
            tries += 1;
            Err(io::Error::from_raw_os_error(32))
        });
        assert!(got.is_err());
        assert_eq!(tries, 1);
    }

    /// On Windows a sharing violation is tried again (here released on the second try).
    #[cfg(windows)]
    #[test]
    fn on_windows_a_sharing_violation_is_tried_again() {
        let mut tries = 0;
        let got = retry_while_in_use(|| {
            tries += 1;
            if tries < 2 {
                Err(io::Error::from_raw_os_error(32))
            } else {
                Ok(())
            }
        });
        assert!(got.is_ok());
        assert_eq!(tries, 2);
    }

    /// The Windows state-root walk is lexical, so a `.`/`..` name (or one Windows trims to it) must never
    /// reach it (NOM-359).
    #[test]
    fn dot_names_are_seen_wherever_they_sit() {
        for bad in [
            r"C:\Users\me\..\Public\cc",
            r"C:\Users\me\.\cc",
            r"C:\Users\me\.. \Public",
            r"C:\Users\me\...\cc",
            r"C:\Users\me\cc\..",
            "C:/Users/me/../Public/cc",
            r"\\.\C:\Users\me\cc",
        ] {
            assert!(dot_segment(Path::new(bad)), "{bad}");
        }
        for good in [
            r"C:\Users\me\.config\cc-status",
            r"C:\Users\me\cc.",
            r"C:\Users\me\..cc\x",
            r"\\?\C:\Users\me\cc",
            r"C:\Users\me\cc\",
        ] {
            assert!(!dot_segment(Path::new(good)), "{good}");
        }
    }
}

// The kept state folder (BS-NEW-128) on every platform: engine-windows runs it too.
#[cfg(test)]
mod kept_tests {
    use super::testdir::TestDir;
    use super::*;

    #[test]
    fn a_kept_state_folder_is_never_made_again_only_the_folders_below_it() -> io::Result<()> {
        let dir = TestDir::new("fsx-kept");
        let root = dir.path().join("cc-status");
        fs::create_dir(&root)?;
        let make = |p: &Path| create_dir_all_kept(p, 0o700, Some(&root));
        // While it is there, a missing folder below it is made owner-only, as `mkdir -p` would.
        atomic_write_creating_parent(&root.join("outbox/a/f"), b"1", None, make)?;
        assert!(root.join("outbox/a").is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(root.join("outbox/a"))?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        // A folder below it that is already there is fine, as for `mkdir -p`.
        create_dir_all_kept(&root.join("outbox/a"), 0o700, Some(&root))?;
        // Removed under us (BS-NEW-128): the write fails and the folder stays gone, however deep the path.
        fs::remove_dir_all(&root)?;
        for target in ["usage-state.json", "sessions/s.json"] {
            let err = atomic_write_creating_parent(&root.join(target), b"1", None, make);
            assert_eq!(err.map_err(|e| e.kind()), Err(io::ErrorKind::NotFound));
            assert!(!root.exists(), "{target}");
        }
        // A path outside the kept folder is still `mkdir -p`.
        create_dir_all_kept(&dir.path().join("x/y"), 0o700, Some(&root))?;
        assert!(dir.path().join("x/y").is_dir());
        Ok(())
    }
}

// Unix only: every case here is about modes, symbolic links, FIFOs and owners. Windows has its own below.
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

/// Windows (NOM-326): the privacy rule, junctions refused wherever Unix refuses a symbolic link (made for real,
/// `mklink /J`), file identity, and a replace against another process holding the target open.
#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::testdir::{TestDir, junction};
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};

    /// Shares reading only: neither writing nor deleting, so a rename over the file fails while it is open.
    const FILE_SHARE_READ: u32 = 1;

    fn rerun(test: &str, env: (&str, &Path)) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(env.0, env.1);
        cmd
    }

    #[test]
    fn junctions_are_refused_like_links() -> io::Result<()> {
        let dir = TestDir::new("fsx-junction");
        let real = dir.path().join("real");
        fs::create_dir(&real)?;
        let config = real.join("config.json");
        fs::write(&config, b"{}")?;
        let link = dir.path().join("j");
        junction(&link, &real);
        assert_eq!(secure_own_dir(&link, 0), Err(DirProblem::Link));
        assert_eq!(secure_own_dir(&real, 0), Ok(DirCheck::Private));
        assert_eq!(secure_own_dir(&config, 0), Err(DirProblem::NotDir));
        assert_eq!(
            secure_own_dir(&dir.path().join("absent"), 0),
            Ok(DirCheck::Absent)
        );
        assert_eq!(state_file_problem(&link), Some(FileProblem::Link));
        assert_eq!(state_file_problem(&config), None);
        assert_eq!(state_file_problem(&real), Some(FileProblem::NotRegular));
        assert_eq!(dir_id(&link), None, "a junction has no folder id");
        assert_eq!(dir_id(&config), None);
        assert!(dir_id(&real).is_some() && dir_id(&real) != dir_id(dir.path()));
        assert_eq!(dir_id(&real), dir_id(&real));
        assert_eq!(
            read_limited(&config, 100).map_err(|e| io::Error::other(e.to_string()))?,
            "{}"
        );
        assert!(read_limited(&link, 100).is_err());
        // A symbolic link needs a privilege the account may lack; where it can be made, it is refused too.
        let file_link = dir.path().join("config-link.json");
        if std::os::windows::fs::symlink_file(&config, &file_link).is_ok() {
            assert!(read_limited(&file_link, 100).is_err(), "never followed");
            assert_eq!(
                read_limited_following(&file_link, 100)
                    .map_err(|e| io::Error::other(e.to_string()))?,
                "{}"
            );
            assert_eq!(state_file_problem(&file_link), Some(FileProblem::Link));
            assert_eq!(FileIdentity::at(&file_link), None);
            assert!(open_own_append(&file_link).is_none());
            assert_eq!(fs::read(&config)?, b"{}", "nothing written through it");
        }
        Ok(())
    }

    #[test]
    fn the_state_root_must_be_inside_the_profile_with_no_junction_on_the_way() -> io::Result<()> {
        let dir = TestDir::new("fsx-profile");
        let profile = dir.path().join("me");
        let other = dir.path().join("other");
        fs::create_dir(&profile)?;
        fs::create_dir(&other)?;
        let root = profile.join(".config").join("cc-status");
        assert_eq!(profile_problem(&root, &profile), None, "not made yet");
        fs::create_dir_all(&root)?;
        assert_eq!(profile_problem(&root, &profile), None);
        assert_eq!(profile_problem(&profile, &profile), None);
        assert_eq!(
            profile_problem(&other.join("cc-status"), &profile),
            Some(DirProblem::OutsideProfile)
        );
        // The walk up passes the profile, the open lands in `other` (NOM-359).
        assert_eq!(
            profile_problem(
                &profile.join("..").join("other").join("cc-status"),
                &profile
            ),
            Some(DirProblem::OutsideProfile)
        );
        assert_eq!(
            profile_problem(&profile.join(".").join("cc-status"), &profile),
            Some(DirProblem::OutsideProfile)
        );
        // The same folder spelled with another kind of prefix than the profile's: refused (NOM-359).
        let verbatim = PathBuf::from(format!(r"\\?\{}", root.display()));
        assert!(
            fs::metadata(&verbatim).is_ok(),
            "the verbatim spelling names the folder"
        );
        assert_eq!(
            profile_problem(&verbatim, &profile),
            Some(DirProblem::OutsideProfile)
        );
        // Inside by name, outside in fact: refused at the junction.
        junction(&profile.join("away"), &other);
        assert_eq!(
            profile_problem(&profile.join("away").join("cc-status"), &profile),
            Some(DirProblem::Link)
        );
        fs::write(profile.join("file"), b"")?;
        assert_eq!(
            profile_problem(&profile.join("file").join("cc"), &profile),
            Some(DirProblem::NotDir)
        );
        // The real profile is known by which folder it is, not by spelling: the temp folder (on CI spelled
        // with an 8.3 short name) lies inside it, so the tests' own state folders pass the guard.
        let home = std::env::home_dir().unwrap();
        assert_eq!(profile_problem(dir.path(), &home), None);
        assert!(
            crate::base::paths::StatePaths::at(dir.path())
                .guard(0)
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn atomic_writes_identity_and_appends() -> io::Result<()> {
        let dir = TestDir::new("fsx-win-write");
        let target = dir.path().join("a").join("b").join("record.json");
        atomic_write(&target, b"{\"x\":1}", Some(MODE_OWNER_ONLY))?;
        let first = FileIdentity::at(&target).unwrap();
        let (text, read) =
            read_limited_identified(&target, 100).map_err(|e| io::Error::other(e.to_string()))?;
        assert_eq!((text.as_str(), read), ("{\"x\":1}", Some(first)));
        let folder = dir_id(&dir.path().join("a").join("b"));
        atomic_write(&target, b"{}", Some(MODE_OWNER_ONLY))?;
        assert_eq!(fs::read(&target)?, b"{}");
        assert_ne!(FileIdentity::at(&target), Some(first), "a new file");
        assert_eq!(dir_id(&dir.path().join("a").join("b")), folder);
        assert_eq!(fs::read_dir(dir.path().join("a").join("b"))?.count(), 1);
        let log = dir.path().join("trace.log");
        open_own_append(&log).unwrap().write_all(b"a\n")?;
        open_own_append(&log).unwrap().write_all(b"b\n")?;
        assert_eq!(fs::read(&log)?, b"a\nb\n");
        assert!(open_own_append(dir.path()).is_none(), "a folder");
        Ok(())
    }

    const HOLD: &str = "NOMO_TEST_HOLD_OPEN";
    const HELD: &str = "nomo-test-held-open";

    /// Another program (an antivirus scan, an indexer) holds the target open without delete sharing for a
    /// moment: the replace waits it out and the write lands.
    #[test]
    fn a_replace_waits_out_another_process_holding_the_file() -> io::Result<()> {
        if let Some(target) = crate::base::paths::process_env(HOLD) {
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(target)?;
            let mut out = io::stdout();
            out.write_all(format!("\n{HELD}\n").as_bytes())?;
            out.flush()?;
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(file);
            return Ok(());
        }
        let dir = TestDir::new("fsx-win-hold");
        let target = dir.path().join("record.json");
        fs::write(&target, b"old")?;
        let mut holder = rerun(
            "base::fsx::windows_tests::a_replace_waits_out_another_process_holding_the_file",
            (HOLD, &target),
        )
        .stdout(Stdio::piped())
        .spawn()?;
        let mut lines = BufReader::new(holder.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.is_ok_and(|l| l == HELD)));
        atomic_write(&target, b"new", Some(MODE_OWNER_ONLY))?;
        assert_eq!(fs::read(&target)?, b"new");
        assert!(holder.wait()?.success());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1, "no temp left");
        Ok(())
    }

    const WRITE: &str = "NOMO_TEST_REPLACE_BUSY";

    /// Held for good: the replace gives up after its bounded retry, says so in the trace and to the caller,
    /// keeps the old file whole and leaves the temp (with the new bytes) for the sweep. The writer is the
    /// other process here, so its state folder (`NOMO_CC_DIR`, where the trace goes) can be set.
    #[test]
    fn a_replace_that_stays_busy_gives_up_traced_and_keeps_the_temp() -> io::Result<()> {
        if let Some(target) = crate::base::paths::process_env(WRITE) {
            let started = std::time::Instant::now();
            let result = atomic_write(Path::new(&target), b"new", Some(MODE_OWNER_ONLY));
            let took = started.elapsed();
            assert!(
                result
                    .as_ref()
                    .is_err_and(|e| matches!(e.raw_os_error(), Some(5 | 32))),
                "{result:?}"
            );
            assert!(took >= std::time::Duration::from_millis(250), "{took:?}");
            assert!(took < std::time::Duration::from_secs(3), "{took:?}");
            return Ok(());
        }
        let dir = TestDir::new("fsx-win-busy");
        let state = dir.path().join("state");
        fs::create_dir(&state)?;
        let target = dir.path().join("record.json");
        fs::write(&target, b"old")?;
        let held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&target)?;
        let out = rerun(
            "base::fsx::windows_tests::a_replace_that_stays_busy_gives_up_traced_and_keeps_the_temp",
            (WRITE, &target),
        )
        .env("NOMO_CC_DIR", &state)
        .output()?;
        drop(held);
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read(&target)?, b"old", "the old file is whole");
        let temps: Vec<PathBuf> = fs::read_dir(dir.path())?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "tmp"))
            .collect();
        assert_eq!(temps.len(), 1, "{temps:?}");
        assert_eq!(fs::read(&temps[0])?, b"new", "the bytes are kept");
        let trace = fs::read_to_string(state.join("session-trace.log"))?;
        assert!(
            trace.contains(r#""event":"atomic-write","result":"busy","file":"record.json""#),
            "{trace}"
        );
        assert!(
            trace.contains(r#""code":"SHARING_VIOLATION""#)
                || trace.contains(r#""code":"ACCESS_DENIED""#),
            "{trace}"
        );
        assert!(trace.contains(r#""tries":5"#), "{trace}");
        Ok(())
    }

    #[test]
    fn win32_errors_have_names() {
        let named = |code| win32_error_name(&io::Error::from_raw_os_error(code));
        assert_eq!(named(32), Some("SHARING_VIOLATION"));
        assert_eq!(named(5), Some("ACCESS_DENIED"));
        assert_eq!(named(2), Some("FILE_NOT_FOUND"));
        assert_eq!(named(3), Some("PATH_NOT_FOUND"));
        assert_eq!(named(112), Some("DISK_FULL"));
        assert_eq!(named(33), Some("LOCK_VIOLATION"));
        assert_eq!(named(183), Some("ALREADY_EXISTS"));
        assert_eq!(named(9999), None);
        assert_eq!(win32_error_name(&io::Error::other("x")), None);
    }
}
