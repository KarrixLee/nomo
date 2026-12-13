//! The usage collector's one child process, locked down (NOM-307; no TypeScript original): a cleared
//! environment with an allow-list, a private folder as its temp folder and working folder, stdin closed,
//! stdout capped, a lower priority, and everything it started killed when the run ends (success included,
//! so nothing the tool started outlives the read) or when the helper drops the read. The child is reaped,
//! with a bound so a process stuck in the kernel never stalls the collector.
//!
//! Unix: its own process group at nice 10, the group killed (SIGKILL), `TMPDIR` = the private 0700 folder.
//! Windows (NOM-330, NOM-343): no console window and below-normal priority (creation flags), born inside its
//! own kill-on-close job object (never started suspended: AV audit item 4), the job closed as a whole,
//! `TEMP`/`TMP` = the private folder (whose access list is the profile's: NOM-326). The kill lives in ONE
//! guard, [`GroupKill`].

use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};

/// The most stdout kept: more is a broken tool, and the read fails as [`RunError::TooLarge`].
pub const STDOUT_CAP: usize = 1024 * 1024;
/// The most stderr kept (enough for an error line); the rest is read and dropped so the child never blocks.
pub const STDERR_CAP: usize = 4096;
/// The child's nice value: a read never competes with the agent for the CPU.
#[cfg(unix)]
const CHILD_NICE: i32 = 10;
/// `CREATE_NO_WINDOW`: a console program started from the helper gets no console window (nothing flashes
/// on the user's screen), and `BELOW_NORMAL_PRIORITY_CLASS`, Windows' counterpart of [`CHILD_NICE`]. Win32
/// constants, no crate.
#[cfg(windows)]
const CREATION_FLAGS: u32 = 0x0800_0000 | 0x0000_4000;
/// How long the pipes may stay open after the leader exited and the rest of its tree was killed: only a
/// leftover out of the kill's reach (a Unix `setsid`) can still hold them, and it must not turn every read
/// into a timeout.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// How long the reap after the kill may take. The kill is immediate, so only a process stuck in the kernel
/// (a hung network mount) outlives this; the collector moves on and tokio's own reaper collects it later.
const REAP_BOUND: Duration = Duration::from_secs(5);

/// The variables a child inherits, when set. Nothing else from the helper's environment reaches it (no
/// tokens, no `NOMO_*`, no agent variables). The `XDG_*` / D-Bus names are how a Linux tool finds the
/// user's keyring; they are addresses, not secrets. The proxy and CA names are the user's own network
/// settings: the child is Google's agy talking to Google, and behind a proxy it only times out without
/// them. A proxy URL can hold a password, so no value is ever traced.
#[cfg(unix)]
const ENV_ALLOW: [&str; 21] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Windows: what a Windows program needs to start and reach the network, the user's folders, and the same
/// proxy and CA settings (names are case-blind there, so one spelling each). Measured with agy 1.5.25
/// (NOM-330): without `USERPROFILE` it cannot find its home, without `SystemRoot` Winsock cannot resolve
/// even `localhost`. No `HOME`: the helper started at sign-in has none, and agy reads `USERPROFILE`.
#[cfg(windows)]
const ENV_ALLOW: [&str; 20] = [
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "PATH",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "USERDOMAIN",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// The temp-folder variables, all set to the private folder.
#[cfg(unix)]
const TMP_VARS: [&str; 1] = ["TMPDIR"];
#[cfg(windows)]
const TMP_VARS: [&str; 2] = ["TEMP", "TMP"];

/// One child to run.
#[derive(Debug, Clone, Copy)]
pub struct ChildSpec<'a> {
    /// An absolute path (resolved by the adapter, never a bare name: RUST-STYLE 6).
    pub program: &'a Path,
    pub args: &'a [&'a str],
    /// The adapter's own variables, set after the allow-list.
    pub env: &'a [(&'a str, &'a str)],
    pub timeout: Duration,
}

/// What a finished child left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The exit code; `None` when a signal ended it.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why a run gave no [`Output`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("could not start the program: {0:?}")]
    Spawn(io::ErrorKind),
    #[error("timed out")]
    Timeout,
    #[error("stdout over the cap")]
    TooLarge,
    #[error("reading the child failed")]
    Io,
}

/// Something worth a trace line that is not an outcome: the collector writes it (never a value from the
/// child's environment or output).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Note {
    /// A leftover out of the kill's reach still held its pipes after [`DRAIN_GRACE`]; the read used what
    /// had arrived. Windows: nothing the child starts can leave its job (no breakaway allowed), so only a
    /// process stuck in the kernel; tokio reads a pipe on a blocking thread, which stays parked until it exits.
    PipesHeld,
    /// The leader was not reaped within [`REAP_BOUND`] of its kill.
    ReapStuck,
}

