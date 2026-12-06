//! Process facts on Windows (NOM-321 part A): alive, start time, owner and command line for one pid, from
//! `sysinfo`, whose FFI (a Toolhelp snapshot, `OpenProcess`, `GetProcessTimes`, the PEB read of the command
//! line) stays inside the crate, so ours stays `deny(unsafe_code)`.
//!
//! Every call refreshes exactly the pid it asks about (plus this process, see [`refresh`]) with only the
//! fields it reads: never the whole table's details. The Toolhelp snapshot under it still lists every pid
//! (that is how Windows answers "does pid N exist"), but opens no other process.
//!
//! "Unknown" is never "dead": a process another user owns, or one running elevated, is in the snapshot
//! like any other, so it is alive; its unreadable facts come back as `None` (start time, command line).
//!
//! Not built yet (part B): the parent chain (`ppid` stays `Pid(0)`, "no parent", until it carries the
//! parent's start time: Windows leaves a dead parent's pid on the child and hands that pid to the next
//! process), the process list, the working directory and the open files. Those answer "unknown" in the
//! shape their contract has for an unreadable process (`None`, an empty list).

use std::path::PathBuf;

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::{Pid, Proc, THIS_USER, TtyDev};
use crate::base::clock::UnixSeconds;

/// What [`Proc::uid`] and [`Proc::euid`] hold for a process owned by another user, or whose owner cannot
/// be read: Windows names users by SID, not by number, so the only question a caller can ask is "same
/// user as us?" ([`THIS_USER`]).
const OTHER_USER: u32 = u32::MAX;

fn sys_pid(pid: Pid) -> sysinfo::Pid {
    sysinfo::Pid::from_u32(pid.0)
}

/// One Toolhelp snapshot, with `kind` read for `pid` and for this process. `None` when the snapshot itself
/// (or sysinfo's set-up) failed: this process is always in a good one, so its absence tells a failed
/// snapshot ("unknown") from a pid that is not running ("gone"). Pid 0 is the idle pseudo-process, never a
/// real one (as `kill(0, 0)` is never a process on Unix): `None` too, and the callers answer "no process".
fn refresh(pid: Pid, kind: ProcessRefreshKind) -> Option<System> {
    if pid.0 == 0 {
        return None;
    }
    let mut sys = System::new().ok()?;
    let me = sys_pid(Pid::current());
    let seen =
        sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[sys_pid(pid), me]), false, kind);
    (seen > 0).then_some(sys)
}

pub(super) fn process(pid: Pid) -> Option<Proc> {
    let sys = refresh(
        pid,
        ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
    )?;
    let target = sys.process(sys_pid(pid))?;
    let mine = sys
        .process(sys_pid(Pid::current()))
        .and_then(sysinfo::Process::user_id);
    let owner = if mine.is_some() && target.user_id() == mine {
        THIS_USER
    } else {
        OTHER_USER
    };
    // 0 = `GetProcessTimes` refused (an elevated or protected process): unknown, never "started at the
    // epoch", which would make any pid look older than every record and pass for its old process.
    let started_at = i64::try_from(target.start_time())
        .ok()
        .filter(|s| *s > 0)
        .map(UnixSeconds);
    Some(Proc {
        pid,
        ppid: Pid(0),
        tty: None,
        started_at,
        uid: owner,
        euid: owner,
        // An exited process whose handle someone still holds stays in the table with no threads; sysinfo
        // does not report the thread count. It has no command line, so every identity check reads it as
        // unreadable, and `alive` counts it as alive exactly like `kill(pid, 0)` counts a Unix zombie.
        zombie: false,
    })
}

/// In the snapshot = alive, whoever owns it (Unix: `EPERM` counts as alive). A failed snapshot is
/// "unknown", so alive too: nothing is reaped, taken over or replaced on a guess.
pub(super) fn alive(pid: Pid) -> bool {
    if pid.0 == 0 {
        return false;
    }
    refresh(pid, ProcessRefreshKind::nothing())
        .is_none_or(|sys| sys.process(sys_pid(pid)).is_some())
}

/// The arguments as Windows splits the process's command line (`CommandLineToArgvW`), joined by single
/// spaces like `ps -o args=` joins argv, so every matcher reads the same shape on every platform. `None`
/// when gone or unreadable (another user's or an elevated process: its memory cannot be read).
pub(super) fn command_line(pid: Pid) -> Option<String> {
    let sys = refresh(
        pid,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    )?;
    let mut args = sys.process(sys_pid(pid))?.cmd().iter();
    let mut line = args.next()?.to_string_lossy().into_owned();
    for arg in args {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
    }
    Some(line)
}

