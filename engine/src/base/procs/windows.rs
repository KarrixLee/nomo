//! Process facts on Windows (NOM-321, NOM-374): alive, start time, owner, command line, parent chain, working
//! folder and the process list.
//!
//! One pid is read straight from the kernel ([`windows_direct::read`], the audited `unsafe`): opened once, no
//! process-table snapshot, and its command line split by our own [`joined_args`], so shell32 never loads. A
//! paired hook asks three such questions (its parent, the helper check, the drainer check); as Toolhelp snapshots
//! through sysinfo they were ~12 of its 20 ms on a runner (NOM-348).
//!
//! The whole table (the parent chain [`table`], the process list with owners [`all_processes`], the program
//! files [`all_exe_paths`]) and the working folder still come from `sysinfo`, whose FFI stays inside the crate:
//! a table walk needs the snapshot anyway, and the parent chain is read from ONE snapshot of the whole table
//! rather than one per hop. Command lines are always ours, so every matcher reads the same text from every path.
//!
//! "Unknown" is never "dead": a process another user owns, or one running elevated or protected, is alive like
//! any other; its unreadable facts come back as `None` (start time), its owner as not ours, and another user's
//! command line is never read ([`command_of`]).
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

use super::windows_cmdline::joined_args;
use super::windows_direct::{self, Opened};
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

/// One Toolhelp snapshot through sysinfo, with `kind` read for `pid` and for this process: what [`terminate`]
/// and [`cwd`] still need. `None` when the snapshot itself (or sysinfo's set-up) failed: this process is always in
/// a good one, so its absence tells a failed snapshot ("unknown") from a pid that is not running ("gone"). Pid 0
/// is the idle pseudo-process, never a real one (as `kill(0, 0)` is never a process on Unix): `None` too.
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

/// The start time `GetProcessTimes` gave sysinfo. 0 = it refused (an elevated or protected process): unknown,
/// never "started at the epoch", which would make any pid look older than every record and pass for its old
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

/// The facts of one process in a sysinfo table ([`all_processes`]). `ppid` is the parent pid the snapshot names,
/// unchecked: the parent may be dead and its pid reused ([`walk`] and [`verified_parent`] check it).
fn facts(pid: Pid, p: &sysinfo::Process, mine: Option<&sysinfo::Uid>) -> Proc {
    let uid = owner(p, mine);
    Proc {
        pid,
        ppid: p.parent().map_or(Pid(0), our_pid),
        tty: None,
        started_at: started_at(p),
        uid,
        euid: uid,
        // An exited process is not in the table, whoever still holds a handle to it.
        zombie: false,
    }
}

/// `pid` read straight from the kernel ([`windows_direct::read`]), its command line too when `with_command` and
/// it is our own user's ([`command_of`]). Pid 0 is the idle pseudo-process, never a real one: gone.
fn read(pid: Pid, with_command: bool) -> Opened {
    if pid.0 == 0 {
        return Opened::Gone;
    }
    windows_direct::read(pid.0, my_owner().filter(|_| with_command))
}

/// This process's owner (its token's user SID), for "same user as us?" ([`proc_of`]).
/// Read once per process: a token's user never changes.
fn my_owner() -> Option<&'static [u8]> {
    static MINE: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    MINE.get_or_init(|| match windows_direct::read(Pid::current().0, None) {
        Opened::Read(facts) => facts.owner,
        Opened::Gone | Opened::Refused => None,
    })
    .as_deref()
}

/// A `FILETIME` start as whole seconds since the epoch, computed exactly as sysinfo's (a record written from one
/// is compared with the other). 0 or earlier is unknown, never "started at the epoch" ([`started_at`]).
fn started_at_ticks(ticks: u64) -> Option<UnixSeconds> {
    i64::try_from((ticks / 10_000_000).saturating_sub(11_644_473_600))
        .ok()
        .filter(|s| *s > 0)
        .map(UnixSeconds)
}