/// THE kill: everything the child started dies, when the run ends and when dropped while armed (the helper
/// dropping the read in flight: a stopping helper aborts the collector task).
///
/// Unix: the child's whole process group gets SIGKILL. The final kill can come after the leader was reaped,
/// and that is still safe: a process group id is not reused while any member lives (POSIX), so it reaches
/// only the tool's own leftovers; an empty group's id could name another group only after the pid space
/// wrapped round to it and a new process made itself leader there, never within the microseconds between
/// the reap and the kill.
///
/// Windows: the child's job object (NOM-343), which holds every process the child ever started: it was born
/// in the job ([`spawn_guarded`]), and so was everything it started, an orphan whose parent already exited
/// included. Breakaway is not allowed, and a job the tool makes for its own children nests inside this one
/// (Windows 8+), so it still dies with it. The guard holds the job's ONLY handle and the job is
/// kill-on-close, so the kill is closing that handle: Windows ends every process in the job without waiting
/// for the exits (like the Unix group kill, cheap enough for the helper's thread). The job is named by its
/// handle, never a pid, and if the helper itself dies, Windows closes its handles and ends the tree the same
/// way. Disarming is closing it too: on Windows a run never leaves anything of the tool running.
#[derive(Debug)]
struct GroupKill(Option<Target>);

#[cfg(unix)]
type Target = rustix::process::Pid;
#[cfg(windows)]
type Target = std::os::windows::io::OwnedHandle;

impl GroupKill {
    /// Unix: armed for `child`'s process group. Unarmed (a no-op) when its pid is unknown.
    #[cfg(unix)]
    fn arm(child: &tokio::process::Child) -> Self {
        GroupKill(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(rustix::process::Pid::from_raw),
        )
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.0 {
            // ESRCH (the group is already gone) is the outcome we want anyway.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        // Closing the job's only handle ends everything in it (kill-on-close); a second kill finds none.
        #[cfg(windows)]
        drop(self.0.take());
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The spawned leader.
#[cfg(unix)]
type Leader = tokio::process::Child;

/// The spawned leader on Windows: its process handle (waited on by [`wait_leader`]) and the reading ends of
/// its output, read on tokio's blocking pool as tokio's own child pipes are there.
#[cfg(windows)]
#[derive(Debug)]
struct Leader {
    process: std::os::windows::io::OwnedHandle,
    stdout: Option<tokio::fs::File>,
    stderr: Option<tokio::fs::File>,
}

/// Start `command` with its kill guard armed: its own process group, reniced.
#[cfg(unix)]
fn spawn_guarded(mut command: tokio::process::Command) -> io::Result<(Leader, GroupKill)> {
    command.process_group(0);
    let child = command.spawn()?;
    let group = GroupKill::arm(&child);
    // Only with a pid: `setpriority_process(None, …)` would renice the helper itself.
    if let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        // Best effort: a child that already exited, or a platform that refuses, simply runs at normal priority.
        let _ = rustix::process::setpriority_process(Some(pid), CHILD_NICE);
    }
    Ok((child, group))
}

/// Start `program` with its kill guard armed: born inside a new kill-on-close job (never suspended, no thread
/// looked up: `windows_direct::spawn_in_job`), with our creation flags (no console window, below-normal
/// priority), exactly `vars`, `cwd` as its working folder, stdin the null device. A failure leaves nothing
/// running and is a spawn error. Blocking: `CreateProcessW` takes milliseconds, longer while an antivirus
/// scans the image, so [`run_sandboxed`] calls it on tokio's blocking pool, off the helper's thread
/// (approvals and the courier share that runtime).
#[cfg(windows)]
fn spawn_guarded(
    program: &Path,
    args: &[String],
    vars: &[(String, std::ffi::OsString)],
    cwd: &Path,
) -> io::Result<(Leader, GroupKill)> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let child = crate::base::procs::windows_direct::spawn_in_job(
        program,
        &args,
        vars,
        cwd,
        CREATION_FLAGS,
    )?;
    let pipe = |end: io::PipeReader| {
        Some(tokio::fs::File::from_std(std::fs::File::from(
            std::os::windows::io::OwnedHandle::from(end),
        )))
    };
    let leader = Leader {
        process: child.process,
        stdout: pipe(child.stdout),
        stderr: pipe(child.stderr),
    };
    Ok((leader, GroupKill(Some(child.job))))
}

/// Wait for the leader alone: what it left is the guard's.
#[cfg(unix)]
fn wait_leader(
    child: &mut Leader,
) -> impl std::future::Future<Output = io::Result<std::process::ExitStatus>> + '_ {
    child.wait()
}

