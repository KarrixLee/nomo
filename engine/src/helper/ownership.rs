//! The helper's pidfile and who owns the helper slot (`shared.ts` `formatWatchdogPidfile`,
//! `parseWatchdogPidfile`, `isWatchdogCommand`, `watchdogHolderIsLive`, the decision half of
//! `ensureWatchdogStatus`).
//!
//! FORMAT, frozen across versions: `"<pid> <version>[ <build>[ desktop]]"`, single spaces, no newline. It is
//! `parseInt`-compatible on purpose: every old reader does `parseInt(raw.trim(), 10)` and still gets the
//! pid, and a bare-pid file from an old build reads here as "version unknown", i.e. older. The fourth word
//! (2.5.8, NOM-338) marks a helper Nomo Desktop started: every older reader (TypeScript's three-name
//! destructuring included) ignores it.
//!
//! The parse, the identity test and the eviction DECISION are pure functions; [`ensure_helper`] acts on
//! them for a hook (signal an outranked incumbent once, spawn `nomo cc-watchdog`).

use std::path::Path;
use std::time::Duration;

use crate::base::fsx;
use crate::base::jsstr::{is_js_whitespace, js_parse_int, js_trim};
use crate::base::procs::{self, Pid};
use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION, build_differs, version_outranks};

/// A pidfile is a few dozen bytes; anything bigger is not ours.
const PIDFILE_READ_LIMIT: usize = 4096;

/// The parsed pidfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pidfile {
    pub pid: Pid,
    /// The incumbent's version; absent for a pre-stamp build (→ older).
    pub version: Option<String>,
    /// The incumbent's build stamp; absent when it predates stamps or could not compute one.
    pub build: Option<String>,
    /// Nomo Desktop started it (the fourth word `desktop`), so it runs in the login session's environment,
    /// not an agent's: the first hook replaces it once with a helper in its own ([`ensure_decision`]).
    pub from_desktop: bool,
}

/// The fourth pidfile word of a helper Nomo Desktop started.
const FROM_DESKTOP: &str = "desktop";

/// The pidfile text for this process. An empty or absent build is omitted, byte for byte the two-field
/// form older builds wrote.
pub fn format_pidfile(pid: Pid, version: &str, build: Option<&str>) -> String {
    match build.filter(|b| !b.is_empty()) {
        Some(build) => format!("{} {version} {build}", pid.0),
        None => format!("{} {version}", pid.0),
    }
}

/// Parse pidfile text: whitespace-split, pid by `parseInt` (`"12abc"` is 12). `None` when there is no pid
/// above 0. A pid beyond the kernel's range cannot name a live process and also reads as `None`.
pub fn parse_pidfile(raw: &str) -> Option<Pidfile> {
    let mut fields = js_trim(raw)
        .split(is_js_whitespace)
        .filter(|f| !f.is_empty());
    let pid = js_parse_int(fields.next().unwrap_or("")).filter(|p| *p > 0.0)?;
    let pid = Pid::from_f64(pid)?;
    Some(Pidfile {
        pid,
        version: fields.next().map(str::to_owned),
        build: fields.next().map(str::to_owned),
        from_desktop: fields.next() == Some(FROM_DESKTOP),
    })
}

/// The pidfile at `path`, or `None` when absent, unreadable or naming no usable pid.
pub fn read_pidfile(path: &Path) -> Option<Pidfile> {
    parse_pidfile(&fsx::read_limited(path, PIDFILE_READ_LIMIT).ok()?)
}

/// Is a process command line our helper? A SUBSTRING test, and it must stay one: released TypeScript
/// hooks decide "this live pid is the helper" by `cc-watchdog` appearing in its `ps` line, so the Rust
/// helper's entry is `nomo cc-watchdog` and nothing else (plan 3.1, risk 3).
pub fn is_helper_command(command: &str) -> bool {
    command.contains("cc-watchdog")
}

/// What `ensure_helper` must do about the current pidfile holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureDecision {
    /// A suitable helper is running; nothing to spawn. Carries its version for the outbox's routing rule.
    Confirmed { pid: Pid, version: Option<String> },
    /// Spawn a helper, first sending SIGTERM to `evict` (a live, outranked helper) when present.
    Spawn { evict: Option<Pid> },
}

/// The facts about the pidfile holder the decision needs (gathered from the kernel by the caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder<'a> {
    /// No pidfile, garbage, a dead pid, or a live pid whose command line is not the helper (recycled):
    /// spawn beside it, never signal it.
    Absent,
    /// A live helper (its command line contains `cc-watchdog`, or its command line could not be read).
    Live {
        pid: Pid,
        version: Option<&'a str>,
        build: Option<&'a str>,
        /// Nomo Desktop started it ([`Pidfile::from_desktop`]).
        from_desktop: bool,
    },
}

/// Who holds the pidfile right now (`watchdogHolderIsLive`), from the kernel:
/// - a dead pid, or a zombie (it can never release the pidfile) → absent;
/// - a live pid of ANOTHER effective uid → absent: the kernel shows us no other user's argv, so its
///   identity cannot be checked, and our helper never runs as another user (plan D10);
/// - a live pid whose command line does not contain `cc-watchdog` → absent (a recycled pid: spawn beside
///   it, never signal it);
/// - otherwise live, with the pidfile's version and build. An unreadable command line of our own uid
///   keeps the single-instance guarantee (no evidence of recycling is not evidence of it).
pub fn holder(pidfile: &Pidfile, my_euid: u32) -> Holder<'_> {
    let ours = |p: &procs::Proc| !p.zombie && p.euid == my_euid;
    let Some((process, command)) = procs::process_and_command_line(pidfile.pid, ours) else {
        return Holder::Absent;
    };
    if !ours(&process) || command.is_some_and(|cmd| !is_helper_command(&cmd)) {
        return Holder::Absent;
    }
    Holder::Live {
        pid: pidfile.pid,
        version: pidfile.version.as_deref(),
        build: pidfile.build.as_deref(),
        from_desktop: pidfile.from_desktop,
    }
}

/// The decision of `ensureWatchdogStatus` for a live holder versus this build:
/// - the same version → confirmed (another build too, except below);
/// - a different version this build does not outrank (newer, or unparseable) → confirmed, left alone;
/// - otherwise evict it once and spawn.
///
/// One exception to "same build → confirmed": a helper Nomo Desktop started (`from_desktop`) runs in the login
/// session's environment (a login item's PATH is `/usr/bin:/bin:/usr/sbin:/sbin`, with no `CODEX_HOME`,
/// `CLAUDE_CONFIG_DIR` or proxy), so a caller that is NOT Nomo Desktop (`me_desktop` false: a hook, the
/// OpenCode bridge) replaces it once with a helper in its own environment. Nomo Desktop then keeps that one
/// (it confirms any same-build helper), so this happens once per Desktop-started helper, never back and forth.
///
/// And "same version, rebuilt → evict" holds only from Nomo Desktop against a helper another Nomo Desktop build
/// started ([`rebuild_replaces`]); anywhere else the incumbent stays. Two builds of one version each evicted the
/// other, so a hook of another build (an agent's plugin copy not yet updated, which no shipped build can be taught
/// otherwise) and Nomo Desktop's keeper, restarting its helper at once, replaced each other on every hook (2.5.8,
/// 34 helpers in 5 minutes on a test PC); so would two plugin copies of one version (Claude Code's cache and
/// `~/.nomo`, for OpenCode's bridge or a Cursor hook). The new side defers to whatever runs.
pub fn ensure_decision(
    holder: Holder<'_>,
    my_version: &str,
    my_build: Option<&str>,
    me_desktop: bool,
) -> EnsureDecision {
    match holder {
        Holder::Absent => EnsureDecision::Spawn { evict: None },
        Holder::Live {
            pid,
            version,
            build,
            from_desktop,
        } => {
            let same_version = version == Some(my_version);
            let kept = if !same_version {
                !version_outranks(my_version, version)
            } else if build_differs(build, my_build) {
                !rebuild_replaces(from_desktop, me_desktop)
            } else {
                !gives_way(from_desktop, me_desktop)
            };
            if kept {
                EnsureDecision::Confirmed {
                    pid,
                    version: version.map(str::to_owned),
                }
            } else {
                EnsureDecision::Spawn { evict: Some(pid) }
            }
        }
    }
}

