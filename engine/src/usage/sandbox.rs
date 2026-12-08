//! The usage collector's one child process, locked down (NOM-307; no TypeScript original): a cleared
//! environment with an allow-list, a private folder as its temp folder and working folder, stdin closed,
//! stdout capped, a lower priority, and everything it started killed when the run ends (success included,
//! so nothing the tool started outlives the read) or when the helper drops the read. The child is reaped,
//! with a bound so a process stuck in the kernel never stalls the collector.
//!
//! Unix: its own process group at nice 10, the group killed (SIGKILL), `TMPDIR` = the private 0700 folder.
//! Windows (NOM-330): no console window and below-normal priority (creation flags), its process tree hard-
//! stopped as far as parent links reach ([`crate::base::procs::terminate_tree`]), `TEMP`/`TMP` = the private
//! folder (whose access list is the profile's: NOM-326). The kill lives in ONE guard, [`GroupKill`], so a
//! job object (NOM-343) replaces its body and nothing else.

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
    /// had arrived. Windows: tokio reads a pipe on a blocking thread, which stays parked until that leftover
    /// exits (and so would the helper's exit, which waits for blocking threads). ponytail: rare once the tree
    /// kill ran; NOM-343's job object leaves no process out of reach.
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
/// Windows: the leader's process tree, by parent pid and start time
/// ([`crate::base::procs::terminate_tree`]). tokio closes the child's handle once `wait` returns, so the
/// guard holds its own ([`crate::base::procs::Pinned`]) from arming to disarming: the leader's pid is never
/// reused while a kill can still name it. A job object (NOM-343) replaces this body.
#[derive(Debug)]
struct GroupKill(Option<Target>);

#[cfg(unix)]
type Target = rustix::process::Pid;
#[cfg(windows)]
type Target = crate::base::procs::Pinned;

impl GroupKill {
    /// Armed for `child`'s group or tree. Unarmed (a no-op) when its pid or start time is unknown.
    fn arm(child: &tokio::process::Child) -> Self {
        let pid = child.id();
        #[cfg(unix)]
        let target = pid
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        #[cfg(windows)]
        let target = pid
            .map(crate::base::procs::Pid)
            .and_then(crate::base::procs::pin);
        GroupKill(target)
    }

    fn kill(&self) {
        #[cfg(unix)]
        if let Some(group) = self.0 {
            // ESRCH (the group is already gone) is the outcome we want anyway.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        #[cfg(windows)]
        if let Some(root) = &self.0 {
            // Each stop is best effort: a process already gone is the outcome we want anyway.
            crate::base::procs::terminate_tree(root);
        }
    }

    /// [`Self::kill`] for the read's own path. Windows: the tree kill is blocking work (process snapshots,
    /// `taskkill.exe` runs), so it runs on tokio's blocking pool and the helper's one thread keeps serving
    /// the relay, holds and LAN meanwhile; the guard holds the pin again afterwards. Dropped mid-kill (the
    /// helper dropping the read), the blocking task still finishes it. Unix: one syscall, done in place.
    #[cfg_attr(
        unix,
        expect(clippy::unused_async, reason = "async for Windows' blocking-pool kill")
    )]
    async fn kill_now(&mut self) {
        #[cfg(unix)]
        self.kill();
        #[cfg(windows)]
        if let Some(root) = self.0.take() {
            let kill = tokio::task::spawn_blocking(move || {
                crate::base::procs::terminate_tree(&root);
                root
            });
            if let Ok(root) = kill.await {
                self.0 = Some(root);
            }
        }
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

/// The platform half of the lock-down: Unix, its own process group; Windows, no console window and a lower
/// priority class.
fn isolate(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(CREATION_FLAGS);
}

/// Unix: renice the child (Windows sets the priority class at creation, [`isolate`]).
#[cfg(unix)]
fn lower_priority(child: &tokio::process::Child) {
    // Only with a pid: `setpriority_process(None, …)` would renice the helper itself.
    if let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        // Best effort: a child that already exited, or a platform that refuses, simply runs at normal priority.
        let _ = rustix::process::setpriority_process(Some(pid), CHILD_NICE);
    }
}