/// Windows: a kernel wait on the leader's handle (a copy of it) on tokio's blocking pool. Dropped before the
/// leader exits, the wait thread ends with the leader, whom the guard's kill ends at the latest.
#[cfg(windows)]
async fn wait_leader(child: &mut Leader) -> io::Result<std::process::ExitStatus> {
    use std::os::windows::process::ExitStatusExt as _;
    let process = child.process.try_clone()?;
    let code = tokio::task::spawn_blocking(move || {
        crate::base::procs::windows_direct::wait_for_exit(&process)
    })
    .await
    .map_err(io::Error::other)??;
    Ok(std::process::ExitStatus::from_raw(code))
}

/// Run `spec` in `tmp` (made fresh and private here) with the environment `env` lets through. `note`
/// receives what the trace should know (see [`Note`]). Never panics; every outcome is a value.
///
/// # Errors
///
/// [`RunError`]: the program could not start, outlived `spec.timeout`, printed more than [`STDOUT_CAP`], or
/// its pipes failed. In every case, as on success, everything it started has been killed and the child
/// reaped (or left to tokio's reaper after [`REAP_BOUND`]).
pub async fn run_sandboxed(
    spec: &ChildSpec<'_>,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    note: &dyn Fn(Note),
) -> Result<Output, RunError> {
    // A fresh folder every run: nothing a previous run left is visible, and nothing piles up.
    // `remove_dir_all` never follows a link planted there (it removes the link).
    let _ = std::fs::remove_dir_all(tmp);
    crate::base::fsx::create_private_dir_all(tmp).map_err(|e| RunError::Spawn(e.kind()))?;
    // The whole environment, in order: the allow-list, the temp folder, then the adapter's own.
    let mut vars: Vec<(String, std::ffi::OsString)> = Vec::new();
    for name in ENV_ALLOW {
        if let Some(value) = env(name) {
            vars.push((name.to_owned(), value.into()));
        }
    }
    for name in TMP_VARS {
        vars.push((name.to_owned(), tmp.as_os_str().to_owned()));
    }
    for (name, value) in spec.env {
        vars.push(((*name).to_owned(), (*value).into()));
    }
    #[cfg(unix)]
    let spawned = {
        let mut command = tokio::process::Command::new(spec.program);
        command
            .args(spec.args)
            .env_clear()
            .envs(vars)
            .current_dir(tmp)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        spawn_guarded(command)
    };
    // Off the helper's thread (see `spawn_guarded`). Dropped while it runs, the finished spawn's guard and
    // child are dropped with the task's output: the job is closed, so the child still dies.
    #[cfg(windows)]
    let spawned = {
        let (program, cwd) = (spec.program.to_owned(), tmp.to_owned());
        let args: Vec<String> = spec.args.iter().map(|a| (*a).to_owned()).collect();
        tokio::task::spawn_blocking(move || spawn_guarded(&program, &args, &vars, &cwd))
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))
    };
    let (mut child, mut group) = spawned.map_err(|e| RunError::Spawn(e.kind()))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let work = async {
        let mut reads = std::pin::pin!(async {
            tokio::try_join!(
                read_capped(stdout, &mut out, STDOUT_CAP, true),
                read_capped(stderr, &mut err, STDERR_CAP, false),
            )
        });
        let status = tokio::select! {
            read = &mut reads => {
                read?;
                wait_leader(&mut child).await
            }
            status = wait_leader(&mut child) => {
                // The leader is gone: its leftovers die now and so release the pipes; what they hold is
                // drained, for a moment only.
                group.kill();
                match tokio::time::timeout(DRAIN_GRACE, reads).await {
                    Ok(read) => {
                        read?;
                    }
                    Err(_) => note(Note::PipesHeld),
                }
                status
            }
        };
        Ok::<_, RunError>(status.map_err(|_| RunError::Io)?.code())
    };
    let result = match tokio::time::timeout(spec.timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(RunError::Timeout),
    };
    // Success or not, nothing the tool started outlives the read (nor the folder the next read empties).
    group.kill();
    if result.is_err() {
        // The leader by its own handle too: an unarmed guard (Unix, pid unreadable) killed nothing, and a hung
        // leader must still die at the timeout. An exited one refuses, which is fine. Windows: the guard is
        // always armed, and the leader was in the job it just closed.
        #[cfg(unix)]
        let _ = child.start_kill();
        // Reap the leader (the kill makes this immediate), but never wait on it for long.
        match tokio::time::timeout(REAP_BOUND, wait_leader(&mut child)).await {
            Ok(_) => {}
            Err(_) => note(Note::ReapStuck),
        }
    }
    group.disarm();
    result.map(|code| Output {
        code,
        stdout: out,
        stderr: err,
    })
}

