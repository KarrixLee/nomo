//! Per-session send locks: one courier per session, across processes (`core/session-lock.ts`).
//!
//! An idle-exiting helper hands its pidfile back and then drains the outbox; a hook can spawn the
//! successor meanwhile, so for a moment two couriers (two processes, each with its own in-flight set)
//! read the same folder. A courier sends a frame of a session only while it holds that session's lock:
//!   - `<lockDir>/<sha1(sessionId) hex, first 24>.lock`, text `<pid> <token>` (the token tells two
//!     couriers of one process apart);
//!   - created complete in one step: a written temp file hard-linked into place (EEXIST when held);
//!   - refreshed at every send start, through the handle its token was read from;
//!   - taken over when its owner is dead or it went [`LOCK_STALE_MS`] without a refresh ([`break_lock`]);
//!   - deleted by its owner, or by [`SessionLocks::survey`] once a crash has left it behind.
//!
//! When no lock can be made at all, the courier sends unlocked: a lone courier is the normal case.
//!
//! Every call here is synchronous file work on the helper's one thread, so an acquire and a release of
//! the same session can never interleave: TypeScript needed a per-session promise queue for that
//! (`oneAtATime`, TR-57); here it holds by construction.

use crate::base::fsx;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use sha1::{Digest as _, Sha1};

use crate::base::clock::UnixMillis;
use crate::base::jsstr::{is_js_whitespace, js_exact_integer, js_to_number, js_trim};
use crate::base::procs::{self, Pid};
use crate::base::trace::TraceFile;
use crate::crypto::hex;

/// A lock not refreshed for this long belongs to a wedged courier and may be taken over.
pub const LOCK_STALE_MS: u64 = 30_000;
/// This module's own temp and broken files older than this are a crash's leftovers.
pub const LEFTOVER_MAX_MS: u64 = 60_000;
/// `<pid> <token>` is ~30 bytes; a bigger file is not a lock of ours.
const LOCK_MAX_BYTES: u64 = 256;
/// The lock folder's mode.
const LOCK_DIR_MODE: u32 = 0o700;

/// The lock's file name for one session (a hash: session ids are not all file-name safe). Frozen: a
/// TypeScript courier and this one must find each other's locks during a mixed-version hand-over.
pub fn session_lock_name(session_id: &str) -> String {
    let digest = Sha1::digest(session_id.as_bytes());
    let mut name = hex(&digest);
    name.truncate(24);
    name.push_str(".lock");
    name
}

/// `^[0-9a-f]{24}\.lock$`.
fn is_lock_name(name: &str) -> bool {
    name.strip_suffix(".lock").is_some_and(is_hash)
}

fn is_hash(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(is_lower_hex)
}

const fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// The only other names this module ever leaves behind: acquire's temp file `<lock>.<pid>.<token>.tmp`
/// and [`break_lock`]'s `<lock>.<pid>.<token>.<n>.broken`, when a crash interrupts them
/// (`^[0-9a-f]{24}\.lock\.\d+\.[0-9a-f]{16}(?:\.tmp|\.\d+\.broken)$`). The survey deletes these (once
/// old) and nothing else: whatever else is in the folder is not ours to remove (NOM-235).
fn is_leftover_name(name: &str) -> bool {
    let Some((hash, rest)) = name.split_once(".lock.") else {
        return false;
    };
    if !is_hash(hash) {
        return false;
    }
    let mut parts = rest.split('.');
    let (Some(pid), Some(token)) = (parts.next(), parts.next()) else {
        return false;
    };
    if !is_digits(pid) || token.len() != 16 || !token.bytes().all(is_lower_hex) {
        return false;
    }
    match (parts.next(), parts.next(), parts.next()) {
        (Some("tmp"), None, None) => true,
        (Some(n), Some("broken"), None) => is_digits(n),
        _ => false,
    }
}