/// What [`ensure_helper`] found (`WatchdogStatus`): `confirmed` only when a live helper of an acceptable
/// build was ALREADY running (a spawn is never a confirmation), with its pidfile version and pid — the
/// outbox's routing rule reads both.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HelperStatus {
    pub confirmed: bool,
    pub version: Option<String>,
    pub pid: Option<Pid>,
}

/// `ensureWatchdogStatus`: make sure a helper of this version or a newer one runs ([`ensure_decision`]). A live
/// helper this build outranks (older, bare pid) is sent SIGTERM once, so it
/// releases the pidfile through its normal shutdown; a dead, recycled, absent or garbage pidfile gets a
/// fresh helper beside it with no signal. `skip` is `NOMO_SKIP_WATCHDOG=1`: nothing is checked or spawned.
///
/// The check itself is kernel queries only (no child process). SPAWNS a detached `nomo cc-watchdog`
/// when needed.
pub fn ensure_helper(pidfile_path: &Path, skip: bool) -> HelperStatus {
    ensure_helper_with(pidfile_path, skip, false, &mut spawn_helper)
}

/// [`ensure_helper`] with the spawn left to the caller: a LONG-LIVED caller (the OpenCode bridge) must reap
/// the helper it starts, or each replacement stays a zombie under it for the rest of its life. `spawn` is
/// called at most once, exactly where [`ensure_helper`] would start `<this binary> cc-watchdog`. `me_desktop`:
/// the caller is Nomo Desktop, which keeps a same-build helper whoever started it ([`ensure_decision`]).
pub fn ensure_helper_with(
    pidfile_path: &Path,
    skip: bool,
    me_desktop: bool,
    spawn: &mut dyn FnMut(),
) -> HelperStatus {
    if skip {
        return HelperStatus::default();
    }
    let pidfile = read_pidfile(pidfile_path);
    let holder = pidfile
        .as_ref()
        .map_or(Holder::Absent, |p| holder(p, my_euid()));
    match ensure_decision(holder, PLUGIN_VERSION, Some(BUILD_STAMP), me_desktop) {
        EnsureDecision::Confirmed { pid, version } => HelperStatus {
            confirmed: true,
            version,
            pid: Some(pid),
        },
        EnsureDecision::Spawn { evict } => {
            // Windows: no SIGTERM, and `terminate` there is a hard stop for after a grace period, which a
            // hook never waits out. The new helper asks the outranked one to stop as it takes the pidfile over
            // (`claim_single_instance`, NOM-328), and that one hands it `watchdog.lock` as it exits.
            #[cfg(unix)]
            if let Some(pid) = evict {
                // Raced its own exit: spawn anyway.
                let _ = procs::terminate(pid);
            }
            #[cfg(windows)]
            let _ = evict;
            spawn();
            HelperStatus::default()
        }
    }
}

/// This process's effective uid: a live helper must run as the same user.
#[cfg(unix)]
fn my_euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Windows has no numeric uid: process facts say whether a process's owner is ours ([`procs::THIS_USER`]),
/// so a helper of another user, or one whose owner cannot be read, is [`Holder::Absent`] as on Unix.
#[cfg(windows)]
fn my_euid() -> u32 {
    procs::THIS_USER
}

/// Is `pid` still the live helper holding the pidfile (`watchdogHolderIsLive`)? For a caller that already
/// confirmed a helper and only asks whether that one is still there.
pub fn holder_is_live(pidfile: &Pidfile) -> bool {
    matches!(holder(pidfile, my_euid()), Holder::Live { .. })
}

/// Start `<this binary> cc-watchdog`, detached like Node's `detached: true`: stdio closed, never waited on
/// (the hook exits at once and the helper is re-parented), and in a NEW SESSION, which the helper's entry
/// makes itself with `setsid()` as its very first action (`cli.rs`). The entry name keeps `cc-watchdog`
/// in the helper's command line, which is how released TypeScript hooks recognise it (plan 3.1, risk 3).
fn spawn_helper() {
    let _ = spawn_helper_child();
}

/// Start `<this binary> cc-watchdog` (see [`spawn_helper`]) and hand back the child, for a caller that
/// outlives it and so must wait on it.
///
/// # Errors
///
/// The spawn's I/O error, or `current_exe`'s.
pub fn spawn_helper_child() -> std::io::Result<std::process::Child> {
    let (program, entry) = helper_program()?;
    spawn_detached(&program, &[entry])
}

/// The program a helper is started from, and its entry: `<this binary> cc-watchdog`. On Windows the
/// installed copy when there is one (NOM-328): a helper runs for days, and Windows cannot replace a running
/// `.exe`, so a helper started from the plugin's own file would make the next plugin update fail
/// (`desktop::install`).
///
/// Only a copy of this very build: an older one started by a newer caller would find no reason to run (the
/// slot is the newer build's), exit at once, and the newer build would never run. When this build is NEWER
/// than the installed copy (a plugin update, `desktop::update::decide`), `<this binary> desktop-update`
/// instead: it brings the installed copy up to this build and then starts the helper from it, so the copy
/// follows the plugin with no `nomo setup`. Otherwise this binary, as on Unix. (A caller that reaps what it
/// started, the OpenCode bridge, then reaps the short-lived update.)
///
/// Read on every hook that starts a helper, so it costs two file checks and one tiny read: the install
/// folder's build stamp ([`crate::desktop::install::installed_build`]), never the executables; and one more
/// tiny read only when that stamp is another build's ([`crate::desktop::update::due`]).
fn helper_program() -> std::io::Result<(std::path::PathBuf, &'static str)> {
    let me = std::env::current_exe()?;
    #[cfg(windows)]
    if let Some(installed) = crate::desktop::install::installed(&crate::base::paths::process_env) {
        use crate::desktop::{install, update};
        let stamp = install::installed_build(&installed.dir);
        if me == installed.engine || stamp.as_deref() == Some(install::this_build().as_str()) {
            return Ok((installed.engine, "cc-watchdog"));
        }
        if update::due(&installed.dir, stamp.as_deref()) {
            return Ok((me, update::ENTRY));
        }
    }
    Ok((me, "cc-watchdog"))
}

/// Spawn `program args…` with stdio closed and in THIS process's group: `setsid()` refuses a process-group
/// leader (EPERM), so the child must not be made one here; it calls `setsid()` itself and becomes the
/// leader of its own session and group. The caller drops the handle (a hook exits right away).
///
/// Windows (NOM-328): `CREATE_NO_WINDOW`, so a console program started from Nomo Desktop (a GUI program with
/// no console) opens no console window, and one started from a terminal does not die with it; plus
/// `CREATE_NEW_PROCESS_GROUP`, so a Ctrl+C in that terminal never reaches it. Not `DETACHED_PROCESS`: a
/// process with no console at all makes every console program IT starts open a window of its own. Started
/// in its own folder.
///
/// # Errors
///
/// The spawn's I/O error.
pub fn spawn_detached(program: &Path, args: &[&str]) -> std::io::Result<std::process::Child> {
    detached_command(program, args).spawn()
}

/// [`spawn_detached`]'s command, not yet started, for a caller that also trims the child's environment (Nomo
/// Desktop's update check, `desktop::update_schedule`).
pub fn detached_command(program: &Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // The hashes `nomo setup` was handed are for that install alone; a child running for days never needs them.
        .env_remove(crate::setup::windows::HASHES_VAR)
        .env_remove(crate::setup::macos_app::HASH_VAR);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        // It runs for days: it must not hold the folder we were started in (often the user's project, which
        // Windows then cannot delete or rename). Its own folder instead: the install folder for Nomo Desktop;
        // a helper moves to the state folder as it starts. (Our caller's pipes: both `main`s clear their
        // inherit flag first thing, `base::no_inherit`.)
        if let Some(dir) = program.parent().filter(|d| !d.as_os_str().is_empty()) {
            command.current_dir(dir);
        }
    }
    command
}

// ---- the helper's own side of the pidfile (`claimSingleInstance`, `isRightfulWatchdogOwner`,
// `successorHoldsPidfile`, `releaseSingleInstance`) ------------------------------------------------

/// How long a new helper waits for an outranked incumbent to hand the pidfile back (D91), and how often it
/// looks. The hook SIGTERMs the incumbent in the same breath as it spawns us, and every released helper's
/// signal handler releases first thing, so the wait is normally a few milliseconds; an incumbent that never
/// lets go is taken over at the bound, as before (it notices the lost claim at its next cycle).
#[cfg(unix)]
const TAKEOVER_WAIT: Duration = Duration::from_secs(1);
#[cfg(unix)]
const TAKEOVER_POLL: Duration = Duration::from_millis(5);

