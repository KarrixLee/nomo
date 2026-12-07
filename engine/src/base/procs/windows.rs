//! Process facts on Windows (NOM-321): alive, start time, owner, command line, parent chain, working folder
//! and the process list, from `sysinfo`, whose FFI (a Toolhelp snapshot, `OpenProcess`, `GetProcessTimes`,
//! the PEB reads of the command line and working folder) stays inside the crate, so ours stays
//! `deny(unsafe_code)`.
//!
//! A one-pid call refreshes exactly the pid it asks about with only the fields it reads. The Toolhelp
//! snapshot under it still lists every pid (that is how Windows answers "does pid N exist, and who is its
//! parent"), and that list is the cost: ~1.7 ms per snapshot on CI, whatever is read from it. So a hook's
//! usual lookups (its parent, the parent's command line) are one snapshot each, and the parent chain is
//! read from ONE snapshot of the whole table ([`table`]) rather than one per hop. The process list with
//! command lines ([`all_command_lines`]) and owners ([`all_processes`]) is the helper's, never a hook's.
//!
//! "Unknown" is never "dead": a process another user owns, or one running elevated, is in the snapshot
//! like any other, so it is alive; its unreadable facts come back as `None` (start time, command line).
//!
//! Windows leaves a dead parent's pid on its children and hands that pid to the next process, so a parent
//! pid alone proves nothing. A parent counts only when it started no later than its child ([`walk`],
//! [`verified_parent`]), and "is my parent still there?" compares the parent's pid AND start time
//! ([`still_running`]).
//!
//! No terminal device: [`Proc::tty`] is always `None`, so [`terminal_command_lines`] is empty and
//! [`tty_name`] never names one (Claude Code's headless rules read the command line only:
//! `agents/claude.rs`). [`open_files`] is empty: only the Codex rollout reads it (a later milestone).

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