/// One look at a lock file, all through one handle, so text and age belong to the same file.
#[derive(Debug)]
struct LockFile {
    text: String,
    pid: f64,
    token: String,
    age_ms: f64,
}

/// Never through a link, and a FIFO under a lock's name cannot hang the open (TR-157).
fn open_no_follow(path: &Path) -> io::Result<File> {
    fsx::refuse_links_and_fifos(OpenOptions::new().read(true)).open(path)
}

/// [`open_no_follow`] for a refresh, which also sets the file's times through the handle. A Unix descriptor
/// opened for reading may already do that to a file of ours; Windows wants the right asked for at open
/// (`FILE_WRITE_ATTRIBUTES`), or the touch fails and a held lock reads as lost.
fn open_to_refresh(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        options.access_mode(GENERIC_READ | FILE_WRITE_ATTRIBUTES);
    }
    fsx::refuse_links_and_fifos(&mut options).open(path)
}

fn age_ms(modified: SystemTime) -> f64 {
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age.as_secs_f64() * 1000.0,
        Err(ahead) => -(ahead.duration().as_secs_f64() * 1000.0),
    }
}

/// `text.trim().split(/\s+/)`: the first two words.
fn words(text: &str) -> (&str, &str) {
    let mut it = js_trim(text)
        .split(is_js_whitespace)
        .filter(|w| !w.is_empty());
    (it.next().unwrap_or(""), it.next().unwrap_or(""))
}

fn read_lock(path: &Path) -> Option<LockFile> {
    let file = open_no_follow(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > LOCK_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LOCK_MAX_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (pid, token) = words(&text);
    let (pid, token) = (js_to_number(pid), token.to_owned());
    Some(LockFile {
        text,
        pid,
        token,
        age_ms: age_ms(meta.modified().ok()?),
    })
}

/// `pidAlive(pid)` for a number read from a file: a positive integer naming a live process.
fn pid_alive(pid: f64) -> bool {
    js_exact_integer(pid)
        .and_then(|n| u32::try_from(n).ok())
        .is_some_and(|n| n > 0 && procs::alive(Pid(n)))
}

/// Live = a finite positive pid that is alive, and refreshed less than [`LOCK_STALE_MS`] ago — on either
/// side of now (NOM-265): a lock dated in the future comes from before a clock step back, and its age read
/// as negative, so a live (or reused) pid kept it "fresh" for as long as the clock had jumped (an hour
/// back: an hour of standing off the session's frames). A live owner re-stamps it at its next send start,
/// on the new clock, and is live again.
#[expect(clippy::cast_precision_loss, reason = "30 000 is exact in an f64")]
fn lock_live(lock: &LockFile) -> bool {
    lock.pid.is_finite()
        && lock.pid > 0.0
        && pid_alive(lock.pid)
        && lock.age_ms.abs() < LOCK_STALE_MS as f64
}

/// Something sits under a lock's name that is not a lock file of ours (a folder, a link, a FIFO, a file
/// larger than any lock, a file we cannot open): [`read_lock`] refuses it, and an entry nobody can read is
/// also one nobody can own. Absent (a lock released between our link attempt and this look) is not one:
/// that is a retry. Judged from an lstat of the NAME; the open that tells an unreadable file apart is
/// `O_NOFOLLOW | O_NONBLOCK` and runs only on a regular file, so a link is never followed nor a FIFO waited on.
///
/// NOM-282: a sudo run's lock is root's 0600 file, which this user cannot even open; it stood that session's
/// frames off for good (every acquire retried, every survey skipped it). Breaking it needs no right over the
/// file, only over our own folder.
fn not_a_lock(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        !m.is_file()
            || m.len() > LOCK_MAX_BYTES
            || open_no_follow(path).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
    })
}