/// `claimSingleInstance`: write our pidfile unless another LIVE helper keeps the slot ([`keeps_slot`]: this
/// version, or a NEWER one). A recycled pid reads as stale (the identity check), and a live incumbent this build
/// outranks is taken over: the hook that spawned us
/// SIGTERMs it in the same breath, and backing off would leave the old code running. Written with the
/// umask's mode, atomically, as today. `None` = exit at once.
///
/// D91: the takeover waits until the outranked incumbent has released the pidfile (or died), bounded by
/// [`TAKEOVER_WAIT`]. Every release (`releaseSingleInstance` in every shipped version, frozen in 2.5.3)
/// reads the pidfile and unlinks it if it names itself: two steps, not one. This binary starts in about a
/// millisecond, so its claim landed between the incumbent's read and its unlink, the claim was unlinked,
/// and the new helper left as ownerless at its first iteration: no helper at all (BS-NEW-03, 1 in 6 on
/// Linux CI). TypeScript never hit it only because Node takes tens of milliseconds to start.
#[cfg(unix)]
pub async fn claim_single_instance(
    pidfile_path: &Path,
    from_desktop: bool,
) -> Option<InstanceClaim> {
    let me = Pid::current();
    let deadline = tokio::time::Instant::now() + TAKEOVER_WAIT;
    while let Some(holder) = read_pidfile(pidfile_path).filter(|h| h.pid != me && holder_is_live(h))
    {
        if keeps_slot(&holder, from_desktop) {
            return None;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(TAKEOVER_POLL).await;
    }
    // The lock BEFORE the pidfile (NOM-338): a pidfile that names a live helper means that helper holds its
    // lock, so Nomo Desktop, woken by the pidfile's rename, can block on the lock at once (`desktop::keeper`).
    let lock = take_instance_lock(&instance_lock_path(pidfile_path)).await;
    // Two helpers started at once: the one that got the lock first claimed meanwhile. Same slot rule.
    if read_pidfile(pidfile_path)
        .is_some_and(|h| h.pid != me && holder_is_live(&h) && keeps_slot(&h, from_desktop))
    {
        return None;
    }
    write_own_pidfile(pidfile_path, from_desktop).ok()?;
    let (lock, lock_problem) = match lock {
        Ok(lock) => (lock, None),
        Err(problem) => (None, Some(problem)),
    };
    Some(InstanceClaim {
        _lock: lock,
        lock_problem,
    })
}

/// What a won [`claim_single_instance`] holds for the helper's whole life (keep it until the helper ends): the
/// OS lock on `watchdog.lock`, which the OS lets go however the process ends, crash included. Nomo Desktop
/// waits on it to learn that the helper is gone ([`crate::desktop::keeper`], NOM-338). On Windows it is also
/// the single-instance exclusion; on Unix the pidfile and the kernel's process facts stay the whole
/// guarantee, and the lock is only that signal (`None` when a thread holds it, see [`take_instance_lock`]).
#[derive(Debug)]
pub struct InstanceClaim {
    /// `None` when a thread of its own holds it ([`lock_in_thread`]).
    _lock: Option<std::fs::File>,
    /// Unix: why this helper runs without the lock (the caller traces it). Safe to run on: the pidfile still
    /// keeps one helper; only Nomo Desktop's wait loses its signal, and it then wakes on the state folder's
    /// doorbell instead of the lock.
    pub lock_problem: Option<String>,
}

/// `watchdog.lock`, beside the pidfile.
pub fn instance_lock_path(pidfile_path: &Path) -> std::path::PathBuf {
    pidfile_path.with_extension("lock")
}

// ---- asking a Windows process to stop (NOM-328) ---------------------------------------------------------
// A detached Windows process has no signal to catch (a console control event needs a shared console and
// `unsafe`), and `procs::terminate` there is a hard stop (`TerminateProcess`) that skips the teardown. So a stop is
// ASKED for with a file: `watchdog.stop` for the helper, `companion.stop` for Nomo Desktop. It names its
// target by pid AND start time, because Windows reuses pids quickly and a request left behind (a crash, a hard
// stop) must never stop a later process. The target watches the state folder, stops through its normal path
// and removes the request; the requester removes it too once the target is gone ([`StopRequest::clear`]).
// Callers stop hard only after [`STOP_GRACE`], and only the very process they asked
// ([`StopRequest::terminate_if_same`]).

/// How long a process asked to stop gets before it is stopped hard: a helper's stop takes 250 ms plus the
/// teardown.
#[cfg(windows)]
pub const STOP_GRACE: Duration = Duration::from_secs(5);

/// `watchdog.stop`, beside the pidfile.
pub fn stop_request_path(pidfile_path: &Path) -> std::path::PathBuf {
    pidfile_path.with_extension("stop")
}

/// When `pid` started, by the process table (`None`: not running, or unreadable).
fn started_at(pid: Pid) -> Option<crate::base::clock::UnixSeconds> {
    procs::process(pid).and_then(|p| p.started_at)
}

/// The request text for `pid` started at `started`: `"<pid> <start time in seconds>"` (0 when unknown).
fn request_text(pid: Pid, started: Option<crate::base::clock::UnixSeconds>) -> String {
    format!("{} {}", pid.0, started.map_or(0, |s| s.0))
}

/// The text of a request for `pid`, as the target reads its own once at start and obeys only that exact text.
pub fn stop_request_text(pid: Pid) -> String {
    request_text(pid, started_at(pid))
}

/// Does `stop_file` hold exactly the request `own`?
pub fn stop_requested(stop_file: &Path, own: &str) -> bool {
    fsx::read_limited(stop_file, 64).is_ok_and(|t| t.trim() == own)
}

/// Remove `stop_file` while it still holds `text` (never a newer request for another process).
pub fn clear_stop_request(stop_file: &Path, text: &str) {
    if stop_requested(stop_file, text) {
        fsx::remove_if_present(stop_file);
    }
}

/// A stop request sent to one process: which file, and which process (pid AND start time, read as it was
/// sent), so everything after it acts on that process and never on one that got its pid since.
#[derive(Debug)]
pub struct StopRequest {
    file: std::path::PathBuf,
    pid: Pid,
    started: Option<crate::base::clock::UnixSeconds>,
    text: String,
}

impl StopRequest {
    /// Ask `pid` to stop by writing `file`. A failed write is not an error here: the caller stops it hard
    /// after the grace anyway.
    pub fn send(file: std::path::PathBuf, pid: Pid) -> Self {
        Self::send_as(file, pid, started_at(pid))
    }

    /// [`StopRequest::send`], only while `pid` still runs the process that started at `started` (a caller that
    /// read the start before it looked at the process, so a pid reused meanwhile is never asked, nor stopped hard
    /// after the grace). `None`, with nothing written, when it does not.
    pub fn send_if_started(
        file: std::path::PathBuf,
        pid: Pid,
        started: crate::base::clock::UnixSeconds,
    ) -> Option<Self> {
        (started_at(pid) == Some(started)).then(|| Self::send_as(file, pid, Some(started)))
    }

    fn send_as(
        file: std::path::PathBuf,
        pid: Pid,
        started: Option<crate::base::clock::UnixSeconds>,
    ) -> Self {
        let text = request_text(pid, started);
        let _ = fsx::atomic_write(&file, text.as_bytes(), Some(fsx::MODE_OWNER_ONLY));
        StopRequest {
            file,
            pid,
            started,
            text,
        }
    }

    /// The process asked is still running: its pid with the start time read as the request was sent (when
    /// that could not be read, the pid alone).
    pub fn still_running(&self) -> bool {
        match self.started {
            Some(started) => started_at(self.pid) == Some(started),
            None => procs::alive(self.pid),
        }
    }

    /// Stop it hard, but only while its pid still runs the process asked (same start time, checked right
    /// before the kill): never one that got the pid since, and never one whose start time was unknown. True
    /// when it was stopped. On Windows the start is checked on the handle the stop goes through
    /// ([`procs::terminate_started`]), so a pid recycled in between is never hit.
    pub fn terminate_if_same(&self) -> bool {
        self.started
            .is_some_and(|started| procs::terminate_started(self.pid, started))
    }

    /// Remove the request while it is still ours.
    pub fn clear(&self) {
        clear_stop_request(&self.file, &self.text);
    }
}

/// How `reset` stopped the helper.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperStop {
    /// It stopped when asked.
    Exited,
    /// It was still running after the grace and was stopped hard.
    Killed,
    /// Not stopped: it was no longer the process asked (a recycled pid), or the hard stop failed.
    NotStopped,
}