/// Read `pipe` to its end into `kept`, keeping at most `cap` bytes. `strict`: more than `cap` fails the
/// read at once (the caller kills the child); otherwise the rest is read and dropped, so the child never
/// blocks on a full pipe.
async fn read_capped<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    kept: &mut Vec<u8>,
    cap: usize,
    strict: bool,
) -> Result<(), RunError> {
    let mut pipe = pipe.ok_or(RunError::Io)?;
    // On the heap: two of these in one future would put 16 KB on the task.
    let mut buf = vec![0_u8; 8192];
    loop {
        let n = pipe.read(&mut buf).await.map_err(|_| RunError::Io)?;
        if n == 0 {
            return Ok(());
        }
        let room = cap.saturating_sub(kept.len());
        if strict && n > room {
            return Err(RunError::TooLarge);
        }
        kept.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
    }
}

#[cfg(test)]
// Unix only for now: every case runs a `/bin/sh` script in its own process group.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/test".to_owned()),
            "PATH" => Some("/usr/bin:/bin".to_owned()),
            "https_proxy" => Some("http://proxy.test:3128".to_owned()),
            "SSL_CERT_FILE" => Some("/etc/test-ca.pem".to_owned()),
            "ANTHROPIC_API_KEY" => Some("sk-must-not-reach".to_owned()),
            _ => None,
        }
    }

    fn no_note(_: Note) {}

    fn alive(pid: i32) -> bool {
        rustix::process::Pid::from_raw(pid)
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_child_sees_only_the_allow_list_and_its_private_folder() {
        let dir = TestDir::new("usage-sandbox-env");
        let program = script(
            dir.path(),
            "envdump",
            "env | sort; pwd; read x || echo stdin-closed",
        );
        let tmp = dir.path().join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("leftover"), "x").unwrap();
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
            timeout: Duration::from_secs(10),
        };
        let out = run_sandboxed(&spec, &tmp, &env, &no_note).await.unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.code, Some(0));
        assert!(text.contains("HOME=/home/test"), "{text}");
        assert!(text.contains("AGY_CLI_DISABLE_AUTO_UPDATE=true"), "{text}");
        assert!(
            text.contains(&format!("TMPDIR={}", tmp.display())),
            "{text}"
        );
        assert!(text.contains("stdin-closed"), "{text}");
        assert!(!text.contains("NOMO_"), "{text}");
        // The user's proxy and CA settings reach it (agy behind a proxy otherwise only times out).
        assert!(
            text.contains("https_proxy=http://proxy.test:3128"),
            "{text}"
        );
        assert!(text.contains("SSL_CERT_FILE=/etc/test-ca.pem"), "{text}");
        assert!(!text.contains("sk-must-not-reach"), "{text}");
        let pwd = std::fs::canonicalize(&tmp).unwrap();
        assert!(
            text.lines()
                .any(|l| Path::new(l) == tmp || Path::new(l) == pwd),
            "{text}"
        );
        assert!(!tmp.join("leftover").exists(), "the folder starts empty");
        assert_eq!(
            std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    /// A hung tool (and the grandchild it started) is killed as a group at the timeout and reaped.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_child_and_its_grandchild_are_killed_at_the_timeout() {
        let dir = TestDir::new("usage-sandbox-hang");
        let pids = dir.path().join("pids");
        let program = script(
            dir.path(),
            "hang",
            &format!(
                "sleep 60 & echo $! > {p}; echo $$ >> {p}; sleep 60",
                p = pids.display()
            ),
        );
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[],
            // Long enough for a loaded machine to start the shell and write both pids.
            timeout: Duration::from_secs(2),
        };
        let started = std::time::Instant::now();
        let result = run_sandboxed(&spec, &dir.path().join("tmp"), &env, &no_note).await;
        assert_eq!(result, Err(RunError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(10));
        let text = std::fs::read_to_string(&pids).unwrap();
        let pids: Vec<i32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
        assert_eq!(pids.len(), 2, "{text}");
        // SIGKILL is immediate, the leader was reaped by the run; the grandchild is reaped by init.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|p| alive(*p)) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(pids.iter().all(|p| !alive(*p)), "{pids:?} still alive");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stdout_over_the_cap_fails_and_stderr_is_trimmed() {
        let dir = TestDir::new("usage-sandbox-cap");
        let program = script(
            dir.path(),
            "flood",
            "head -c 5000 /dev/zero >&2; head -c 2000000 /dev/zero",
        );
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[],
            timeout: Duration::from_secs(10),
        };
        let tmp = dir.path().join("tmp");
        assert_eq!(
            run_sandboxed(&spec, &tmp, &env, &no_note).await,
            Err(RunError::TooLarge)
        );
        let quiet = script(dir.path(), "noisy", "head -c 9000 /dev/zero >&2; echo ok");
        let spec = ChildSpec {
            program: &quiet,
            ..spec
        };
        let out = run_sandboxed(&spec, &tmp, &env, &no_note).await.unwrap();
        assert_eq!(out.stdout, b"ok\n");
        assert_eq!(out.stderr.len(), STDERR_CAP);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_missing_program_is_a_spawn_error() {
        let dir = TestDir::new("usage-sandbox-missing");
        let spec = ChildSpec {
            program: &dir.path().join("nope"),
            args: &[],
            env: &[],
            timeout: Duration::from_secs(1),
        };
        assert_eq!(
            run_sandboxed(&spec, &dir.path().join("tmp"), &env, &no_note).await,
            Err(RunError::Spawn(io::ErrorKind::NotFound))
        );
    }

    /// A leftover the tool started that keeps stdout open neither holds the read to the timeout nor
    /// outlives it: the group is killed once the leader exits, and on success too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_leftover_holding_stdout_is_killed_when_the_tool_exits() {
        let dir = TestDir::new("usage-sandbox-leftover");
        let pidfile = dir.path().join("pid");
        let program = script(
            dir.path(),
            "leftover",
            &format!("sleep 60 & echo $! > {}; echo ok", pidfile.display()),
        );
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[],
            timeout: Duration::from_secs(30),
        };
        let started = std::time::Instant::now();
        let out = run_sandboxed(&spec, &dir.path().join("tmp"), &env, &no_note)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!((out.code, out.stdout.as_slice()), (Some(0), &b"ok\n"[..]));
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while alive(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid), "the leftover outlived the read");
    }

    /// A leftover that left the group (out of reach of the group kill) and holds stdout costs the read
    /// only the drain grace, and says so.
    #[tokio::test(flavor = "current_thread")]
    async fn a_leftover_outside_the_group_costs_only_the_drain_grace() {
        let dir = TestDir::new("usage-sandbox-escaped");
        let pidfile = dir.path().join("pid");
        let p = pidfile.display();
        let program = script(
            dir.path(),
            "escaped",
            &format!(
                "/usr/bin/perl -e 'setpgrp(0, 0); open(F, \">\", shift) or die; print F $$; close F; sleep 60' {p} &\n\
                 while [ ! -s {p} ]; do sleep 0.05; done; echo ok"
            ),
        );
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[],
            timeout: Duration::from_secs(30),
        };
        let notes = std::cell::RefCell::new(Vec::new());
        let started = std::time::Instant::now();
        let out = run_sandboxed(&spec, &dir.path().join("tmp"), &env, &|n| {
            notes.borrow_mut().push(n);
        })
        .await;
        let pid: Option<i32> = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|t| t.trim().parse().ok());
        if let Some(p) = pid.and_then(rustix::process::Pid::from_raw) {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
        let out = out.unwrap();
        assert!(started.elapsed() < DRAIN_GRACE + Duration::from_secs(8));
        assert_eq!(out.stdout, b"ok\n");
        assert_eq!(notes.into_inner(), [Note::PipesHeld]);
    }

    /// Dropping a read in flight (the helper stopping) kills the group too.
    #[tokio::test(flavor = "current_thread")]
    async fn dropping_the_read_kills_the_child() {
        let dir = TestDir::new("usage-sandbox-drop");
        let pidfile = dir.path().join("pid");
        let program = script(
            dir.path(),
            "hang",
            &format!("echo $$ > {}; sleep 60", pidfile.display()),
        );
        let spec = ChildSpec {
            program: &program,
            args: &[],
            env: &[],
            timeout: Duration::from_secs(60),
        };
        let tmp = dir.path().join("tmp");
        let mut read = Box::pin(run_sandboxed(&spec, &tmp, &env, &no_note));
        // `echo $$ > pid` creates the file empty and writes after, so only a whole line is the pid.
        let written_pid = || {
            std::fs::read_to_string(&pidfile)
                .ok()?
                .strip_suffix('\n')?
                .parse::<i32>()
                .ok()
        };
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let mut pid = written_pid();
        while pid.is_none() && std::time::Instant::now() < until {
            tokio::select! {
                _ = &mut read => panic!("the read ended on its own"),
                () = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
            pid = written_pid();
        }
        drop(read);
        let pid = pid.expect("the tool never wrote its pid");
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while alive(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid));
    }
}