/// The hard stop: `sysinfo`'s kill is `taskkill.exe /PID <pid> /F` (Windows has no SIGTERM to catch, and a
/// console control event needs `unsafe`). Never the idle (0) or System (4) process. The program is named
/// bare inside the crate, which plan D86 rules out for our own spawns because `execvp` reads relative
/// `PATH` entries against the project folder; Rust's Windows lookup never does that: this binary's own
/// folder first, then the system folders (where `taskkill.exe` always is), `PATH` only after them.
pub(super) fn terminate(pid: Pid) -> bool {
    if pid.0 <= 4 {
        return false;
    }
    refresh(pid, ProcessRefreshKind::nothing())
        .and_then(|sys| sys.process(sys_pid(pid)).map(sysinfo::Process::kill))
        .unwrap_or(false)
}

pub(super) fn all_processes() -> Vec<Proc> {
    Vec::new()
}

pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

pub(super) fn cwd(_pid: Pid) -> Option<PathBuf> {
    None
}

pub(super) fn open_files(_pid: Pid) -> Vec<PathBuf> {
    Vec::new()
}

pub(super) fn tty_name(_dev: TtyDev) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::super::command_line as trimmed_command_line;
    use super::*;

    fn now_secs() -> i64 {
        i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap()
    }

    #[test]
    fn this_process() {
        let me = process(Pid::current()).expect("own process readable");
        assert_eq!(me.pid, Pid::current());
        assert_eq!((me.uid, me.euid), (THIS_USER, THIS_USER));
        assert!(
            me.started_at
                .is_some_and(|s| s.0 > 1_600_000_000 && s.0 <= now_secs())
        );
        assert!(alive(Pid::current()));
        let line = trimmed_command_line(Pid::current()).expect("own command line");
        let exe = std::env::current_exe().unwrap();
        let stem = exe.file_stem().unwrap().to_str().unwrap();
        assert!(line.contains(stem), "{line}");
    }

    #[test]
    fn a_child_alive_then_dead() {
        let before = now_secs();
        // `ping -n 37` runs for ~36 s; 37 makes its command line ours to recognise.
        let mut child = Command::new("ping")
            .args(["-n", "37", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let after = now_secs();
        let pid = Pid(child.id());

        assert!(alive(pid));
        let facts = process(pid).expect("our child is readable");
        assert_eq!(facts.euid, THIS_USER, "our child is ours");
        let started = facts.started_at.expect("our child's start time").0;
        // Whole seconds, truncated: allow the second boundary on each side.
        assert!(
            (before - 1..=after + 1).contains(&started),
            "{before} <= {started} <= {after}"
        );
        // A pid's identity is (pid, start time): the child started after this process did.
        let me = process(Pid::current()).unwrap().started_at.unwrap().0;
        assert!(started >= me);
        // The command line can lag the spawn by a moment while the child's loader fills it in.
        let mut line = None;
        for _ in 0..50 {
            line = trimmed_command_line(pid);
            if line.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let line = line.expect("our child's command line");
        assert!(line.ends_with("-n 37 127.0.0.1"), "{line}");

        assert!(terminate(pid), "taskkill /F on our own child");
        child.wait().unwrap();
        // Our `Child` holds a handle, and an exited process stays in the table until every handle closes.
        drop(child);
        let mut gone = false;
        for _ in 0..100 {
            if !alive(pid) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone, "a killed child reads as dead");
        assert_eq!(process(pid), None);
        assert_eq!(trimmed_command_line(pid), None);
        assert!(!terminate(pid));
    }

    #[test]
    fn unreadable_is_unknown_never_dead() {
        // Pid 4 is the System process: no user-mode memory, so no command line for anyone, and owned by
        // SYSTEM, not us. It exists, so it is alive, and its facts are "unknown", never a crash.
        let system = Pid(4);
        assert!(alive(system));
        let facts = process(system).expect("the System process exists");
        assert_eq!(facts.euid, OTHER_USER);
        assert!(facts.started_at.is_none_or(|s| s.0 <= now_secs()));
        assert_eq!(trimmed_command_line(system), None);
        assert!(!terminate(system), "never the System process");
    }

    #[test]
    fn no_such_process() {
        // Pid 0 is the idle pseudo-process; Windows pids are multiples of 4, so u32::MAX - 2 never exists.
        for pid in [Pid(0), Pid(u32::MAX - 2)] {
            assert!(!alive(pid), "{pid:?}");
            assert_eq!(process(pid), None);
            assert_eq!(trimmed_command_line(pid), None);
            assert!(!terminate(pid));
        }
    }
}