fn our_pid(pid: sysinfo::Pid) -> Pid {
    Pid(pid.as_u32())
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

/// The start time `GetProcessTimes` gave. 0 = it refused (an elevated or protected process): unknown, never
/// "started at the epoch", which would make any pid look older than every record and pass for its old
/// process.
fn started_at(p: &sysinfo::Process) -> Option<UnixSeconds> {
    i64::try_from(p.start_time())
        .ok()
        .filter(|s| *s > 0)
        .map(UnixSeconds)
}

/// The owner as [`Proc::uid`] holds it: [`THIS_USER`] when it is `mine`, else [`OTHER_USER`].
fn owner(p: &sysinfo::Process, mine: Option<&sysinfo::Uid>) -> u32 {
    if mine.is_some() && p.user_id() == mine {
        THIS_USER
    } else {
        OTHER_USER
    }
}

/// The facts of one process. `ppid` is the parent pid the snapshot names, unchecked: the parent may be
/// dead and its pid reused ([`walk`] and [`verified_parent`] check it).
fn facts(pid: Pid, p: &sysinfo::Process, mine: Option<&sysinfo::Uid>) -> Proc {
    let uid = owner(p, mine);
    Proc {
        pid,
        ppid: p.parent().map_or(Pid(0), our_pid),
        tty: None,
        started_at: started_at(p),
        uid,
        euid: uid,
        // An exited process whose handle someone still holds stays in the table with no threads; sysinfo
        // does not report the thread count. It has no command line, so every identity check reads it as
        // unreadable, and `alive` counts it as alive exactly like `kill(pid, 0)` counts a Unix zombie.
        zombie: false,
    }
}

pub(super) fn process(pid: Pid) -> Option<Proc> {
    let sys = refresh(
        pid,
        ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
    )?;
    let mine = sys
        .process(sys_pid(Pid::current()))
        .and_then(sysinfo::Process::user_id);
    Some(facts(pid, sys.process(sys_pid(pid))?, mine))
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

/// The arguments as Windows split the command line (`CommandLineToArgvW`), joined by single spaces like
/// `ps -o args=` joins argv, so every matcher reads the same shape on every platform. `None` when there
/// are none (unreadable).
fn joined(args: &[std::ffi::OsString]) -> Option<String> {
    let mut args = args.iter();
    let mut line = args.next()?.to_string_lossy().into_owned();
    for arg in args {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
    }
    Some(line)
}

/// The command line, joined like `ps -o args=` ([`joined`]). `None` when gone or unreadable (another
/// user's or an elevated process: its memory cannot be read).
pub(super) fn command_line(pid: Pid) -> Option<String> {
    let sys = refresh(
        pid,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    )?;
    joined(sys.process(sys_pid(pid))?.cmd())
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

/// The whole process table with every process's parent and start time, from ONE snapshot. Each Toolhelp
/// snapshot costs about as much as the kernel's whole list (~1.7 ms on CI), so a walk of one snapshot per
/// hop (~20 on a typical chain) cost ~38 ms; opening every process once is cheaper than that. `None` when
/// the snapshot failed.
fn table() -> Option<System> {
    let mut sys = System::new().ok()?;
    let seen = sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing(),
    );
    (seen > 0).then_some(sys)
}

/// `pid`'s ancestors in a loaded table ([`super::ancestors`]' walk: at most `max_depth` hops, stopping at pid
/// ≤ 1, a cycle or a process that cannot be read), where a hop also ends the chain when the parent started
/// after its child: Windows keeps a dead parent's pid on the child and gives the pid to the next process,
/// which starts later. A start time that cannot be read proves nothing, so it ends the chain too. Whole
/// seconds: a pid reused within the child's own start second would pass. `sys` holds a handle to every
/// process it read, so no pid in it can be reused while it lives.
fn walk(sys: &System, pid: Pid, max_depth: usize) -> Vec<Pid> {
    let mut chain = Vec::new();
    let Some(mut child) = sys.process(sys_pid(pid)) else {
        return chain;
    };
    for _ in 0..max_depth {
        let Some(cur) = child
            .parent()
            .map(our_pid)
            .filter(|p| p.0 > 1 && *p != pid && !chain.contains(p))
        else {
            break;
        };
        let Some(parent) = sys.process(sys_pid(cur)) else {
            break;
        };
        let started_first = started_at(parent)
            .zip(started_at(child))
            .is_some_and(|(parent, child)| parent.0 <= child.0);
        if !started_first {
            break;
        }
        chain.push(cur);
        child = parent;
    }
    chain
}

/// [`super::terminate_tree`] on Windows: hard-stop `root` (when it is still the process that started at
/// `root_started`) and every process it started, and theirs, by [`terminate`]'s `taskkill /F`, root first so
/// it starts no more. Who started whom comes from one [`table`] per round: a process belongs to the tree
/// when its parent pid is in the tree and it started no earlier than that parent (Windows leaves a dead
/// parent's pid on its children and reuses it, so an older process naming the pid belongs to an earlier
/// owner). The killed stay in the tree, so a second round finds a child one of them started between the
/// snapshot and its kill. Returns how many processes the tree held.
///
/// ponytail: two rounds of snapshots, so a process started after the second one escapes, and start times
/// are whole seconds. A job object (NOM-343) closes both; it replaces this body, not the callers.
pub(super) fn terminate_tree(root: Pid, root_started: UnixSeconds) -> usize {
    if root.0 <= 4 {
        return 0;
    }
    let mut tree = vec![(root, root_started)];
    let mut killed: Vec<Pid> = Vec::new();
    for _ in 0..2 {
        let Some(sys) = table() else {
            break;
        };
        // Grow the tree to a fixed point: each pass adds the children of what is already in it.
        loop {
            let before = tree.len();
            for (pid, p) in sys.processes() {
                let pid = our_pid(*pid);
                let (Some(parent), Some(started)) = (p.parent().map(our_pid), started_at(p)) else {
                    continue;
                };
                // A tree member's pid now held by a different process (killed, then reused) is not it.
                let reused = sys
                    .process(sys_pid(parent))
                    .and_then(started_at)
                    .is_some_and(|now| tree.iter().all(|(t, s)| *t != parent || *s != now));
                let parent_in_tree = !reused
                    && tree
                        .iter()
                        .any(|(t, t_started)| *t == parent && t_started.0 <= started.0);
                if parent_in_tree && pid.0 > 4 && !tree.iter().any(|(t, _)| *t == pid) {
                    tree.push((pid, started));
                }
            }
            if tree.len() == before {
                break;
            }
        }
        let mut stopped_any = false;
        for (pid, started) in &tree {
            if killed.contains(pid) {
                continue;
            }
            // Still the process the tree means (the root may be gone and its pid reused).
            let same = sys
                .process(sys_pid(*pid))
                .is_some_and(|p| started_at(p) == Some(*started));
            if same
                && sys
                    .process(sys_pid(*pid))
                    .is_some_and(sysinfo::Process::kill)
            {
                stopped_any = true;
            }
            killed.push(*pid);
        }
        if !stopped_any {
            break;
        }
    }
    killed.len()
}

/// [`super::ancestors`] on Windows: [`walk`] over one [`table`].
pub(super) fn ancestors(pid: Pid, max_depth: usize) -> Vec<Pid> {
    table().map_or_else(Vec::new, |sys| walk(&sys, pid, max_depth))
}

/// [`super::ancestor_commands`] on Windows: [`walk`] over one [`table`], then the chain's command lines
/// from one more snapshot that opens only the chain: two snapshots in all, whatever the depth.
pub(super) fn ancestor_commands(pid: Pid, max_depth: usize) -> Vec<(Pid, Option<String>)> {
    let Some(mut sys) = table() else {
        return Vec::new();
    };
    let chain = walk(&sys, pid, max_depth);
    let wanted: Vec<sysinfo::Pid> = chain.iter().map(|p| sys_pid(*p)).collect();
    if !wanted.is_empty() {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&wanted),
            false,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
    }
    chain
        .into_iter()
        .map(|p| (p, sys.process(sys_pid(p)).and_then(|x| joined(x.cmd()))))
        .collect()
}

/// The parent pid the snapshot names for `pid`, unchecked (see [`Proc::ppid`]), from one snapshot that
/// opens only `pid`.
pub(super) fn parent_pid(pid: Pid) -> Option<Pid> {
    refresh(pid, ProcessRefreshKind::nothing())?
        .process(sys_pid(pid))?
        .parent()
        .map(our_pid)
}

/// `pid`'s parent and the parent's start time, when that parent is still the process that started `pid`
/// (it started no later than `pid`, as in [`walk`]); `None` when it has none, it is gone, or either start
/// time cannot be read. Two snapshots, each opening one process: cheaper than a [`table`].
pub(super) fn verified_parent(pid: Pid) -> Option<(Pid, UnixSeconds)> {
    let mut sys = System::new().ok()?;
    let mut read = |pid: Pid| {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid(pid)]),
            false,
            ProcessRefreshKind::nothing(),
        );
        let p = sys.process(sys_pid(pid))?;
        Some((started_at(p)?, p.parent().map(our_pid)))
    };
    let (child_started, parent) = read(pid)?;
    let parent = parent.filter(|p| p.0 > 0 && *p != pid)?;
    let (started, _) = read(parent)?;
    (started.0 <= child_started.0).then_some((parent, started))
}