/// Remove the lock at `path` only if it is still the one judged dead (`judged` is its text). Two couriers
/// may judge the same dead lock at once; a plain unlink by the slower one would delete the lock the faster
/// one has just linked in its place. A rename moves one file atomically, so the slower one moves either
/// nothing (ENOENT) or the winner's lock — which it sees by the text and links straight back. `breaker`
/// makes the moved name unique to the caller. `judged` is `None` for an entry that is not a lock at all
/// ([`not_a_lock`]): whatever lock is found moved instead is put back.
///
/// The moved entry is then removed: a file, link or FIFO by unlink (a link's target is never touched), an
/// empty folder by rmdir. A folder with something in it stays under its `.broken` name, out of the
/// session's way (NOM-265: under the lock's name it stood every courier off that session for good).
/// ponytail: a THIRD courier linking in during that put-back leaves the winner lockless; its next refresh
/// sees a foreign token and it stands off. Two couriers is the real-world maximum (idle exit + successor).
pub fn break_lock(path: &Path, judged: Option<&str>, breaker: &str) {
    let moved = sibling(path, &format!(".{}.{breaker}.broken", std::process::id()));
    if fs::rename(path, &moved).is_err() {
        return; // already gone: another courier broke it
    }
    let text = read_lock(&moved).map(|l| l.text);
    if text.as_deref().is_some_and(|t| judged != Some(t)) {
        let _ = fs::hard_link(&moved, path);
    }
    remove_leftover(&moved);
}

/// Unlink one leftover of ours; an (empty) folder by rmdir. Best-effort: a survey retries what stays.
fn remove_leftover(path: &Path) {
    if fs::remove_file(path).is_err() {
        let _ = fs::remove_dir(path);
    }
}

/// `<path><suffix>`.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The errno's name, as Node's `error.code` reports it (only for the one trace line).
#[cfg(unix)]
fn errno_code(e: &io::Error) -> Option<&'static str> {
    Some(match e.raw_os_error()? {
        libc::EACCES => "EACCES",
        libc::EPERM => "EPERM",
        libc::EROFS => "EROFS",
        libc::ENOSPC => "ENOSPC",
        libc::EDQUOT => "EDQUOT",
        libc::EMLINK => "EMLINK",
        libc::EXDEV => "EXDEV",
        libc::ENOTSUP => "ENOTSUP",
        libc::ENOENT => "ENOENT",
        libc::ENOTDIR => "ENOTDIR",
        libc::ELOOP => "ELOOP",
        libc::EIO => "EIO",
        libc::EISDIR => "EISDIR",
        _ => return None,
    })
}

/// [`errno_code`] on Windows, where `raw_os_error` is a Win32 code (not an errno): its Win32 name
/// (`ACCESS_DENIED`, `DISK_FULL`, `NOT_SUPPORTED` for a filesystem without hard links, …).
#[cfg(windows)]
fn errno_code(e: &io::Error) -> Option<&'static str> {
    fsx::win32_error_name(e)
}

#[derive(Serialize)]
struct LockUnavailable {
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
}

/// One courier's session locks (`createSessionLocks`).
#[derive(Debug)]
pub struct SessionLocks {
    dir: PathBuf,
    /// This courier's identity inside a lock file (pid alone cannot tell two couriers of one process
    /// apart). Not a secret.
    token: String,
    /// Sessions whose lock this courier holds. BOUND: a session is added only while one of its frames is
    /// being sent and removed when its last send settles.
    held: HashSet<String>,
    /// Lock FILE NAMES another live courier held at the last survey (or acquire attempt) — what
    /// [`SessionLocks::held_by_other`] answers from, so the helper's per-session gates cost no file read.
    /// Replaced whole at the end of a survey. BOUND: names listed in the lock folder at that survey.
    foreign: HashSet<String>,
    /// Makes every [`break_lock`] name unique, so a survey and an acquire breaking one lock never collide.
    breaks: u64,
    unavailable_traced: bool,
}