/// Ask the helper `pid` to stop, wait up to [`STOP_GRACE`] for it to let go of `watchdog.lock` (held for its
/// whole life; the OS lets go however it ends), then stop it hard if it is still the process asked, and wait
/// up to 2 s more for it to be gone. For a caller that may wait (`reset`, Nomo Desktop); never a hook.
#[cfg(windows)]
pub fn stop_helper_and_wait(pidfile_path: &Path, pid: Pid) -> HelperStop {
    wait_for_stop(
        pidfile_path,
        &StopRequest::send(stop_request_path(pidfile_path), pid),
    )
}

/// [`stop_helper_and_wait`] pinned to the process that started at `started` ([`StopRequest::send_if_started`]):
/// `None`, with nothing sent, when `pid` no longer runs it.
#[cfg(windows)]
pub fn stop_helper_started_and_wait(
    pidfile_path: &Path,
    pid: Pid,
    started: crate::base::clock::UnixSeconds,
) -> Option<HelperStop> {
    let request = StopRequest::send_if_started(stop_request_path(pidfile_path), pid, started)?;
    Some(wait_for_stop(pidfile_path, &request))
}

/// The wait and the hard stop of [`stop_helper_and_wait`], for a request already sent.
#[cfg(windows)]
fn wait_for_stop(pidfile_path: &Path, request: &StopRequest) -> HelperStop {
    // One thread blocked in the OS on the helper's lock. Created if missing, as the helper does; a helper
    // without the lock (the wait ends at once) is caught by the check that it is really gone. After a failed
    // wait the thread stays blocked until the helper ends, however it ends: in a short-lived command (`reset`)
    // until it exits, in Nomo Desktop (one per hand-off that ended `NotStopped`) until the helper is gone. It
    // never wakes before that, so it costs a parked thread, never CPU.
    let (tell, lock_free) = std::sync::mpsc::channel();
    let waiting = open_lock_file(&instance_lock_path(pidfile_path), true).and_then(|lock| {
        std::thread::Builder::new()
            .name("nomo-stop-wait".to_owned())
            .spawn(move || {
                if lock.lock_shared().is_ok() {
                    let _ = tell.send(());
                }
            })
    });
    let mut lock_free = waiting.ok().map(|_| lock_free);
    let mut gone_within = |grace: Duration| {
        let deadline = std::time::Instant::now() + grace;
        if let Some(rx) = &lock_free {
            match rx.recv_timeout(grace) {
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return !request.still_running(),
                // Free: gone, unless it never held the lock. Disconnected: the lock wait failed.
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => lock_free = None,
            }
        }
        // ponytail: 50 ms checks of a bounded wait, only when the lock cannot tell (no lock, or a failed
        // wait); a wait on the process handle needs `unsafe`.
        while request.still_running() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    };
    let outcome = if gone_within(STOP_GRACE) {
        HelperStop::Exited
    } else if request.terminate_if_same() {
        // Killed even if it takes longer than this to finish exiting.
        let _ = gone_within(Duration::from_secs(2));
        HelperStop::Killed
    } else {
        HelperStop::NotStopped
    };
    request.clear();
    outcome
}

/// How long a new helper on Unix waits for an outranked incumbent to let go of `watchdog.lock` as it exits
/// (its signal handler runs work in flight on to the pause, at most 250 ms). A bound, not a poll: the wait is
/// one blocked thread the OS wakes.
#[cfg(unix)]
const INSTANCE_LOCK_WAIT: Duration = Duration::from_secs(2);