/// `pid` still runs the process that started at `started`. A failed snapshot is "unknown", so true: an
/// approval hold is never abandoned on a guess.
pub(super) fn still_running(pid: Pid, started: UnixSeconds) -> bool {
    refresh(pid, ProcessRefreshKind::nothing()).is_none_or(|sys| {
        sys.process(sys_pid(pid))
            .is_some_and(|p| started_at(p) == Some(started))
    })
}

/// Every process with its facts (owner included), from one full refresh. A parent pid is kept only when
/// that parent is in the table and did not start after its child; else `Pid(0)`, "no parent" (see
/// [`walk`]; a parent whose start time cannot be read is kept, as the table gives no better answer).
pub(super) fn all_processes() -> Vec<Proc> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
    );
    let mine = sys
        .process(sys_pid(Pid::current()))
        .and_then(sysinfo::Process::user_id);
    let table = sys.processes();
    table
        .iter()
        .filter(|(pid, _)| pid.as_u32() != 0)
        .map(|(pid, p)| {
            let mut proc = facts(our_pid(*pid), p, mine);
            let parent = table.get(&sys_pid(proc.ppid));
            let younger = parent
                .and_then(started_at)
                .zip(proc.started_at)
                .is_some_and(|(parent, child)| parent.0 > child.0);
            if parent.is_none() || younger {
                proc.ppid = Pid(0);
            }
            proc
        })
        .collect()
}

/// The command line of every process whose memory we can read (see [`command_line`]), from one full
/// refresh: the helper's whole-table matchers, never a hook.
pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    sys.processes()
        .iter()
        .filter_map(|(pid, p)| Some((our_pid(*pid), joined(p.cmd())?)))
        .collect()
}