/// A fresh 16-hex token. The OS random source cannot fail in practice; if it ever did, the clock and
/// the pid still tell this courier apart from any other (the token only has to be distinct, not secret).
fn new_token() -> String {
    if let Ok(bytes) = crate::crypto::random_bytes::<8>() {
        return hex(&bytes);
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .subsec_nanos();
    format!("{:08x}{nanos:08x}", std::process::id())
}

impl SessionLocks {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            token: new_token(),
            held: HashSet::new(),
            foreign: HashSet::new(),
            breaks: 0,
            unavailable_traced: false,
        }
    }

    fn next_breaker(&mut self) -> String {
        let n = self.breaks;
        self.breaks += 1;
        format!("{}.{n}", self.token)
    }

    /// Mark our lock fresh. False when the file is no longer ours (a courier took it over while we were
    /// wedged). The touch goes through the handle the token was read from, so another courier's lock is
    /// never refreshed by mistake.
    fn refresh(&self, path: &Path) -> bool {
        let Ok(mut file) = open_to_refresh(path) else {
            return false;
        };
        let mut text = String::new();
        if file.read_to_string(&mut text).is_err() || words(&text).1 != self.token {
            return false;
        }
        let now = SystemTime::now();
        file.set_times(fs::FileTimes::new().set_accessed(now).set_modified(now))
            .is_ok()
    }

    /// Take this session's lock, or refresh it when already held. False while another live courier holds
    /// it. `trace` gets the one `outbox-lock-unavailable` line.
    pub fn acquire(&mut self, session_id: &str, trace: &TraceFile, now: UnixMillis) -> bool {
        let name = session_lock_name(session_id);
        let path = self.dir.join(&name);
        if self.held.contains(session_id) {
            if self.refresh(&path) {
                return true;
            }
            self.held.remove(session_id); // lost: try again like any other courier
        }
        let _ = fsx::create_dir_all_mode(&self.dir, LOCK_DIR_MODE);
        let tmp = sibling(
            &path,
            &format!(".{}.{}.tmp", std::process::id(), self.token),
        );
        for _ in 0..3 {
            // Exclusive AND complete in one step: write a private temp file, then hard-link it into place —
            // link() fails with EEXIST when the lock exists, and a reader never sees a half-written lock (an
            // O_EXCL create is visible EMPTY until its write lands, which reads as "no owner" and lets a
            // second courier take a live lock).
            let made = self
                .write_temp(&tmp)
                .and_then(|()| fs::hard_link(&tmp, &path));
            let verdict = match made {
                Ok(()) => Some(true),
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    // The lock cannot be made at all (folder unwritable, disk full, no hard links on this
                    // filesystem). Standing off would re-plan the frame forever and a needs-you would reach
                    // the phone only when it expires; a lone courier is the normal case, so send unlocked.
                    if !self.unavailable_traced {
                        self.unavailable_traced = true;
                        let line = LockUnavailable {
                            event: "outbox-lock-unavailable",
                            code: errno_code(&e),
                        };
                        trace.write(now, &line);
                    }
                    let _ = fs::remove_file(&tmp);
                    return true;
                }
                Err(_) => self.judge_existing(&path, &name),
            };
            let _ = fs::remove_file(&tmp);
            match verdict {
                Some(true) => {
                    self.held.insert(session_id.to_owned());
                    self.foreign.remove(&name);
                    return true;
                }
                Some(false) => return false,
                None => {}
            }
        }
        false
    }

    /// The temp file `<pid> <token>`, 0600, never through a link planted at its name.
    fn write_temp(&self, tmp: &Path) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        let mut file =
            fsx::refuse_links_and_fifos(fsx::new_file_mode(&mut options, 0o600)?).open(tmp)?;
        file.write_all(format!("{} {}", std::process::id(), self.token).as_bytes())
    }

    /// The lock exists: ours (left by our own release), a live owner's, or a dead one to take over.
    /// `Some(true)` = ours now, `Some(false)` = held by another, `None` = try again.
    fn judge_existing(&mut self, path: &Path, name: &str) -> Option<bool> {
        let Some(lock) = read_lock(path) else {
            // Not a lock at all: cleared like a dead one, or it stands this session off forever.
            if not_a_lock(path) {
                let breaker = self.next_breaker();
                break_lock(path, None, &breaker);
            }
            return None;
        };
        if lock.token == self.token && self.refresh(path) {
            return Some(true);
        }
        if lock_live(&lock) {
            self.foreign.insert(name.to_owned());
            return Some(false);
        }
        // A dead or wedged owner's lock: take it over.
        let breaker = self.next_breaker();
        break_lock(path, Some(&lock.text), &breaker);
        None
    }

    /// Let go of this session's lock — only if it is still ours.
    pub fn release(&mut self, session_id: &str) {
        if !self.held.remove(session_id) {
            return;
        }
        let path = self.dir.join(session_lock_name(session_id));
        if read_lock(&path).is_some_and(|l| l.token == self.token) {
            let _ = fs::remove_file(&path);
        }
    }

    /// Did another live courier hold this session's lock at the last survey (or the last failed acquire)?
    pub fn held_by_other(&self, session_id: &str) -> bool {
        !self.held.contains(session_id) && self.foreign.contains(&session_lock_name(session_id))
    }

    /// The lock names other couriers hold, minus any this courier holds (for the courier's published view).
    pub fn foreign_names(&self) -> HashSet<String> {
        let mine: HashSet<String> = self.held.iter().map(|s| session_lock_name(s)).collect();
        self.foreign.difference(&mine).cloned().collect()
    }

    /// Once per courier scan: note which locks other live couriers hold, and remove what crashed couriers
    /// left — locks whose owner is dead or wedged (the takeover rule, so a live owner's lock is never
    /// touched) and this module's own temp/broken files older than [`LEFTOVER_MAX_MS`] — never any other
    /// file. Creates nothing.
    #[expect(clippy::cast_precision_loss, reason = "60 000 is exact in an f64")]
    pub fn survey(&mut self) {
        let Ok(listing) = fs::read_dir(&self.dir) else {
            self.foreign.clear(); // none yet
            return;
        };
        let mut live = HashSet::new();
        for entry in listing.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = self.dir.join(&name);
            if is_lock_name(&name) {
                let Some(lock) = read_lock(&path) else {
                    if not_a_lock(&path) {
                        let breaker = self.next_breaker();
                        break_lock(&path, None, &breaker);
                    }
                    continue;
                };
                if lock.token == self.token {
                    continue;
                }
                if lock_live(&lock) {
                    live.insert(name);
                } else {
                    let breaker = self.next_breaker();
                    break_lock(&path, Some(&lock.text), &breaker);
                }
            } else if is_leftover_name(&name)
                && let Ok(meta) = fs::symlink_metadata(&path)
                && meta
                    .modified()
                    .is_ok_and(|m| age_ms(m) > LEFTOVER_MAX_MS as f64)
            {
                remove_leftover(&path);
            }
        }
        self.foreign = live;
    }
}