/// The Unix cases on Windows (NOM-330), same assertions: the stand-in tool is `cmd.exe` and the leftovers
/// it starts are `PING.EXE -n <count> 127.0.0.1` (one ping a second), told apart from every other process by
/// a count unique to the case and this test run. No case for a leftover that left the group: nothing leaves
/// the job. Instead, the job's point (NOM-343): an orphan chain, the tool → a shell C → PING G with C gone
/// at once, so no parent link leads from the tool to G any more, still dies on every path (the tool exiting,
/// the timeout, the read dropped).
#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use crate::base::procs::{self, Pid};
    use std::path::PathBuf;

    fn system_root() -> String {
        crate::base::paths::process_env("SystemRoot").unwrap()
    }

    fn cmd() -> PathBuf {
        Path::new(&system_root()).join(r"System32\cmd.exe")
    }

    fn ping() -> String {
        Path::new(&system_root())
            .join(r"System32\PING.EXE")
            .display()
            .to_string()
    }

    fn env(name: &str) -> Option<String> {
        match name {
            "SystemRoot" => Some(system_root()),
            "USERPROFILE" => Some(r"C:\Users\test".to_owned()),
            "PATH" => Some(format!(r"{}\System32", system_root())),
            "HTTPS_PROXY" => Some("http://proxy.test:3128".to_owned()),
            "SSL_CERT_FILE" => Some(r"C:\test-ca.pem".to_owned()),
            "ANTHROPIC_API_KEY" => Some("sk-must-not-reach".to_owned()),
            _ => None,
        }
    }

    fn no_note(_: Note) {}

    /// A ping count no other case or test run uses: the marker in its command line.
    fn count(case: u32) -> u32 {
        40_000 + (std::process::id() % 2_000) * 10 + case
    }

    /// The processes whose command line carries `-n <count> ` for any of `counts`.
    fn marked(counts: &[u32]) -> Vec<Pid> {
        let markers: Vec<String> = counts.iter().map(|c| format!("-n {c} ")).collect();
        procs::all_command_lines()
            .into_iter()
            .filter(|(_, line)| markers.iter().any(|m| line.contains(m)))
            .map(|(pid, _)| pid)
            .collect()
    }

    /// The start of an orphan chain, before `then` (what the tool does next): a shell C that starts PING G
    /// (count `g`) and exits at once. No quotes inside: Rust's argument quoting and cmd's do not agree.
    fn orphan_chain(g: u32, then: &str) -> String {
        format!(
            "start /b cmd /d /c start /b {} -n {g} 127.0.0.1 >nul & {then}",
            ping()
        )
    }

    /// G (count `g`) is alive and C, the shell that started it, is gone: G is an orphan. The tool's own line
    /// names `-n g` too but always holds `&`; C's line never does (its redirection is the tool's).
    fn orphaned(g: u32) -> bool {
        let marker = format!("-n {g} ");
        let (mut g_alive, mut c_alive) = (false, false);
        for (_, line) in procs::all_command_lines() {
            if !line.contains(&marker) {
                continue;
            }
            if !line.to_ascii_lowercase().contains("cmd") {
                g_alive = true;
            } else if !line.contains('&') {
                c_alive = true;
            }
        }
        g_alive && !c_alive
    }

    /// The `pids` still alive after up to 5 s, each then stopped here, so a failing case reports instead of
    /// hanging: tokio reads a Windows pipe on a blocking thread, and a leftover holding the pipe would keep the
    /// test runtime's shutdown waiting for it.
    async fn survivors(pids: &[Pid]) -> Vec<Pid> {
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|p| procs::alive(*p)) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let alive: Vec<Pid> = pids.iter().copied().filter(|p| procs::alive(*p)).collect();
        for pid in &alive {
            procs::terminate(*pid);
        }
        alive
    }

    /// Run `spec`, recording every process marked with one of `counts` seen while it runs, and whether the
    /// orphan chain of the first count ([`orphaned`]) was seen.
    async fn run_watching(
        spec: &ChildSpec<'_>,
        tmp: &Path,
        counts: &[u32],
        note: &dyn Fn(Note),
    ) -> (Result<Output, RunError>, Vec<Pid>, bool) {
        let (mut seen, mut orphan) = (Vec::new(), false);
        let mut run = std::pin::pin!(run_sandboxed(spec, tmp, &env, note));
        loop {
            tokio::select! {
                result = &mut run => return (result, seen, orphan),
                () = tokio::time::sleep(Duration::from_millis(50)) => {
                    for pid in marked(counts) {
                        if !seen.contains(&pid) {
                            seen.push(pid);
                        }
                    }
                    orphan = orphan || counts.first().is_some_and(|g| orphaned(*g));
                }
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_child_sees_only_the_allow_list_and_its_private_folder() {
        let dir = TestDir::new("usage-sandbox-env");
        let tmp = dir.path().join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("leftover"), "x").unwrap();
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", "set & cd & set /p x= || echo stdin-closed"],
            env: &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
            timeout: Duration::from_secs(10),
        };
        let out = run_sandboxed(&spec, &tmp, &env, &no_note).await.unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.code, Some(0));
        assert!(text.contains(r"USERPROFILE=C:\Users\test"), "{text}");
        assert!(text.contains("AGY_CLI_DISABLE_AUTO_UPDATE=true"), "{text}");
        assert!(text.contains(&format!("TEMP={}", tmp.display())), "{text}");
        assert!(text.contains(&format!("TMP={}", tmp.display())), "{text}");
        assert!(text.contains("stdin-closed"), "{text}");
        assert!(!text.contains("NOMO_"), "{text}");
        // The user's proxy and CA settings reach it (agy behind a proxy otherwise only times out).
        assert!(
            text.contains("HTTPS_PROXY=http://proxy.test:3128"),
            "{text}"
        );
        assert!(text.contains(r"SSL_CERT_FILE=C:\test-ca.pem"), "{text}");
        assert!(!text.contains("sk-must-not-reach"), "{text}");
        assert!(text.lines().any(|l| Path::new(l) == tmp), "{text}");
        assert!(!tmp.join("leftover").exists(), "the folder starts empty");
    }

    /// A hung tool, the ping it waits on and an orphaned grandchild are killed together at the timeout.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_child_and_its_orphaned_grandchild_are_killed_at_the_timeout() {
        let dir = TestDir::new("usage-sandbox-hang");
        let (g, l) = (count(1), count(4));
        let script = orphan_chain(g, &format!("{} -n {l} 127.0.0.1 >nul", ping()));
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            // Long enough for a loaded machine to start the shells and both pings.
            timeout: Duration::from_secs(3),
        };
        let started = std::time::Instant::now();
        let (result, seen, orphan) =
            run_watching(&spec, &dir.path().join("tmp"), &[g, l], &no_note).await;
        let elapsed = started.elapsed();
        // Before any assertion: a failing one must not leave the pings holding the pipes.
        let left = [survivors(&seen).await, survivors(&marked(&[g, l])).await].concat();
        assert_eq!(result, Err(RunError::Timeout));
        assert!(elapsed < Duration::from_secs(10));
        assert!(orphan, "G outlived C while the tool ran: {seen:?}");
        // At least the tool, G and the tool's own ping (C may come and go between two looks).
        assert!(seen.len() >= 3, "{seen:?}");
        assert_eq!(left, Vec::<Pid>::new(), "still alive");
    }

    /// The tool exits normally after its child shell left an orphan holding stderr: the orphan dies with
    /// the run, which neither waits for it nor notes held pipes.
    #[tokio::test(flavor = "current_thread")]
    async fn an_orphaned_grandchild_is_killed_when_the_tool_exits() {
        let dir = TestDir::new("usage-sandbox-orphan-exit");
        let g = count(5);
        // Three pings, two seconds: time for C to exit and leave G an orphan before the tool does.
        let script = orphan_chain(g, &format!("{} -n 3 127.0.0.1 >nul & echo ok", ping()));
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            timeout: Duration::from_secs(30),
        };
        let notes = std::cell::RefCell::new(Vec::new());
        let started = std::time::Instant::now();
        let (out, seen, orphan) = run_watching(&spec, &dir.path().join("tmp"), &[g], &|n| {
            notes.borrow_mut().push(n);
        })
        .await;
        let elapsed = started.elapsed();
        let left = [survivors(&seen).await, survivors(&marked(&[g])).await].concat();
        let out = out.unwrap();
        assert!(elapsed < Duration::from_secs(10));
        assert_eq!((out.code, out.stdout.as_slice()), (Some(0), &b"ok\r\n"[..]));
        assert!(orphan, "G outlived C while the tool ran: {seen:?}");
        assert_eq!(
            notes.into_inner(),
            Vec::<Note>::new(),
            "nothing held the pipes"
        );
        assert_eq!(left, Vec::<Pid>::new(), "the orphan outlived the read");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stdout_over_the_cap_fails_and_stderr_is_trimmed() {
        let dir = TestDir::new("usage-sandbox-cap");
        let (big, mid) = (dir.path().join("big"), dir.path().join("mid"));
        std::fs::write(&big, vec![b'0'; 2_000_000]).unwrap();
        std::fs::write(&mid, vec![b'0'; 9000]).unwrap();
        let flood = format!("type {} >&2 & type {}", mid.display(), big.display());
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &flood],
            env: &[],
            timeout: Duration::from_secs(10),
        };
        let tmp = dir.path().join("tmp");
        assert_eq!(
            run_sandboxed(&spec, &tmp, &env, &no_note).await,
            Err(RunError::TooLarge)
        );
        let noisy = format!("type {} >&2 & echo ok", mid.display());
        let spec = ChildSpec {
            args: &["/d", "/c", &noisy],
            ..spec
        };
        let out = run_sandboxed(&spec, &tmp, &env, &no_note).await.unwrap();
        assert_eq!(out.stdout, b"ok\r\n");
        assert_eq!(out.stderr.len(), STDERR_CAP);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_missing_program_is_a_spawn_error() {
        let dir = TestDir::new("usage-sandbox-missing");
        let spec = ChildSpec {
            program: &dir.path().join("nope.exe"),
            args: &[],
            env: &[],
            timeout: Duration::from_secs(1),
        };
        assert_eq!(
            run_sandboxed(&spec, &dir.path().join("tmp"), &env, &no_note).await,
            Err(RunError::Spawn(io::ErrorKind::NotFound))
        );
    }

    /// A leftover the tool started that keeps a pipe open (stderr, inherited) neither holds the read to the
    /// timeout nor outlives it: the tree is killed once the leader exits, and on success too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_leftover_holding_stdout_is_killed_when_the_tool_exits() {
        let dir = TestDir::new("usage-sandbox-leftover");
        let (n, ping) = (count(2), ping());
        // The leftover writes its replies to our stdout (proof it ran); the shell waits a second for one.
        let script =
            format!("start /b {ping} -n {n} 127.0.0.1 & {ping} -n 2 127.0.0.1 >nul & echo ok");
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            timeout: Duration::from_secs(30),
        };
        let notes = std::cell::RefCell::new(Vec::new());
        let started = std::time::Instant::now();
        let out = run_sandboxed(&spec, &dir.path().join("tmp"), &env, &|n| {
            notes.borrow_mut().push(n);
        })
        .await;
        let elapsed = started.elapsed();
        let left = survivors(&marked(&[n])).await;
        let out = out.unwrap();
        assert!(elapsed < Duration::from_secs(10));
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.code, Some(0));
        assert!(
            text.contains("127.0.0.1") && text.contains("ok\r\n"),
            "{text}"
        );
        assert_eq!(
            notes.into_inner(),
            Vec::<Note>::new(),
            "nothing held the pipes"
        );
        assert_eq!(left, Vec::<Pid>::new(), "the leftover outlived the read");
    }

    /// Dropping a read in flight (the helper stopping: the guard drops) kills the whole tree too, the
    /// orphan included.
    #[tokio::test(flavor = "current_thread")]
    async fn dropping_the_read_kills_the_child_and_its_orphan() {
        let dir = TestDir::new("usage-sandbox-drop");
        let (g, l) = (count(3), count(6));
        let script = orphan_chain(g, &format!("{} -n {l} 127.0.0.1 >nul", ping()));
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            timeout: Duration::from_secs(60),
        };
        let tmp = dir.path().join("tmp");
        let mut read = Box::pin(run_sandboxed(&spec, &tmp, &env, &no_note));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let (mut seen, mut ready): (Vec<Pid>, bool) = (Vec::new(), false);
        while !ready && std::time::Instant::now() < until {
            tokio::select! {
                _ = &mut read => panic!("the read ended on its own"),
                () = tokio::time::sleep(Duration::from_millis(50)) => {
                    for pid in marked(&[g, l]) {
                        if !seen.contains(&pid) {
                            seen.push(pid);
                        }
                    }
                    ready = orphaned(g) && !marked(&[l]).is_empty();
                }
            }
        }
        drop(read);
        let left = [survivors(&seen).await, survivors(&marked(&[g, l])).await].concat();
        assert!(
            ready,
            "the tool, its ping and an orphaned G never all ran: {seen:?}"
        );
        assert_eq!(left, Vec::<Pid>::new(), "still alive");
    }
}