/// The helper's lock on Unix, taken WITHOUT changing the takeover (D91): free (the normal case: an outranked
/// 2.5.8+ incumbent let go as it exited, an older one never held it) → `Ok(Some)`. Still held by an incumbent
/// that has not exited yet → one thread blocks on it ([`lock_in_thread`]) and this waits up to
/// [`INSTANCE_LOCK_WAIT`] for it (`Ok(None)`: the thread holds it, or will once the incumbent is gone).
///
/// # Errors
///
/// Why the lock could not be opened or taken (no `flock` on this filesystem, an unopenable file).
#[cfg(unix)]
async fn take_instance_lock(path: &Path) -> Result<Option<std::fs::File>, String> {
    let file = open_lock_file(path, true).map_err(|e| format!("open: {}", e.kind()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => {
            let (tell, held) = tokio::sync::oneshot::channel();
            lock_in_thread(file, move || {
                let _ = tell.send(());
            })
            .map_err(|e| format!("thread: {}", e.kind()))?;
            match tokio::time::timeout(INSTANCE_LOCK_WAIT, held).await {
                Ok(Ok(())) => Ok(None),
                Ok(Err(_)) => Err("lock failed".to_owned()),
                Err(_) => Err("still held by the helper before".to_owned()),
            }
        }
        Err(std::fs::TryLockError::Error(e)) => Err(format!("lock: {}", e.kind())),
    }
}

/// Block on `file`'s exclusive lock in a thread of its own, which keeps it for the rest of the process's life
/// (no polling: the OS wakes it when the holder lets go), and call `held` once it is ours. `held` is never
/// called when the lock call fails. Unix and Windows alike (`flock`, `LockFileEx`).
///
/// # Errors
///
/// The thread could not be started.
pub fn lock_in_thread(
    file: std::fs::File,
    held: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("nomo-lock-holder".to_owned())
        .spawn(move || {
            if file.lock().is_ok() {
                held();
                // Held by this parked thread until the process ends; `park` can wake spuriously.
                loop {
                    std::thread::park();
                }
            }
        })?;
    Ok(())
}

/// A same-build helper Nomo Desktop started gives way once to one started by anyone else (NOM-338): it runs in
/// the login session's environment, a hook's in the user's shell environment.
fn gives_way(holder_from_desktop: bool, me_desktop: bool) -> bool {
    holder_from_desktop && !me_desktop
}

/// Is a same-version helper of ANOTHER build replaced? Only by Nomo Desktop, and only one a Nomo Desktop started
/// (an older Desktop build's, left after an update): a running helper of another build is otherwise kept, whoever
/// asks ([`ensure_decision`]), so two builds of one version never take turns.
fn rebuild_replaces(holder_from_desktop: bool, me_desktop: bool) -> bool {
    holder_from_desktop && me_desktop
}

/// Does the pidfile name a helper of this very build (same version, builds not both known and different)?
pub(crate) fn is_this_build(holder: &Pidfile) -> bool {
    holder.version.as_deref() == Some(PLUGIN_VERSION)
        && !build_differs(holder.build.as_deref(), Some(BUILD_STAMP))
}

/// Does the live helper this pidfile names keep the slot from this build? Same version and build, or a NEWER
/// version: a live newer helper is never overthrown (2.5.3), highest version wins, as in [`ensure_helper`].
/// But a same-build helper Nomo Desktop started gives way to one that Desktop did not (`me_desktop` false), as
/// [`ensure_decision`] says, and a same-version helper of another build keeps it unless both are Nomo Desktop's
/// ([`rebuild_replaces`]). Nomo Desktop's own slot takes the plain rule instead ([`companion_keeps_slot`]).
pub(crate) fn keeps_slot(holder: &Pidfile, me_desktop: bool) -> bool {
    keeps_slot_from(holder, PLUGIN_VERSION, BUILD_STAMP, me_desktop)
}

/// [`keeps_slot`] for any build (pure, for the tests).
fn keeps_slot_from(holder: &Pidfile, my_version: &str, my_build: &str, me_desktop: bool) -> bool {
    let Some(version) = holder.version.as_deref() else {
        return false;
    };
    if version != my_version {
        version_outranks(version, Some(my_version))
    } else if build_differs(holder.build.as_deref(), Some(my_build)) {
        !rebuild_replaces(holder.from_desktop, me_desktop)
    } else {
        !gives_way(holder.from_desktop, me_desktop)
    }
}

/// Does the live Nomo Desktop this `companion.pid` names keep its slot from this build? This build or a newer
/// version: a same-version update (another build) takes over the running one ([`crate::desktop::claim_companion`]).
pub(crate) fn companion_keeps_slot(holder: &Pidfile) -> bool {
    is_this_build(holder)
        || holder
            .version
            .as_deref()
            .is_some_and(|v| version_outranks(v, Some(PLUGIN_VERSION)))
}

/// Our pidfile, written with the umask's mode, atomically, as today; with the fourth word when Nomo Desktop
/// started us (a build stamp always comes first, so the word can never be read as one).
fn write_own_pidfile(pidfile_path: &Path, from_desktop: bool) -> std::io::Result<()> {
    let mut text = format_pidfile(Pid::current(), PLUGIN_VERSION, Some(BUILD_STAMP));
    if from_desktop && !BUILD_STAMP.is_empty() {
        text.push(' ');
        text.push_str(FROM_DESKTOP);
    }
    fsx::atomic_write(pidfile_path, text.as_bytes(), None)
}

/// How long a new helper on Windows waits for an outranked incumbent to leave: it is asked to stop at once,
/// stopped hard after [`STOP_GRACE`], and the OS lets go of its lock as it ends. Past this the new helper
/// exits; the next hook starts a helper that finds the lock free.
#[cfg(windows)]
const WINDOWS_TAKEOVER_WAIT: Duration = Duration::from_secs(15);

/// [`claim_single_instance`] on Windows. ONE TAKEOVER STORY on both platforms: the slot decision is the same
/// ([`keeps_slot`] on a live pidfile holder, by process facts), and an outranked helper is taken over by our
/// claim in the pidfile, which it sees at its next iteration and leaves (D91). What Windows adds is EXCLUSION
/// while that happens: an OS lock on `watchdog.lock` beside the pidfile, held for the helper's whole life and
/// let go by the OS when the process ends, crash included. So the new helper does no work until the old one is
/// gone (where Unix lets the two overlap for a moment, the session locks' case), and two helpers started at
/// once can never both run. Lock free: no helper runs, so it is ours; write the pidfile. Lock held: a live
/// keeper means exit at once; otherwise claim, and wait for the lock within [`WINDOWS_TAKEOVER_WAIT`].
///
/// The wait polls nothing (NOM-328): one thread blocks on the lock ([`lock_in_thread`]), the state folder's
/// doorbell rings on every pidfile write, and a timer fires once at [`STOP_GRACE`]. The outranked helper is
/// ASKED to stop ([`StopRequest`]), so it leaves within moments, and is stopped hard only if it is still there
/// at the grace. On each ring the pidfile is read again: two helpers started at once can both find no pidfile,
/// and the one holding the lock may write its pidfile AFTER our claim. It keeps the slot then, and this one
/// leaves at once (NOM-328's twin-start test). With no doorbell that case waits out the takeover wait.
#[cfg(windows)]
pub async fn claim_single_instance(
    pidfile_path: &Path,
    from_desktop: bool,
) -> Option<InstanceClaim> {
    use crate::base::watch::{Files, FolderWatch};
    use std::sync::Arc;

    let lock = open_lock_file(&instance_lock_path(pidfile_path), true).ok()?;
    match lock.try_lock() {
        Ok(()) => {
            write_own_pidfile(pidfile_path, from_desktop).ok()?;
            return Some(InstanceClaim {
                _lock: Some(lock),
                lock_problem: None,
            });
        }
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(_)) => return None,
    }
    let live_holder =
        || read_pidfile(pidfile_path).filter(|h| h.pid != Pid::current() && holder_is_live(h));
    let holder = live_holder();
    if holder.as_ref().is_some_and(|h| keeps_slot(h, from_desktop)) {
        return None;
    }
    // The doorbell first, so no pidfile write after our claim goes unseen.
    let bell = Arc::new(tokio::sync::Notify::new());
    let watch = pidfile_path.parent().and_then(|root| {
        let bell = Arc::clone(&bell);
        FolderWatch::new(root, Files::FolderOnly, move || bell.notify_one())
    });
    write_own_pidfile(pidfile_path, from_desktop).ok()?;
    let request = holder.map(|h| StopRequest::send(stop_request_path(pidfile_path), h.pid));
    let (tell, held) = tokio::sync::oneshot::channel();
    let ours = lock_in_thread(lock, move || {
        let _ = tell.send(());
    })
    .is_ok()
        && async {
            let grace = tokio::time::sleep(STOP_GRACE);
            let give_up = tokio::time::sleep(WINDOWS_TAKEOVER_WAIT);
            tokio::pin!(grace, give_up, held);
            let mut graced = false;
            loop {
                tokio::select! {
                    biased;
                    got = &mut held => return got.is_ok(),
                    () = bell.notified(), if watch.is_some() => {
                        if live_holder().is_some_and(|h| keeps_slot(&h, from_desktop)) {
                            return false;
                        }
                    }
                    () = &mut grace, if !graced => {
                        graced = true;
                        if let Some(request) = &request {
                            let _ = request.terminate_if_same();
                        }
                    }
                    () = &mut give_up => return false,
                }
            }
        }
        .await;
    if let Some(request) = &request {
        request.clear();
    }
    if !ours {
        return None;
    }
    write_own_pidfile(pidfile_path, from_desktop).ok()?;
    // The lock is held by `lock_in_thread`'s thread for the rest of the process's life.
    Some(InstanceClaim {
        _lock: None,
        lock_problem: None,
    })
}

/// A lock file (the helper's `watchdog.lock`, Nomo Desktop's `companion.lock`): made if missing when `create`
/// (0600 on Unix), never opened through a link or junction, a FIFO cannot hang the open, and only a regular
/// file. On Windows shared for reading and writing but NOT for deletion: while a process holds it nobody can
/// delete or rename it away, which would let a second process lock a fresh file of the same name. (On Unix a
/// lock follows the open file, not the name; the state folder is 0700, so only this user could do that.)
///
/// # Errors
///
/// The open's I/O error, or `InvalidInput` for anything but a regular file.
pub fn open_lock_file(path: &Path, create: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(fsx::MODE_OWNER_ONLY);
    }
    let file = fsx::refuse_links_and_fifos(&mut options).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || fsx::is_link(&meta) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// `isRightfulWatchdogOwner`: does the pidfile still name THIS process and version? Missing or unreadable
/// means nobody may keep sweeping. Checked before every iteration: a newer build, `reset`, `unpair` or a
/// racing spawn can replace the claim while we sleep.
pub fn is_rightful_owner(pidfile_path: &Path) -> bool {
    read_pidfile(pidfile_path)
        .is_some_and(|h| h.pid == Pid::current() && h.version.as_deref() == Some(PLUGIN_VERSION))
}

/// `successorHoldsPidfile`: does ANOTHER live helper hold the pidfile now?
pub fn successor_holds_pidfile(pidfile_path: &Path) -> bool {
    read_pidfile(pidfile_path).is_some_and(|h| h.pid != Pid::current() && holder_is_live(&h))
}

/// `releaseSingleInstance`: remove the pidfile only while it still names us, so a successor's claim is
/// never stomped.
pub fn release_single_instance(pidfile_path: &Path) {
    if read_pidfile(pidfile_path).is_some_and(|h| h.pid == Pid::current()) {
        fsx::remove_if_present(pidfile_path);
    }
}

#[cfg(test)]
// Unix only: Unix programs (`/bin/sleep`, `/bin/sh`) stand in for helpers here. The two-process case at the
// end runs everywhere.
#[cfg(unix)]
mod tests {
    use super::*;