#[cfg(test)]
// Unix only: these cases use file modes, FIFOs, symbolic links and dead pids (no process facts on Windows yet,
// NOM-321). The two-process case at the end runs everywhere.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt as _;

    fn trace(dir: &TestDir) -> TraceFile {
        TraceFile::new(dir.path().join("trace.log"))
    }

    fn back_date(path: &Path, ms: u64) {
        let then = SystemTime::now() - Duration::from_millis(ms);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(then).set_modified(then))
            .unwrap();
    }

    /// A pid that is certainly dead: a child that has exited and been reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn the_lock_name_is_sha1_hex_24() {
        // `createHash("sha1").update("s").digest("hex").slice(0, 24)`.
        assert_eq!(session_lock_name("s"), "a0f1490a20d0211c997b44bc.lock");
        assert!(is_lock_name(&session_lock_name("11111111-2222-3333")));
        assert!(!is_lock_name("A0F1490A20D0211C997B44BC.lock"));
    }

    #[test]
    fn leftover_names_are_exactly_ours() {
        let l = "a0f1490a20d0211c997b44bc";
        for ours in [
            format!("{l}.lock.123.0123456789abcdef.tmp"),
            format!("{l}.lock.123.0123456789abcdef.4.broken"),
        ] {
            assert!(is_leftover_name(&ours), "{ours}");
        }
        for not_ours in [
            "x.lock.1.0123456789abcdef.tmp".to_owned(),
            format!("{l}.lock.1.0123456789abcde.tmp"),
            format!("{l}.lock.1.0123456789abcdef.broken"),
            format!("{l}.lock.tmp"),
            format!("{l}.lock.1.0123456789abcdef.tmp.x"),
            format!("{l}.lock.1.0123456789ABCDEF.tmp"),
            "notes.txt".to_owned(),
        ] {
            assert!(!is_leftover_name(&not_ours), "{not_ours}");
        }
    }

    #[test]
    fn one_owner_at_a_time_and_release_only_our_own() {
        let dir = TestDir::new("locks-owner");
        let t = trace(&dir);
        let now = UnixMillis(0);
        let lock_dir = dir.path().join("outbox-locks");
        let mut a = SessionLocks::new(lock_dir.clone());
        let mut b = SessionLocks::new(lock_dir.clone());
        assert!(a.acquire("s", &t, now));
        let path = lock_dir.join(session_lock_name("s"));
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{} {}", std::process::id(), a.token));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&lock_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(!b.acquire("s", &t, now));
        assert!(b.held_by_other("s") && !a.held_by_other("s"));
        assert!(a.acquire("s", &t, now), "a refresh while held");
        b.release("s"); // not b's: nothing happens
        assert!(path.exists());
        a.release("s");
        assert!(!path.exists());
        assert!(b.acquire("s", &t, now));
        // No temp file is ever left behind.
        assert_eq!(fs::read_dir(&lock_dir).unwrap().count(), 1);
    }

    #[test]
    fn a_lock_with_our_own_token_is_ours() {
        let dir = TestDir::new("locks-own");
        let t = trace(&dir);
        let mut a = SessionLocks::new(dir.path().to_owned());
        let path = dir.path().join(session_lock_name("s"));
        fs::write(&path, format!("999999 {}", a.token)).unwrap();
        assert!(a.acquire("s", &t, UnixMillis(0)));
    }

    #[test]
    fn dead_and_wedged_locks_are_taken_over_and_the_old_owner_loses() {
        let dir = TestDir::new("locks-dead");
        let t = trace(&dir);
        let now = UnixMillis(0);
        let mut a = SessionLocks::new(dir.path().to_owned());
        let dead = dir.path().join(session_lock_name("dead"));
        fs::write(&dead, format!("{} 0123456789abcdef", dead_pid())).unwrap();
        assert!(a.acquire("dead", &t, now));
        let wedged = dir.path().join(session_lock_name("wedged"));
        fs::write(&wedged, format!("{} fedcba9876543210", std::process::id())).unwrap();
        back_date(&wedged, 31_000);
        assert!(a.acquire("wedged", &t, now));
        // A live, fresh foreign lock is never touched.
        let live = dir.path().join(session_lock_name("live"));
        fs::write(&live, format!("{} fedcba9876543210", std::process::id())).unwrap();
        assert!(!a.acquire("live", &t, now));
        // After a takeover (a wedged for 30 s) the old owner's refresh sees a foreign token: it lost the
        // lock, and its next acquire stands off like any other courier's.
        back_date(&dead, 31_000);
        let mut b = SessionLocks::new(dir.path().to_owned());
        assert!(b.acquire("dead", &t, now));
        assert!(!a.refresh(&dead));
        assert!(!a.acquire("dead", &t, now));
        assert!(a.held_by_other("dead"));
    }

    #[test]
    fn a_slow_breaker_never_removes_the_lock_another_courier_recovered_first() {
        let dir = TestDir::new("locks-race");
        let path = dir.path().join(session_lock_name("s"));
        let judged = format!("{} 0123456789abcdef", dead_pid());
        // The faster courier already broke the dead lock and linked its own in place.
        fs::write(&path, format!("{} fedcba9876543210", std::process::id())).unwrap();
        break_lock(&path, Some(&judged), "slow.0");
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .ends_with("fedcba9876543210")
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        // The judged lock itself goes.
        fs::write(&path, &judged).unwrap();
        break_lock(&path, Some(&judged), "slow.1");
        assert!(!path.exists());
    }

    #[test]
    fn an_unwritable_folder_sends_unlocked_and_says_so_once() {
        let dir = TestDir::new("locks-ro");
        let lock_dir = dir.path().join("outbox-locks");
        fs::create_dir(&lock_dir).unwrap();
        fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let t = trace(&dir);
        let mut a = SessionLocks::new(lock_dir.clone());
        assert!(a.acquire("a", &t, UnixMillis(0)));
        assert!(a.acquire("b", &t, UnixMillis(0)));
        fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let text = fs::read_to_string(dir.path().join("trace.log")).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(
            text.contains(r#""event":"outbox-lock-unavailable","code":"EACCES""#),
            "{text}"
        );
    }

    #[test]
    fn survey_notes_live_owners_breaks_dead_ones_and_sweeps_only_old_leftovers() {
        let dir = TestDir::new("locks-survey");
        let d = dir.path();
        let l = "a0f1490a20d0211c997b44bc";
        let old_tmp = d.join(format!("{l}.lock.1.0123456789abcdef.tmp"));
        let old_broken = d.join(format!("{l}.lock.1.0123456789abcdef.2.broken"));
        let young_tmp = d.join(format!("{l}.lock.2.0123456789abcdef.tmp"));
        let foreign_old = d.join("notes.txt");
        for p in [&old_tmp, &old_broken, &young_tmp, &foreign_old] {
            fs::write(p, "").unwrap();
        }
        for p in [&old_tmp, &old_broken, &foreign_old] {
            back_date(p, 61_000);
        }
        fs::write(
            d.join(session_lock_name("live")),
            format!("{} fedcba9876543210", std::process::id()),
        )
        .unwrap();
        fs::write(
            d.join(session_lock_name("dead")),
            format!("{} fedcba9876543210", dead_pid()),
        )
        .unwrap();
        let mut a = SessionLocks::new(d.to_owned());
        a.survey();
        assert!(a.held_by_other("live") && !a.held_by_other("dead"));
        let mut left: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        let mut want = vec![
            session_lock_name("live"),
            format!("{l}.lock.2.0123456789abcdef.tmp"),
            "notes.txt".to_owned(),
        ];
        want.sort();
        assert_eq!(left, want);
        assert!(a.foreign_names().contains(&session_lock_name("live")));
    }

    /// TR-2653 (NOM-265): an entry under a lock's name that is not a lock file stood every courier off
    /// that session for good. Both doors clear it on their own: an acquire (no survey first), and a survey.
    /// NOM-282: so does a lock file this user cannot open (a sudo run's root-owned 0600 leftover, stood in for
    /// by our own file at 0000, holding a live pid's lock text).
    #[test]
    fn an_entry_that_is_not_a_lock_is_cleared_by_an_acquire_and_by_a_survey() {
        let dir = TestDir::new("locks-garbage");
        let d = dir.path();
        let t = trace(&dir);
        let target = d.join("target");
        fs::write(&target, format!("{} fedcba9876543210", std::process::id())).unwrap();
        let plant = |id: &str| {
            let path = d.join(session_lock_name(id));
            match id {
                "dir" => fs::create_dir(&path).unwrap(),
                "link" => std::os::unix::fs::symlink(&target, &path).unwrap(),
                "locked" => {
                    fs::write(&path, format!("{} fedcba9876543210", std::process::id())).unwrap();
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
                }
                _ => fs::write(&path, " ".repeat(300)).unwrap(),
            }
        };
        let kinds = ["dir", "link", "big", "locked"];
        for id in kinds {
            plant(id);
        }
        let mut a = SessionLocks::new(d.to_owned());
        for id in kinds {
            assert!(a.acquire(id, &t, UnixMillis(0)), "{id}");
            a.release(id);
        }
        for id in kinds {
            plant(id);
        }
        let mut b = SessionLocks::new(d.to_owned());
        b.survey();
        let left: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n != "trace.log")
            .collect();
        assert_eq!(left, ["target"]);
        assert!(
            fs::read_to_string(&target)
                .unwrap()
                .ends_with("fedcba9876543210")
        );
    }

    #[test]
    fn a_link_or_a_fifo_under_a_lock_name_is_never_followed_or_waited_on() {
        let dir = TestDir::new("locks-link");
        let d = dir.path();
        let target = d.join("target");
        fs::write(&target, format!("{} fedcba9876543210", std::process::id())).unwrap();
        let link = d.join(session_lock_name("l"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_lock(&link).is_none());
        let fifo = d.join(session_lock_name("f"));
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(read_lock(&fifo).is_none());
        let mut a = SessionLocks::new(d.to_owned());
        a.survey(); // returns: neither is read as a live lock nor waited on
        assert!(!a.held_by_other("l") && !a.held_by_other("f"));
    }
}