/// The facts of a pid read directly; `None` when no process has it. One that refused even the least access
/// right is alive with nothing known (protected, or the kernel would not say). The parent pid is the one the
/// kernel names, unchecked ([`verified_parent`] checks it).
fn proc_of(pid: Pid, opened: &Opened, mine: Option<&[u8]>) -> Option<Proc> {
    let unknown = Proc {
        pid,
        ppid: Pid(0),
        tty: None,
        started_at: None,
        uid: OTHER_USER,
        euid: OTHER_USER,
        zombie: false,
    };
    match opened {
        Opened::Gone => None,
        Opened::Refused => Some(unknown),
        Opened::Read(facts) => {
            let uid = if mine.is_some() && facts.owner.as_deref() == mine {
                THIS_USER
            } else {
                OTHER_USER
            };
            Some(Proc {
                ppid: Pid(facts.parent),
                started_at: facts.created.and_then(started_at_ticks),
                uid,
                euid: uid,
                // An exited process reads as gone (`windows_direct::read`), so never a zombie.
                zombie: false,
                ..unknown
            })
        }
    }
}

/// The command line of a pid read directly, joined like `ps -o args=` ([`joined_args`]); only for a process of
/// our own user. The kernel would hand over another user's too (it needs only the limited access right), but
/// sysinfo's read of the other process's memory never could, and macOS answers only for our own uid: no matcher
/// ever sees another user's agents: [`windows_direct::read`] copies it only for a process [`my_owner`] owns.
fn command_of(opened: &Opened) -> Option<String> {
    match opened {
        Opened::Read(facts) => joined_args(facts.command.as_deref()?),
        Opened::Gone | Opened::Refused => None,
    }
}

pub(super) fn process(pid: Pid) -> Option<Proc> {
    proc_of(pid, &read(pid, false), my_owner())
}

/// It opens, whoever owns it (Unix: `EPERM` counts as alive), or it refused even the least access right: alive
/// either way, so nothing is reaped, taken over or replaced on a guess.
pub(super) fn alive(pid: Pid) -> bool {
    !matches!(read(pid, false), Opened::Gone)
}

/// The command line, joined like `ps -o args=` ([`joined_args`]). `None` when gone or unreadable (a protected
/// process).
pub(super) fn command_line(pid: Pid) -> Option<String> {
    command_of(&read(pid, true))
}