/// Empty: no Windows process has a controlling terminal ([`Proc::tty`] is always `None`).
pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

/// The working folder from the process's parameters block, without the trailing `\` Windows keeps on it
/// (`C:\work\` reads `C:\work`, as `/proc/<pid>/cwd` and macOS give it; a drive root stays `C:\`). `None`
/// when gone or unreadable.
pub(super) fn cwd(pid: Pid) -> Option<PathBuf> {
    let sys = refresh(
        pid,
        ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always),
    )?;
    let raw = sys.process(sys_pid(pid))?.cwd()?;
    let path: PathBuf = raw.components().collect();
    (!path.as_os_str().is_empty()).then_some(path)
}

/// Empty: only the Codex rollout reads open files (a later milestone).
pub(super) fn open_files(_pid: Pid) -> Vec<PathBuf> {
    Vec::new()
}

/// `None`: Windows has no terminal devices ([`Proc::tty`] is always `None`).
pub(super) fn tty_name(_dev: TtyDev) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::super::command_line as trimmed_command_line;
    use super::super::{
        ANCESTOR_DEPTH, ParentAtStart, ancestor_commands as trimmed_ancestor_commands,
        parent_of_this_process,
    };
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

    /// Poll `f` for up to 5 s (a spawn or an exit reaches the process table a moment late).
    fn eventually<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
        for _ in 0..250 {
            if let Some(v) = f() {
                return Some(v);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    #[test]
    fn this_process_and_its_parent() {
        let parent = ParentAtStart::read();
        let me = process(Pid::current()).unwrap();
        assert_eq!(parent_of_this_process(), me.ppid, "cargo started us");
        assert_ne!(me.ppid, Pid(0));
        assert!(!parent.gone());
        let chain = ancestors(Pid::current(), ANCESTOR_DEPTH);
        assert_eq!(chain.first(), Some(&me.ppid));
        let with_commands = trimmed_ancestor_commands(Pid::current(), ANCESTOR_DEPTH);
        let pids: Vec<Pid> = with_commands.iter().map(|(p, _)| *p).collect();
        assert_eq!(pids, chain);
        let cargo = with_commands.first().and_then(|(_, c)| c.as_deref());
        assert_eq!(cargo, trimmed_command_line(me.ppid).as_deref());
        assert!(cargo.is_some_and(|c| c.contains("cargo")), "{cargo:?}");
        assert_eq!(
            cwd(Pid::current()).map(|c| c.canonicalize().unwrap()),
            Some(std::env::current_dir().unwrap().canonicalize().unwrap())
        );
        assert!(
            all_processes()
                .iter()
                .any(|p| p.pid == Pid::current() && p.ppid == me.ppid)
        );
        let lines = all_command_lines();
        let mine = lines.iter().find(|(pid, _)| *pid == Pid::current());
        let exe = std::env::current_exe().unwrap();
        let stem = exe.file_stem().unwrap().to_str().unwrap();
        assert!(
            mine.is_some_and(|(_, line)| line.contains(stem)),
            "{mine:?}"
        );
        assert!(terminal_command_lines().is_empty(), "no tty on Windows");
        assert_eq!(cwd(Pid(0)), None);
    }

    /// A child, then a grandchild: the chain, the parent's identity and the working folder; then the parent
    /// is killed, and Windows leaves its pid on the grandchild while every check reads it as gone.
    #[test]
    fn a_parent_chain_then_a_dead_parent() {
        let dir = crate::base::fsx::testdir::TestDir::new("procs-chain");
        // `cmd /c` waits for its command, so `ping` is cmd's child and our grandchild; 38 makes it ours.
        let mut child = Command::new("cmd")
            .args(["/d", "/c", "ping -n 38 127.0.0.1"])
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let parent = Pid(child.id());
        let grandchild = eventually(|| {
            all_processes()
                .into_iter()
                .find(|p| p.ppid == parent)
                .map(|p| p.pid)
        })
        .expect("cmd started ping");
        let line = eventually(|| trimmed_command_line(grandchild)).unwrap();
        assert!(line.ends_with("-n 38 127.0.0.1"), "{line}");

        let chain = ancestors(grandchild, ANCESTOR_DEPTH);
        assert_eq!(
            chain.get(..2),
            Some(&[parent, Pid::current()][..]),
            "{chain:?}"
        );
        let parent_started = process(parent).unwrap().started_at.unwrap();
        assert_eq!(verified_parent(grandchild), Some((parent, parent_started)));
        assert!(still_running(parent, parent_started));
        assert!(
            !still_running(parent, UnixSeconds(parent_started.0 - 1)),
            "another start = another process"
        );
        let same_folder =
            |pid| cwd(pid).and_then(|c| c.canonicalize().ok()) == dir.path().canonicalize().ok();
        assert!(same_folder(parent), "{:?}", cwd(parent));
        assert!(same_folder(grandchild), "{:?}", cwd(grandchild));

        child.kill().unwrap();
        child.wait().unwrap();
        drop(child); // our handle keeps an exited process in the table
        eventually(|| (!still_running(parent, parent_started)).then_some(()))
            .expect("a killed parent reads as gone");
        // Windows keeps the dead parent's pid on the child; none of the checks follow it.
        assert_eq!(process(grandchild).map(|p| p.ppid), Some(parent));
        assert_eq!(verified_parent(grandchild), None);
        assert_eq!(ancestors(grandchild, ANCESTOR_DEPTH), Vec::<Pid>::new());
        assert!(
            all_processes()
                .iter()
                .any(|p| p.pid == grandchild && p.ppid == Pid(0))
        );

        assert!(terminate(grandchild));
    }

    /// The lookups a hook makes, timed on this test's real chain (cargo, the CI shell, the runner): every
    /// hook reads its parent and the parent's command line (`HookEnv::from_process`, `hook_command`); the
    /// first hook of a never-tracked session also reads the chain (`ancestor_commands`). Target: under 5 ms
    /// per hook (NOM-321). The engine-windows job runs it alone and prints the numbers.
    #[test]
    #[ignore = "timing: the engine-windows CI job runs it alone with --nocapture"]
    #[expect(
        clippy::print_stderr,
        reason = "the measurement is the point: the CI log carries it"
    )]
    fn hook_lookups_timing() {
        use std::time::Instant;
        fn median(mut runs: Vec<Duration>) -> (Duration, Duration, Duration) {
            runs.sort();
            (runs[0], runs[runs.len() / 2], runs[runs.len() - 1])
        }
        let every_hook = || {
            let start = Instant::now();
            let parent = parent_of_this_process();
            assert!(trimmed_command_line(parent).is_some());
            start.elapsed()
        };
        let with_chain = || {
            let start = Instant::now();
            let parent = parent_of_this_process();
            assert!(trimmed_command_line(parent).is_some());
            let chain = trimmed_ancestor_commands(parent, ANCESTOR_DEPTH);
            (start.elapsed(), chain.len())
        };
        every_hook(); // warm the loader and the file cache, as a hook's second run is
        let (lo, every, hi) = median((0..30).map(|_| every_hook()).collect());
        eprintln!(
            "every hook (parent + its command line): median {every:?}, min {lo:?}, max {hi:?}"
        );
        let depth = with_chain().1;
        let (lo, first, hi) = median((0..30).map(|_| with_chain().0).collect());
        eprintln!("with the chain ({depth} ancestors): median {first:?}, min {lo:?}, max {hi:?}");
        let (_, snapshot, _) = median(
            (0..30)
                .map(|_| {
                    let start = Instant::now();
                    alive(Pid(u32::MAX - 2));
                    start.elapsed()
                })
                .collect(),
        );
        let processes = table().map_or(0, |sys| sys.processes().len());
        let (_, whole, _) = median(
            (0..30)
                .map(|_| {
                    let start = Instant::now();
                    table();
                    start.elapsed()
                })
                .collect(),
        );
        eprintln!("one snapshot {snapshot:?}; the whole table ({processes} processes) {whole:?}");
        assert!(every < Duration::from_millis(5), "every hook: {every:?}");
        // The chain's floor with sysinfo is two snapshots plus opening every process once for its start
        // time (CI: ~9.5 ms with 155 processes, debug build). A regression guard, not the target: under
        // 5 ms needs the one `NtQuerySystemInformation` call that returns every parent and start time
        // without opening a process, which is FFI our code does not do (RUST-STYLE 4).
        assert!(
            first < Duration::from_millis(15),
            "with the chain: {first:?}"
        );
    }
}