    /// A long-lived child never carries the install hashes `nomo setup` was handed (Windows' and the Mac app's).
    #[test]
    fn detached_children_drop_the_install_hashes() {
        let command = detached_command(Path::new("/bin/true"), &[]);
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_owned())
            .collect();
        for var in [
            crate::setup::windows::HASHES_VAR,
            crate::setup::macos_app::HASH_VAR,
        ] {
            assert!(removed.iter().any(|k| k == var), "{var}");
        }
    }
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn pidfile_vectors() {
        for r in rows("m2-pidfile.json") {
            let name = str_at(&r, "/name");
            if name.starts_with("format") {
                let pid = Pid(u32::try_from(r["input"]["pid"].as_u64().unwrap()).unwrap());
                assert_eq!(
                    format_pidfile(
                        pid,
                        str_at(&r, "/input/version"),
                        r["input"]["build"].as_str()
                    ),
                    str_at(&r, "/expected/text"),
                    "{name}"
                );
            } else {
                let got =
                    parse_pidfile(str_at(&r, "/input/raw")).map_or(serde_json::Value::Null, |p| {
                        let mut v = serde_json::json!({ "pid": p.pid.0 });
                        if let Some(x) = p.version {
                            v["version"] = x.into();
                        }
                        if let Some(x) = p.build {
                            v["build"] = x.into();
                        }
                        v
                    });
                assert_eq!(got, r["expected"]["parsed"], "{name}");
            }
        }
    }

    #[test]
    fn the_eviction_matrix() {
        let live = |version, build| Holder::Live {
            pid: Pid(9),
            version,
            build,
            from_desktop: false,
        };
        let confirmed = |v: Option<&str>| EnsureDecision::Confirmed {
            pid: Pid(9),
            version: v.map(str::to_owned),
        };
        let evict = EnsureDecision::Spawn {
            evict: Some(Pid(9)),
        };
        assert_eq!(
            ensure_decision(Holder::Absent, "2.5.4", Some("b"), false),
            EnsureDecision::Spawn { evict: None }
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), Some("b")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.4"))
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), None), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.4")),
            "unknown build: version rule only"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), Some("a")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.4")),
            "same version, rebuilt: kept (only Desktop replaces Desktop's, see the mixed-build matrix)"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.3"), Some("a")), "2.5.4", Some("b"), false),
            evict,
            "older TypeScript helper is replaced"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.5"), Some("a")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.5")),
            "a newer helper is left alone"
        );
        assert_eq!(
            ensure_decision(live(Some("junk"), None), "2.5.4", None, false),
            confirmed(Some("junk")),
            "unparseable: never evict"
        );
        assert_eq!(
            ensure_decision(live(None, None), "2.5.4", None, false),
            evict,
            "bare pid = older"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), None), "0.0.0-dev", None, false),
            confirmed(Some("2.5.4")),
            "a dev build never evicts a release"
        );
        // NOM-338: a same-build helper Nomo Desktop started gives way ONCE to a hook's, never the reverse, and
        // never across versions: an older one is evicted anyway, a newer one is still left alone.
        let desktop = |version, build| Holder::Live {
            pid: Pid(9),
            version,
            build,
            from_desktop: true,
        };
        assert_eq!(
            ensure_decision(desktop(Some("2.5.4"), Some("b")), "2.5.4", Some("b"), false),
            evict,
            "a hook replaces a same-build helper Nomo Desktop started"
        );
        assert_eq!(
            ensure_decision(desktop(Some("2.5.4"), Some("b")), "2.5.4", Some("b"), true),
            confirmed(Some("2.5.4")),
            "Nomo Desktop keeps its own"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), Some("b")), "2.5.4", Some("b"), true),
            confirmed(Some("2.5.4")),
            "and keeps a hook's: no back and forth"
        );
        assert_eq!(
            ensure_decision(desktop(Some("2.5.5"), Some("a")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.5")),
            "a newer one is left alone, whoever started it"
        );
    }

    /// 2.5.8 PC churn: the same version on another build stays when the other side of the Desktop line started it,
    /// and is still replaced from its own side.
    #[test]
    fn the_eviction_matrix_for_mixed_builds() {
        let holder = |version, build, from_desktop| Holder::Live {
            pid: Pid(9),
            version,
            build,
            from_desktop,
        };
        let live = |version, build| holder(version, build, false);
        let desktop = |version, build| holder(version, build, true);
        let confirmed = |v: Option<&str>| EnsureDecision::Confirmed {
            pid: Pid(9),
            version: v.map(str::to_owned),
        };
        let evict = EnsureDecision::Spawn {
            evict: Some(Pid(9)),
        };
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), Some("a")), "2.5.4", Some("b"), true),
            confirmed(Some("2.5.4")),
            "Nomo Desktop never fights a hook's helper of another build"
        );
        assert_eq!(
            ensure_decision(desktop(Some("2.5.4"), Some("a")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.4")),
            "a hook of another build never fights Nomo Desktop's helper"
        );
        assert_eq!(
            ensure_decision(live(Some("2.5.4"), Some("a")), "2.5.4", Some("b"), false),
            confirmed(Some("2.5.4")),
            "nor a hook's (Claude Code's cache against ~/.nomo's OpenCode bridge or Cursor hook)"
        );
        assert_eq!(
            ensure_decision(desktop(Some("2.5.4"), Some("a")), "2.5.4", Some("b"), true),
            evict,
            "Nomo Desktop replaces a helper an older Nomo Desktop build left"
        );
        assert_eq!(
            ensure_decision(desktop(Some("2.5.3"), Some("b")), "2.5.4", Some("b"), false),
            evict,
            "an older version is replaced, whoever started it"
        );
    }

    /// The helper's own claim takes the same rule as [`ensure_decision`], from both sides of the Desktop line; Nomo
    /// Desktop's own slot keeps the plain rule (a same-version update takes over).
    #[test]
    fn the_slot_rule_for_mixed_builds() {
        let pf = |version: &str, build: &str, from_desktop| Pidfile {
            pid: Pid(9),
            version: Some(version.to_owned()),
            build: Some(build.to_owned()),
            from_desktop,
        };
        let keeps =
            |holder: &Pidfile, me_desktop| keeps_slot_from(holder, "2.5.8", "new", me_desktop);
        // This build: Desktop's own gives way once to a hook's (NOM-338), never the reverse.
        assert!(keeps(&pf("2.5.8", "new", true), true));
        assert!(!keeps(&pf("2.5.8", "new", true), false));
        assert!(
            keeps(&pf("2.5.8", "new", false), true) && keeps(&pf("2.5.8", "new", false), false)
        );
        // Another build: kept, except by Desktop from an older Desktop's.
        assert!(
            keeps(&pf("2.5.8", "old", false), true),
            "Desktop's helper leaves a hook's"
        );
        assert!(
            keeps(&pf("2.5.8", "old", true), false),
            "a hook's helper leaves Desktop's"
        );
        assert!(
            keeps(&pf("2.5.8", "old", false), false),
            "a hook's helper leaves another plugin copy's"
        );
        assert!(
            !keeps(&pf("2.5.8", "old", true), true),
            "Desktop replaces an older Desktop's"
        );
        // Versions: newer kept, older replaced, whoever started it; a bare pid is older.
        for side in [true, false] {
            assert!(keeps(&pf("2.5.9", "x", !side), side));
            assert!(!keeps(&pf("2.5.7", "x", !side), side));
        }
        let bare = Pidfile {
            version: None,
            build: None,
            ..pf("2.5.8", "new", false)
        };
        assert!(!keeps(&bare, true) && !keeps(&bare, false));
        // Nomo Desktop itself: this build or newer keeps it, another build of this version does not.
        let companion = |version: &str, build: &str| pf(version, build, false);
        assert!(companion_keeps_slot(&companion(
            PLUGIN_VERSION,
            BUILD_STAMP
        )));
        assert!(!companion_keeps_slot(&companion(PLUGIN_VERSION, "other")));
        assert!(
            !companion_keeps_slot(&companion("0", BUILD_STAMP)),
            "an older version"
        );
    }

    /// The 2.5.8 PC loop, replayed: a SHIPPED hook build of the same version (which evicts every other build, Desktop's
    /// helper included) against this build, each acting on every turn. This build is Nomo Desktop's keeper (the PC),
    /// or a plugin-side caller from `~/.nomo` (OpenCode's bridge, a Cursor hook). Before the fix every turn replaced
    /// the helper; now the shipped hook's helper replaces this build's once and stays.
    #[test]
    fn a_shipped_hook_of_another_build_and_this_build_settle() {
        // The rule every shipped 2.5.8 build before this one runs (`ensure_decision` as it was).
        let shipped_hook = |holder: Holder<'_>| match holder {
            Holder::Absent => true,
            Holder::Live {
                version,
                build,
                from_desktop,
                ..
            } => {
                let same_version = version == Some("2.5.8");
                let same_build = same_version && !build_differs(build, Some("old"));
                !(same_build && !gives_way(from_desktop, false)
                    || !same_version && !version_outranks("2.5.8", version))
            }
        };
        let holder = |(build, from_desktop): (&'static str, bool)| Holder::Live {
            pid: Pid(9),
            version: Some("2.5.8"),
            build: Some(build),
            from_desktop,
        };
        for me_desktop in [true, false] {
            // (build, started by Nomo Desktop) of the running helper: this build's to begin with.
            let mut running = ("new", me_desktop);
            let mut replaced = 0;
            for _ in 0..20 {
                if shipped_hook(holder(running)) {
                    running = ("old", false);
                    replaced += 1;
                }
                let mine = ensure_decision(holder(running), "2.5.8", Some("new"), me_desktop);
                if matches!(mine, EnsureDecision::Spawn { .. }) {
                    running = ("new", me_desktop);
                    replaced += 1;
                }
                // The helper this build would start claims by the same rule: it never takes the slot either.
                assert!(keeps_slot_from(
                    &Pidfile {
                        pid: Pid(9),
                        version: Some("2.5.8".to_owned()),
                        build: Some(running.0.to_owned()),
                        from_desktop: running.1,
                    },
                    "2.5.8",
                    "new",
                    me_desktop
                ));
            }
            assert_eq!((running, replaced), (("old", false), 1), "{me_desktop}");
        }
    }

    #[test]
    fn holder_identity_from_the_kernel() {
        let me = procs::process(Pid::current()).unwrap().euid;
        let file = |pid| Pidfile {
            pid: Pid(pid),
            version: Some("2.5.4".into()),
            build: None,
            from_desktop: false,
        };
        // Another user's process (launchd, root) is absent: its argv cannot be read, so it is not ours.
        assert_eq!(holder(&file(1), me), Holder::Absent);
        // Our own live process whose argv lacks cc-watchdog: a recycled pid.
        assert_eq!(holder(&file(std::process::id()), me), Holder::Absent);
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 5; true", "nomo", "cc-watchdog"])
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let pidfile = file(pid);
        let live = holder(&pidfile, me);
        let as_other_user = holder(&pidfile, me + 1);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            live,
            Holder::Live {
                pid: Pid(pid),
                version: Some("2.5.4"),
                build: None,
                from_desktop: false,
            }
        );
        assert_eq!(
            as_other_user,
            Holder::Absent,
            "a holder of a different uid is absent"
        );
        assert_eq!(
            holder(&file(pid), me),
            Holder::Absent,
            "gone after it exits"
        );
    }

    /// A live helper-named process (argv[0] ends in `cc-watchdog`) holding `watchdog.pid` with no version
    /// (older than any build), for the takeover tests.
    fn outranked_incumbent(dir: &Path) -> (std::process::Child, std::path::PathBuf) {
        let link = dir.join("cc-watchdog");
        std::os::unix::fs::symlink("/bin/sleep", &link).unwrap();
        let child = std::process::Command::new(&link).arg("30").spawn().unwrap();
        let pidfile = dir.join("watchdog.pid");
        std::fs::write(&pidfile, child.id().to_string()).unwrap();
        (child, pidfile)
    }

    /// D91: the incumbent's release reads the pidfile, then unlinks it, here 200 ms apart. A claim written
    /// in between is unlinked with it; the takeover must wait for the release.
    #[tokio::test(flavor = "current_thread")]
    async fn a_takeover_waits_for_the_outranked_incumbent_to_release() {
        let dir = crate::base::fsx::testdir::TestDir::new("claim-takeover");
        let (mut old, pidfile) = outranked_incumbent(dir.path());
        assert!(read_pidfile(&pidfile).is_some_and(|h| h.pid.0 == old.id()));
        let release = {
            let pidfile = pidfile.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                std::fs::remove_file(&pidfile).unwrap();
            })
        };
        let t0 = std::time::Instant::now();
        assert!(claim_single_instance(&pidfile, false).await.is_some());
        release.join().unwrap();
        assert!(
            t0.elapsed() >= Duration::from_millis(200),
            "claimed before the release"
        );
        assert!(
            is_rightful_owner(&pidfile),
            "the claim survived the release"
        );
        old.kill().unwrap();
        old.wait().unwrap();
    }

    /// An incumbent that never lets go is taken over at the bound, as before D91.
    #[tokio::test(flavor = "current_thread")]
    async fn an_incumbent_that_never_releases_is_taken_over_at_the_bound() {
        let dir = crate::base::fsx::testdir::TestDir::new("claim-bound");
        let (mut old, pidfile) = outranked_incumbent(dir.path());
        let t0 = std::time::Instant::now();
        assert!(claim_single_instance(&pidfile, false).await.is_some());
        assert!(t0.elapsed() >= TAKEOVER_WAIT);
        assert!(is_rightful_owner(&pidfile));
        old.kill().unwrap();
        old.wait().unwrap();
    }

    /// The fourth word marks a Desktop-started helper; every older reader's three words are untouched, and a
    /// word in the build's place is never read as the mark.
    #[test]
    fn the_desktop_word_in_the_pidfile() {
        let parsed = parse_pidfile("42 2.5.8 abc123 desktop").unwrap();
        assert_eq!(
            (
                parsed.version.as_deref(),
                parsed.build.as_deref(),
                parsed.from_desktop
            ),
            (Some("2.5.8"), Some("abc123"), true)
        );
        assert!(!parse_pidfile("42 2.5.8 abc123").unwrap().from_desktop);
        assert!(!parse_pidfile("42 2.5.8 desktop").unwrap().from_desktop);
        assert!(!parse_pidfile("42 2.5.8 abc123 other").unwrap().from_desktop);
        let dir = crate::base::fsx::testdir::TestDir::new("pidfile-desktop");
        let pidfile = dir.path().join("watchdog.pid");
        write_own_pidfile(&pidfile, true).unwrap();
        let mine = read_pidfile(&pidfile).unwrap();
        assert!(mine.from_desktop && mine.pid == Pid::current());
        assert!(keeps_slot(&mine, true), "Desktop keeps its own");
        assert!(!keeps_slot(&mine, false), "a hook's helper takes it over");
        write_own_pidfile(&pidfile, false).unwrap();
        let hooks = read_pidfile(&pidfile).unwrap();
        assert!(!hooks.from_desktop);
        assert!(keeps_slot(&hooks, true) && keeps_slot(&hooks, false));
    }

    /// The lock an exiting incumbent still holds (NOM-338): the new helper's thread blocks on it and keeps it
    /// once the incumbent lets go, with no polling; the claim waits for that within its bound.
    #[tokio::test(flavor = "current_thread")]
    async fn the_lock_is_handed_over_when_the_incumbent_lets_go() {
        let dir = crate::base::fsx::testdir::TestDir::new("lock-handover");
        let path = dir.path().join("watchdog.lock");
        let incumbent = open_lock_file(&path, true).unwrap();
        incumbent.lock().unwrap();
        let held_elsewhere = || {
            matches!(
                open_lock_file(&path, false).unwrap().try_lock_shared(),
                Err(std::fs::TryLockError::WouldBlock)
            )
        };
        // Still held at the bound: the claim goes on without it, and the thread waits on.
        let (tell, heard) = std::sync::mpsc::channel();
        lock_in_thread(open_lock_file(&path, true).unwrap(), move || {
            let _ = tell.send(());
        })
        .unwrap();
        assert!(
            heard.try_recv().is_err(),
            "taken while the incumbent held it"
        );
        drop(incumbent);
        heard.recv().unwrap();
        assert!(
            held_elsewhere(),
            "the thread keeps the lock after taking it"
        );

        // The claim's own wait: the incumbent exits inside the bound, the lock is ours.
        let path2 = dir.path().join("second.lock");
        let incumbent = open_lock_file(&path2, true).unwrap();
        incumbent.lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(incumbent);
        });
        assert!(
            matches!(take_instance_lock(&path2).await, Ok(None)),
            "taken by the thread"
        );
        release.join().unwrap();
        assert!(matches!(
            open_lock_file(&path2, false).unwrap().try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        // Free from the start: held by the claim itself.
        let path3 = dir.path().join("third.lock");
        assert!(matches!(take_instance_lock(&path3).await, Ok(Some(_))));
    }

    /// Lock first, pidfile second (NOM-338): Nomo Desktop wakes on the pidfile's rename and then waits on the
    /// lock, so the pidfile must never appear before the lock is held.
    #[tokio::test(flavor = "current_thread")]
    async fn the_pidfile_appears_only_once_the_lock_is_held() {
        let dir = crate::base::fsx::testdir::TestDir::new("lock-then-pidfile");
        let pidfile = dir.path().join("watchdog.pid");
        let lock = instance_lock_path(&pidfile);
        let watcher = {
            let (pidfile, lock) = (pidfile.clone(), lock.clone());
            std::thread::spawn(move || {
                while !pidfile.exists() {
                    std::thread::yield_now();
                }
                matches!(
                    open_lock_file(&lock, true).unwrap().try_lock_shared(),
                    Err(std::fs::TryLockError::WouldBlock)
                )
            })
        };
        let claim = claim_single_instance(&pidfile, false).await;
        assert!(claim.is_some());
        assert!(
            watcher.join().unwrap(),
            "the pidfile showed before the lock"
        );
    }

    #[test]
    fn helper_identity_is_a_substring_test() {
        assert!(is_helper_command(
            "/usr/local/bin/bun --config=/dev/null /p/dist/cc-watchdog.mjs"
        ));
        assert!(is_helper_command("/p/plugin/bin/nomo-darwin cc-watchdog"));
        assert!(!is_helper_command(
            "/p/plugin/bin/nomo-darwin opencode-bridge"
        ));
    }

    /// WDB-84: `successorHoldsPidfile` is true only for ANOTHER live helper: a pidfile naming this very
    /// process is never a successor, a live process whose argv carries `cc-watchdog` is, and a dead pid or
    /// a missing pidfile is not.
    #[test]
    fn only_another_live_helper_is_a_successor() {
        use crate::base::fsx::testdir::TestDir;
        let dir = TestDir::new("successor");
        let pidfile = dir.path().join("watchdog.pid");
        let holds = |pid: u32| {
            std::fs::write(&pidfile, format_pidfile(Pid(pid), "2.5.4", None)).unwrap();
            successor_holds_pidfile(&pidfile)
        };
        assert!(!successor_holds_pidfile(&pidfile), "no pidfile");
        assert!(!holds(std::process::id()), "the pidfile names us");
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 5; true", "nomo", "cc-watchdog"])
            .spawn()
            .unwrap();
        let pid = child.id();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let live = holds(pid);
        let _ = child.kill();
        let _ = child.wait();
        assert!(live, "another live cc-watchdog");
        assert!(!holds(pid), "the same pid once it is dead");
    }
}