/// [`process`] and [`command_line`] from ONE direct read: the helper check every hook makes.
pub(super) fn process_and_command_line(pid: Pid) -> Option<(Proc, Option<String>)> {
    let opened = read(pid, true);
    let facts = proc_of(pid, &opened, my_owner())?;
    Some((facts, command_of(&opened)))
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

/// [`super::ancestors`] on Windows: [`walk`] over one [`table`].
pub(super) fn ancestors(pid: Pid, max_depth: usize) -> Vec<Pid> {
    table().map_or_else(Vec::new, |sys| walk(&sys, pid, max_depth))
}

/// [`super::ancestor_commands`] on Windows: [`walk`] over one [`table`], then each ancestor's command line read
/// directly while the table's handles keep every pid in it from being reused: one snapshot, whatever the depth.
pub(super) fn ancestor_commands(pid: Pid, max_depth: usize) -> Vec<(Pid, Option<String>)> {
    let Some(sys) = table() else {
        return Vec::new();
    };
    walk(&sys, pid, max_depth)
        .into_iter()
        .map(|p| (p, command_line(p)))
        .collect()
}

/// The parent pid the kernel names for `pid`, unchecked (see [`Proc::ppid`]), from one direct read.
pub(super) fn parent_pid(pid: Pid) -> Option<Pid> {
    match read(pid, false) {
        Opened::Read(facts) => Some(Pid(facts.parent)),
        Opened::Gone | Opened::Refused => None,
    }
}

/// `pid`'s start time and the parent pid the kernel names for it, from one direct read; `None` when it is gone
/// or its start time cannot be read.
fn start_and_parent(pid: Pid) -> Option<(UnixSeconds, Pid)> {
    match read(pid, false) {
        Opened::Read(facts) => Some((facts.created.and_then(started_at_ticks)?, Pid(facts.parent))),
        Opened::Gone | Opened::Refused => None,
    }
}

/// `pid`'s parent and the parent's start time, when that parent is still the process that started `pid`
/// (it started no later than `pid`, as in [`walk`]); `None` when it has none, it is gone, or either start
/// time cannot be read. Two direct reads.
pub(super) fn verified_parent(pid: Pid) -> Option<(Pid, UnixSeconds)> {
    let (child_started, parent) = start_and_parent(pid)?;
    let parent = Some(parent).filter(|p| p.0 > 0 && *p != pid)?;
    let (started, _) = start_and_parent(parent)?;
    (started.0 <= child_started.0).then_some((parent, started))
}

/// `pid` still runs the process that started at `started` ([`runs_since`]).
pub(super) fn still_running(pid: Pid, started: UnixSeconds) -> bool {
    runs_since(&read(pid, false), started)
}

/// A read pid is still the process that started at `started`. One that refuses even the least access right has
/// no start time to compare, so false, as the snapshot this read replaces gave for a process whose start time it
/// could not read: a dead approval parent's pid handed to a SYSTEM process must withdraw the card, not hold it
/// to its deadline.
fn runs_since(opened: &Opened, started: UnixSeconds) -> bool {
    match opened {
        Opened::Read(facts) => facts.created.and_then(started_at_ticks) == Some(started),
        Opened::Refused | Opened::Gone => false,
    }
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

/// The command line of every process that answers (see [`command_line`]): one [`table`] for the pids, then each
/// read directly while the table's handles keep its pids from being reused. The helper's whole-table matchers,
/// never a hook.
pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    let Some(sys) = table() else {
        return Vec::new();
    };
    sys.processes()
        .keys()
        .filter_map(|pid| {
            let pid = our_pid(*pid);
            Some((pid, command_line(pid)?))
        })
        .collect()
}

/// The program file (`GetModuleFileNameEx`'s path) of every process whose image can be read, from one full
/// refresh: never a hook's (setup's uninstall finds what runs from the install folder with it).
pub(super) fn all_exe_paths() -> Vec<(Pid, PathBuf)> {
    let Ok(mut sys) = System::new() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        false,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    sys.processes()
        .iter()
        .filter_map(|(pid, p)| Some((our_pid(*pid), p.exe()?.to_path_buf())))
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

    /// The command line as sysinfo gives it: shell32's `CommandLineToArgvW`, the arguments joined by single spaces.
    /// The reference [`joined_args`] must match (`the_split_matches_command_line_to_argv`).
    fn sysinfo_command_line(pid: Pid) -> Option<String> {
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

    /// The facts sysinfo's snapshot gives for `pid` (parent, start time, owner), the reference the direct read
    /// must match.
    fn sysinfo_facts(pid: Pid) -> Option<Proc> {
        let sys = refresh(
            pid,
            ProcessRefreshKind::nothing().with_user(UpdateKind::Always),
        )?;
        let mine = sys
            .process(sys_pid(Pid::current()))
            .and_then(sysinfo::Process::user_id);
        Some(facts(pid, sys.process(sys_pid(pid))?, mine))
    }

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
        // An exited process reads as gone even while our `Child` holds a handle to it; the loop allows for the
        // exit itself taking a moment after `wait`.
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

    #[test]
    fn only_a_read_start_that_matches_still_runs() {
        let started = UnixSeconds(1_800_000_000);
        let ticks = |secs: u64| Some((secs + 11_644_473_600) * 10_000_000);
        let read_at = |created| {
            Opened::Read(windows_direct::Facts {
                parent: 8,
                created,
                owner: None,
                command: None,
            })
        };
        assert!(runs_since(&read_at(ticks(1_800_000_000)), started));
        assert!(
            !runs_since(&read_at(ticks(1_800_000_001)), started),
            "a reused pid"
        );
        assert!(
            !runs_since(&read_at(None), started),
            "no start time to match"
        );
        // A dead approval parent's pid now held by a SYSTEM process that refuses us: gone, never held open.
        assert!(!runs_since(&Opened::Refused, started));
        assert!(!runs_since(&Opened::Gone, started));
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
        drop(child);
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

    /// The direct read agrees with sysinfo's snapshot on this process and a child: parent, start time (a record
    /// written by an older build compares against it), owner, and the command line.
    #[test]
    fn the_direct_read_matches_the_snapshot() {
        let mut child = Command::new("ping")
            .args(["-n", "41", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = Pid(child.id());
        for p in [Pid::current(), pid] {
            let direct = process(p).unwrap();
            assert_eq!(Some(&direct), sysinfo_facts(p).as_ref(), "{p:?}");
            assert_eq!(direct.uid, THIS_USER);
            assert!(!direct.zombie);
            let line = eventually(|| command_line(p)).unwrap();
            assert_eq!(Some(&line), sysinfo_command_line(p).as_ref(), "{p:?}");
        }
        assert_eq!(parent_pid(pid), Some(Pid::current()));
        let me = process(Pid::current()).unwrap();
        assert_eq!(
            verified_parent(pid),
            Some((Pid::current(), me.started_at.unwrap()))
        );
        // The kernel ignores a pid's two low bits when it opens one: 4n + 1 must not read as process 4n.
        for odd in [Pid(pid.0 + 1), Pid(Pid::current().0 + 2)] {
            assert!(!alive(odd), "{odd:?}");
            assert_eq!(process(odd), None);
            assert_eq!(command_line(odd), None);
        }
        // Exited while our `Child` still holds its handle (so its pid cannot be reused): the direct read says
        // gone the moment `wait` returns, as every exit check needs.
        let started = process(pid).unwrap().started_at.unwrap();
        assert!(still_running(pid, started));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!alive(pid));
        assert_eq!(process(pid), None);
        assert_eq!(command_line(pid), None);
        assert!(!still_running(pid, started));
        // The snapshot drops it too, handle or not, but only once the kernel has finished tearing it down: it
        // can still list it for a moment after `wait` (CI run 48725169384), which is why no exit check reads it.
        eventually(|| sysinfo_facts(pid).is_none().then_some(()))
            .expect("the snapshot drops an exited process whose handle we hold");
        drop(child);
    }

    // THROWAWAY PROBE (removed before review): how long the snapshot keeps listing an exited child.
    #[test]
    fn probe_exit_visibility() {
        use std::time::Instant;
        fn one(hold: bool) -> (bool, bool, u128, bool) {
            let mut child = Command::new("ping")
                .args(["-n", "41", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = Pid(child.id());
            let started = eventually(|| process(pid).and_then(|p| p.started_at)).unwrap();
            let _ = eventually(|| command_line(pid));
            child.kill().unwrap();
            child.wait().unwrap();
            let kept = if hold {
                Some(child)
            } else {
                drop(child);
                None
            };
            let direct_alive = alive(pid);
            let t = Instant::now();
            let ours = |p: &Proc| p.started_at == Some(started) && p.ppid == Pid::current();
            let listed_at_once = sysinfo_facts(pid).is_some_and(|p| ours(&p));
            let mut never_gone = false;
            while sysinfo_facts(pid).is_some_and(|p| ours(&p)) {
                if t.elapsed() > Duration::from_secs(5) {
                    never_gone = true;
                    break;
                }
            }
            let us = t.elapsed().as_micros();
            drop(kept);
            (
                direct_alive,
                listed_at_once,
                if listed_at_once { us } else { 0 },
                never_gone,
            )
        }
        let mut report = Vec::new();
        for hold in [true, false] {
            let results: Vec<_> = (0..4)
                .map(|_| std::thread::spawn(move || (0..50).map(|_| one(hold)).collect::<Vec<_>>()))
                .collect::<Vec<_>>()
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect();
            let direct = results.iter().filter(|r| r.0).count();
            let listed: Vec<u128> = results.iter().filter(|r| r.1).map(|r| r.2).collect();
            let never = results.iter().filter(|r| r.3).count();
            report.push(format!(
                "\nhold={hold}: n={} direct_alive_after_wait={direct} snapshot_listed_after_wait={} gone_after_us={listed:?} never_gone_5s={never}",
                results.len(),
                listed.len()
            ));
        }
        panic!("PROBE{}", report.concat());
    }

    /// Our split against shell32's own `CommandLineToArgvW` (through sysinfo) on real command lines: `cmd /c`
    /// runs `ping` and ignores everything after `& rem`, so the tail can be any text, kept byte for byte in cmd's
    /// command line by `raw_arg`.
    #[test]
    fn the_split_matches_command_line_to_argv() {
        use std::os::windows::process::CommandExt as _;
        for tail in [
            "plain words",
            r#""quoted words" "" x"#,
            r#"a"b"" c d"#,
            r#""a""b c""#,
            r#"""" x y"#,
            r#"a\\\\"b c" d e"#,
            r#"a\\\"b c d"#,
            r#"a\\\b d"e f"g h"#,
            "tabs\there  and\t\tspaces   ",
            r#"trailing backslash\ "and \\" end\"#,
            r#""unterminated quote"#,
            "ünï cødé 日本",
        ] {
            let mut child = Command::new("cmd")
                .args(["/d", "/c"])
                .raw_arg(format!("ping -n 5 127.0.0.1 & rem {tail}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = Pid(child.id());
            let ours = eventually(|| command_line(pid)).unwrap();
            assert_eq!(Some(&ours), sysinfo_command_line(pid).as_ref(), "{tail}");
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    /// The lookups a hook makes, timed on this test's real chain (cargo, the CI shell, the runner): every
    /// paired hook reads its parent (`HookEnv::from_process`) and checks the helper named in the pidfile
    /// (`ownership::holder`: its facts and command line; cargo stands in for it here); the first hook of a
    /// never-tracked session also reads the parent's command line and the chain (`hook_command`,
    /// `ancestor_commands`). Target: under 5 ms per hook (NOM-321). The engine-windows job runs it alone and
    /// prints the numbers, with sysinfo's one-snapshot form of the helper check beside it (NOM-374).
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
            let (_, command) = super::super::process_and_command_line(parent, |_| true).unwrap();
            assert!(command.is_some());
            start.elapsed()
        };
        let snapshot_check = || {
            let start = Instant::now();
            let parent = parent_of_this_process();
            assert!(sysinfo_facts(parent).is_some());
            assert!(sysinfo_command_line(parent).is_some());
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
        snapshot_check();
        // The two forms of the helper check alternate, so a runner that slows down part-way slows both.
        let (mut after_runs, mut before_runs) = (Vec::new(), Vec::new());
        for _ in 0..30 {
            after_runs.push(every_hook());
            before_runs.push(snapshot_check());
        }
        let (every_lo, every, hi) = median(after_runs);
        eprintln!(
            "every hook (parent + helper check, read directly): median {every:?}, min {every_lo:?}, max {hi:?}"
        );
        let (before_lo, before, hi) = median(before_runs);
        eprintln!(
            "the same through sysinfo snapshots (before NOM-374): median {before:?}, min {before_lo:?}, max {hi:?}"
        );
        let depth = with_chain().1;
        let (first_lo, first, hi) = median((0..30).map(|_| with_chain().0).collect());
        eprintln!(
            "with the chain ({depth} ancestors): median {first:?}, min {first_lo:?}, max {hi:?}"
        );
        let (snapshot_lo, snapshot, _) = median(
            (0..30)
                .map(|_| {
                    let start = Instant::now();
                    refresh(Pid(u32::MAX - 3), ProcessRefreshKind::nothing());
                    start.elapsed()
                })
                .collect(),
        );
        let processes = table().map_or(0, |sys| sys.processes().len());
        let (whole_lo, whole, _) = median(
            (0..30)
                .map(|_| {
                    let start = Instant::now();
                    table();
                    start.elapsed()
                })
                .collect(),
        );
        eprintln!(
            "one snapshot {snapshot:?} (min {snapshot_lo:?}); the whole table ({processes} processes) {whole:?} (min {whole_lo:?})"
        );
        // No fixed milliseconds: a shared runner can be 2-3x slower than another (PR #118's run took 17.6 ms
        // for the chain against a 15 ms limit), so every bound is a count of this run's own snapshots, and
        // each side is a min of 30 (the run least disturbed by the runner). The 5 ms target (NOM-321) is
        // printed, not asserted.
        // - A paired hook reads two processes directly and takes no snapshot (NOM-374): below ONE snapshot, and
        //   below the snapshot form measured alternately in this same run.
        assert!(
            every_lo < snapshot_lo,
            "every hook {every_lo:?} not below one snapshot {snapshot_lo:?}"
        );
        assert!(
            every_lo < before_lo,
            "every hook {every_lo:?} not below the snapshot form {before_lo:?}"
        );
        // - The chain is one whole table plus direct reads of the parent and each ancestor; twice one table
        //   and a snapshot is a regression guard that scales with the runner.
        assert!(
            first_lo < (snapshot_lo + whole_lo) * 2,
            "with the chain {first_lo:?} against snapshot {snapshot_lo:?} and table {whole_lo:?}"
        );
    }
}