/// Two PROCESSES (NOM-326), the case the locks exist for, on every platform: a lock another process holds
/// stands this one off, a survey leaves it alone, and it is free once that process lets go.
#[cfg(test)]
mod across_processes {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};

    const HOLDER: &str = "NOMO_TEST_LOCK_HOLDER";
    const HELD: &str = "nomo-test-lock-held";

    #[test]
    fn a_lock_another_process_holds_stands_this_one_off() {
        if let Some(dir) = crate::base::paths::process_env(HOLDER) {
            // The other process: take the lock (and refresh it), say so, keep it until stdin closes.
            let dir = PathBuf::from(dir);
            let trace = TraceFile::new(dir.join("trace.log"));
            let mut locks = SessionLocks::new(dir.join("outbox-locks"));
            assert!(locks.acquire("s", &trace, UnixMillis(0)));
            assert!(locks.acquire("s", &trace, UnixMillis(0)), "a refresh");
            let mut out = std::io::stdout();
            out.write_all(format!("\n{HELD}\n").as_bytes()).unwrap();
            out.flush().unwrap();
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            locks.release("s");
            return;
        }
        let dir = TestDir::new("locks-procs");
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "outbox::locks::across_processes::a_lock_another_process_holds_stands_this_one_off",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HOLDER, dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(holder.stdout.take().unwrap()).lines();
        assert!(
            lines.any(|l| l.is_ok_and(|l| l == HELD)),
            "the other process never took the lock"
        );
        let trace = TraceFile::new(dir.path().join("trace.log"));
        let mut mine = SessionLocks::new(dir.path().join("outbox-locks"));
        assert!(!mine.acquire("s", &trace, UnixMillis(0)));
        assert!(mine.held_by_other("s"));
        mine.survey();
        assert!(mine.held_by_other("s"), "a survey leaves a live lock alone");
        drop(holder.stdin.take());
        assert!(holder.wait().unwrap().success());
        assert!(mine.acquire("s", &trace, UnixMillis(0)), "free once let go");
        assert!(mine.acquire("s", &trace, UnixMillis(0)), "and refreshed");
        assert!(
            !dir.path().join("trace.log").exists(),
            "no lock was unavailable"
        );
    }
}