/// The helper's single instance across two PROCESSES (NOM-326), on every platform: on Unix the pidfile and
/// the kernel's process facts, on Windows the OS lock. The other process is this test binary run again; its
/// argv carries `cc-watchdog` (an extra test-name filter that matches nothing), so on Unix it reads as a helper.
#[cfg(test)]
mod across_processes {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::process::{Child, Command, Stdio};

    /// A process to stop: any long-running program will do.
    fn sleeper() -> Child {
        #[cfg(unix)]
        let mut command = Command::new("sleep");
        #[cfg(unix)]
        command.arg("30");
        #[cfg(windows)]
        let mut command = Command::new("ping");
        #[cfg(windows)]
        command.args(["-n", "30", "127.0.0.1"]);
        command.stdout(Stdio::null()).spawn().unwrap()
    }

    /// A hard stop hits only the very process asked: its pid with the start time read as the request went
    /// out. Never one with another start time (a recycled pid), never one whose start time was unknown. The
    /// request is removed only while it is still ours.
    #[test]
    fn a_hard_stop_hits_only_the_process_asked() {
        let dir = TestDir::new("stop-request");
        let file = dir.path().join("watchdog.stop");
        let mut child = sleeper();
        let pid = Pid(child.id());
        let asked = StopRequest::send(file.clone(), pid);
        assert!(asked.started.is_some());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            stop_request_text(pid)
        );
        assert!(stop_requested(&file, &stop_request_text(pid)));