#[cfg(windows)]
fn lower_priority(_child: &tokio::process::Child) {}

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
    let mut command = tokio::process::Command::new(spec.program);
    command
        .args(spec.args)
        .env_clear()
        .current_dir(tmp)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    isolate(&mut command);
    for name in ENV_ALLOW {
        if let Some(value) = env(name) {
            command.env(name, value);
        }
    }
    for name in TMP_VARS {
        command.env(name, tmp);
    }
    for (name, value) in spec.env {
        command.env(name, value);
    }
    let mut child = command.spawn().map_err(|e| RunError::Spawn(e.kind()))?;
    let mut group = GroupKill::arm(&child);
    lower_priority(&child);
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
                child.wait().await
            }
            status = child.wait() => {
                // The leader is gone: its leftovers die now and so release the pipes; what they hold is
                // drained, for a moment only.
                group.kill_now().await;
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
    group.kill_now().await;
    if result.is_err() {
        // The leader by its own handle too: an unarmed guard (pid or start time unreadable) killed nothing,
        // and a hung leader must still die at the timeout. An exited one refuses, which is fine.
        let _ = child.start_kill();
        // Reap the leader (the kill makes this immediate), but never wait on it for long.
        match tokio::time::timeout(REAP_BOUND, child.wait()).await {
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
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !pidfile.exists() && std::time::Instant::now() < until {
            tokio::select! {
                _ = &mut read => panic!("the read ended on its own"),
                () = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
        drop(read);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while alive(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive(pid));
    }
}

/// The Unix cases on Windows (NOM-330), same assertions: the stand-in tool is `cmd.exe` and the leftovers
/// it starts are `PING.EXE -n <count> 127.0.0.1` (one ping a second), told apart from every other process by
/// a count unique to the case and this test run. No case for a leftover that left the group: Windows has
/// no `setsid`, and the tree kill reaches what is still linked to the tool by parent. Its known gap, a
/// grandchild whose parent already exited, is `procs::grow_tree`'s unit test (NOM-343's job object closes
/// it).
#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use crate::base::procs::{self, Pid};
    use std::path::PathBuf;

    fn system_root() -> String {
        std::env::var("SystemRoot").unwrap()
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

    /// The processes whose command line carries `-n <count> `.
    fn marked(count: u32) -> Vec<Pid> {
        let marker = format!("-n {count} ");
        procs::all_command_lines()
            .into_iter()
            .filter(|(_, line)| line.contains(&marker))
            .map(|(pid, _)| pid)
            .collect()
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

    /// Run `spec`, recording every marked process seen while it runs.
    async fn run_watching(
        spec: &ChildSpec<'_>,
        tmp: &Path,
        count: u32,
    ) -> (Result<Output, RunError>, Vec<Pid>) {
        let mut seen: Vec<Pid> = Vec::new();
        let mut run = std::pin::pin!(run_sandboxed(spec, tmp, &env, &no_note));
        loop {
            tokio::select! {
                result = &mut run => return (result, seen),
                () = tokio::time::sleep(Duration::from_millis(50)) => {
                    for pid in marked(count) {
                        if !seen.contains(&pid) {
                            seen.push(pid);
                        }
                    }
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

    /// A hung tool and the leftovers it started are killed together at the timeout and reaped.
    #[tokio::test(flavor = "current_thread")]
    async fn a_hung_child_and_its_grandchild_are_killed_at_the_timeout() {
        let dir = TestDir::new("usage-sandbox-hang");
        let (n, ping) = (count(1), ping());
        let script =
            format!("start /b {ping} -n {n} 127.0.0.1 >nul & {ping} -n {n} 127.0.0.1 >nul");
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            // Long enough for a loaded machine to start the shell and both pings.
            timeout: Duration::from_secs(2),
        };
        let started = std::time::Instant::now();
        let (result, seen) = run_watching(&spec, &dir.path().join("tmp"), n).await;
        let elapsed = started.elapsed();
        // Before any assertion: a failing one must not leave the pings holding the pipes.
        let left = [survivors(&seen).await, survivors(&marked(n)).await].concat();
        assert_eq!(result, Err(RunError::Timeout));
        assert!(elapsed < Duration::from_secs(10));
        // The shell and both pings were running.
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(left, Vec::<Pid>::new(), "still alive");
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
        let left = survivors(&marked(n)).await;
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

    /// Dropping a read in flight (the helper stopping) kills the tree too.
    #[tokio::test(flavor = "current_thread")]
    async fn dropping_the_read_kills_the_child() {
        let dir = TestDir::new("usage-sandbox-drop");
        let (n, ping) = (count(3), ping());
        let script = format!("{ping} -n {n} 127.0.0.1 >nul");
        let spec = ChildSpec {
            program: &cmd(),
            args: &["/d", "/c", &script],
            env: &[],
            timeout: Duration::from_secs(60),
        };
        let tmp = dir.path().join("tmp");
        let mut read = Box::pin(run_sandboxed(&spec, &tmp, &env, &no_note));
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while seen.len() < 2 && std::time::Instant::now() < until {
            tokio::select! {
                _ = &mut read => panic!("the read ended on its own"),
                () = tokio::time::sleep(Duration::from_millis(50)) => seen = marked(n),
            }
        }
        drop(read);
        let left = survivors(&seen).await;
        assert_eq!(seen.len(), 2, "the shell and its ping: {seen:?}");
        assert_eq!(left, Vec::<Pid>::new(), "still alive");
    }
}
