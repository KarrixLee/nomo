//! The usage collector's one child process, locked down (NOM-307; no TypeScript original): a cleared
//! environment with an allow-list, a private 0700 folder as `TMPDIR` and working folder, stdin closed,
//! stdout capped, its own process group at a lower priority, and the whole group killed on a timeout or
//! when the helper drops the read. The child is always reaped.

use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _};

/// The most stdout kept: more is a broken tool, and the read fails as [`RunError::TooLarge`].
pub const STDOUT_CAP: usize = 1024 * 1024;
/// The most stderr kept (enough for an error line); the rest is read and dropped so the child never blocks.
pub const STDERR_CAP: usize = 4096;
/// The child's nice value: a read never competes with the agent for the CPU.
const CHILD_NICE: i32 = 10;

/// The variables a child inherits, when set. Nothing else from the helper's environment reaches it (no
/// tokens, no `NOMO_*`, no agent variables). The `XDG_*` / D-Bus names are how a Linux tool finds the
/// user's keyring; they are addresses, not secrets.
const ENV_ALLOW: [&str; 13] = [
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
];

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

/// Kills the child's whole process group when dropped while armed: on a timeout, on a stdout overflow, and
/// when the helper drops the read in flight (a stopping helper aborts the collector task). Armed only
/// until the leader is reaped: until then its pid, which is the group id, cannot be reused.
#[derive(Debug)]
struct GroupKill(Option<rustix::process::Pid>);

impl GroupKill {
    fn kill(&self) {
        if let Some(group) = self.0 {
            // ESRCH (the group is already gone) is the outcome we want anyway.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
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

/// Run `spec` in `tmp` (made fresh and private here) with the environment `env` lets through. Never
/// panics; every outcome is a value.
///
/// # Errors
///
/// [`RunError`]: the program could not start, outlived `spec.timeout`, printed more than [`STDOUT_CAP`], or
/// its pipes failed. In every case the group has been killed and the child reaped.
pub async fn run_sandboxed(
    spec: &ChildSpec<'_>,
    tmp: &Path,
    env: &dyn Fn(&str) -> Option<String>,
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
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for name in ENV_ALLOW {
        if let Some(value) = env(name) {
            command.env(name, value);
        }
    }
    command.env("TMPDIR", tmp);
    for (name, value) in spec.env {
        command.env(name, value);
    }
    let mut child = command.spawn().map_err(|e| RunError::Spawn(e.kind()))?;
    let pid = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw);
    let mut group = GroupKill(pid);
    // Best effort: a child that already exited, or a platform that refuses, simply runs at normal priority.
    let _ = rustix::process::setpriority_process(pid, CHILD_NICE);
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let work = async {
        let (out, err) = tokio::try_join!(
            read_capped(stdout, STDOUT_CAP, true),
            read_capped(stderr, STDERR_CAP, false),
        )?;
        let status = child.wait().await.map_err(|_| RunError::Io)?;
        Ok::<_, RunError>(Output {
            code: status.code(),
            stdout: out,
            stderr: err,
        })
    };
    let result = match tokio::time::timeout(spec.timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(RunError::Timeout),
    };
    if result.is_err() {
        group.kill();
        // Reap the leader (the kill makes this immediate); a wait error leaves it to tokio's own reaper.
        let _ = child.wait().await;
    }
    group.disarm();
    result
}

/// Read `pipe` to its end, keeping at most `cap` bytes. `strict`: more than `cap` fails the read at once
/// (the caller kills the child); otherwise the rest is read and dropped, so the child never blocks on a
/// full pipe.
async fn read_capped<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    cap: usize,
    strict: bool,
) -> Result<Vec<u8>, RunError> {
    let mut pipe = pipe.ok_or(RunError::Io)?;
    let mut kept = Vec::new();
    // On the heap: two of these in one future would put 16 KB on the task.
    let mut buf = vec![0_u8; 8192];
    loop {
        let n = pipe.read(&mut buf).await.map_err(|_| RunError::Io)?;
        if n == 0 {
            return Ok(kept);
        }
        let room = cap.saturating_sub(kept.len());
        if strict && n > room {
            return Err(RunError::TooLarge);
        }
        kept.extend_from_slice(buf.get(..n.min(room)).unwrap_or_default());
    }
}

#[cfg(test)]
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
            _ => None,
        }
    }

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
        let out = run_sandboxed(&spec, &tmp, &env).await.unwrap();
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
        let result = run_sandboxed(&spec, &dir.path().join("tmp"), &env).await;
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
            run_sandboxed(&spec, &tmp, &env).await,
            Err(RunError::TooLarge)
        );
        let quiet = script(dir.path(), "noisy", "head -c 9000 /dev/zero >&2; echo ok");
        let spec = ChildSpec {
            program: &quiet,
            ..spec
        };
        let out = run_sandboxed(&spec, &tmp, &env).await.unwrap();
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
            run_sandboxed(&spec, &dir.path().join("tmp"), &env).await,
            Err(RunError::Spawn(io::ErrorKind::NotFound))
        );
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
        let mut read = Box::pin(run_sandboxed(&spec, &tmp, &env));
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