        let other = |started| StopRequest {
            file: file.clone(),
            pid,
            started,
            text: String::new(),
        };
        assert!(!other(None).terminate_if_same(), "start time unknown");
        let recycled = other(
            asked
                .started
                .map(|s| crate::base::clock::UnixSeconds(s.0 - 100)),
        );
        assert!(!recycled.still_running());
        assert!(!recycled.terminate_if_same());
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            child.try_wait().unwrap().is_none(),
            "the wrong process was stopped"
        );

        assert!(asked.still_running());
        assert!(asked.terminate_if_same());
        child.wait().unwrap();
        assert!(!asked.still_running());

        // Cleared only while it is still ours.
        std::fs::write(&file, "1 2").unwrap();
        asked.clear();
        assert!(file.exists(), "removed another process's request");
        std::fs::write(&file, &asked.text).unwrap();
        asked.clear();
        assert!(!file.exists());
    }

    /// A request pinned to a start time goes out only while the pid still runs the process that started then:
    /// with another start time (a recycled pid) nothing is written.
    #[cfg(windows)]
    #[test]
    fn a_pinned_request_goes_only_to_the_process_that_started_then() {
        let dir = TestDir::new("stop-pinned");
        let file = dir.path().join("watchdog.stop");
        let me = Pid::current();
        let started = started_at(me).unwrap();
        let recycled = crate::base::clock::UnixSeconds(started.0 - 100);
        assert!(StopRequest::send_if_started(file.clone(), me, recycled).is_none());
        assert!(!file.exists(), "a request went to another process");

        let asked = StopRequest::send_if_started(file.clone(), me, started).unwrap();
        assert!(stop_requested(&file, &stop_request_text(me)));
        asked.clear();
        assert!(!file.exists());
    }

    const INCUMBENT: &str = "NOMO_TEST_HELPER_INCUMBENT";
    const CLAIMED: &str = "nomo-test-helper-claimed";
    const TEST: &str = "helper::ownership::across_processes::one_helper_across_processes";

    /// The other process: claim the slot, say so, then hold it. `same` keeps the slot until stdin closes; `old`
    /// first rewrites the pidfile as a bare pid (an older helper) and leaves once a successor's claim replaced it.
    async fn incumbent(pidfile: &Path, kind: &str) {
        let claim = claim_single_instance(pidfile, false).await;
        assert!(claim.is_some(), "the incumbent's claim");
        if kind == "old" {
            std::fs::write(pidfile, Pid::current().0.to_string()).unwrap();
        }
        let mut out = std::io::stdout();
        out.write_all(format!("\n{CLAIMED}\n").as_bytes()).unwrap();
        out.flush().unwrap();
        if kind == "old" {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while read_pidfile(pidfile).is_some_and(|h| h.pid == Pid::current()) {
                assert!(std::time::Instant::now() < deadline, "never taken over");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } else {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            release_single_instance(pidfile);
        }
        // The claim (on Windows the lock) is let go here, as the process ends.
    }

    fn start_incumbent(pidfile: &Path, kind: &str) -> Child {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                TEST,
                "cc-watchdog",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(INCUMBENT, format!("{kind}:{}", pidfile.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(
            lines.any(|l| l.is_ok_and(|l| l == CLAIMED)),
            "the incumbent never claimed"
        );
        // Keep reading what it prints after (the test harness's lines): a closed pipe would fail its writes.
        std::thread::spawn(move || lines.for_each(drop));
        child
    }

    #[tokio::test(flavor = "current_thread")]
    async fn one_helper_across_processes() {
        if let Some(spec) = crate::base::paths::process_env(INCUMBENT) {
            let (kind, pidfile) = spec.split_once(':').unwrap();
            incumbent(Path::new(pidfile), kind).await;
            return;
        }
        let dir = TestDir::new("instance-procs");
        let pidfile = dir.path().join("watchdog.pid");
        // A live helper of this very build keeps the slot: the second one exits at once.
        let mut same = start_incumbent(&pidfile, "same");
        let t0 = std::time::Instant::now();
        assert!(claim_single_instance(&pidfile, false).await.is_none());
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "no wait for a keeper"
        );
        assert!(!is_rightful_owner(&pidfile));
        // And a hook finds it healthy from the process facts: confirmed, nothing spawned.
        let mut spawned = false;
        let status = ensure_helper_with(&pidfile, false, false, &mut || spawned = true);
        assert!(status.confirmed && !spawned, "{status:?}");
        assert_eq!(status.pid.map(|p| p.0), Some(same.id()));
        drop(same.stdin.take());
        assert!(same.wait().unwrap().success());
        // Once it has gone, the slot is free.
        {
            let claim = claim_single_instance(&pidfile, false).await;
            assert!(claim.is_some() && is_rightful_owner(&pidfile));
        }
        release_single_instance(&pidfile);
        // An outranked live helper is taken over: it sees our claim and leaves, and the slot comes to us.
        let mut old = start_incumbent(&pidfile, "old");
        let claim = claim_single_instance(&pidfile, false).await;
        assert!(claim.is_some() && is_rightful_owner(&pidfile));
        assert!(old.wait().unwrap().success());
    }
}
