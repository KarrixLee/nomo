//! Process facts on Windows (NOM-321, NOM-374, AV audit item 1): alive, start time, owner, command line, parent
//! chain, program files and the process list.
//!
//! Everything comes from [`windows_direct`] (the audited `unsafe`): one pid read straight from the kernel, opened
//! once with the least access right there is, its command line split by our own [`joined_args`] (shell32 never
//! loads); the pids of a whole-table read from one Toolhelp snapshot ([`windows_direct::list`]), which opens no
//! process. No process is ever opened with `PROCESS_VM_READ`, and no other process's memory is read: sysinfo's
//! table opened EVERY process, `lsass.exe` included, with `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`, the
//! classic first step of credential theft to a behaviour engine (Bitdefender deleted Nomo Desktop on the owner's
//! test PC). Each caller opens only the processes it asks about: the parent chain its own ancestors
//! ([`walk`]), the uninstall the processes named like ours ([`exe_paths`]).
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
//! `agents/claude.rs`). [`open_files`] is empty and [`cwd`] is `None`: another process's open files and working
//! folder can only be read from its memory, and only the Codex rollout fallbacks ask (a later milestone).

use std::path::PathBuf;

use super::windows_cmdline::joined_args;
use super::windows_direct::{self, Facts, Opened, Texts};
use super::{Pid, Proc, THIS_USER, TtyDev};
use crate::base::clock::UnixSeconds;

/// What [`Proc::uid`] and [`Proc::euid`] hold for a process owned by another user, or whose owner cannot
/// be read: Windows names users by SID, not by number, so the only question a caller can ask is "same
/// user as us?" ([`THIS_USER`]).
const OTHER_USER: u32 = u32::MAX;

/// `pid` read straight from the kernel ([`windows_direct::read`]), its command line too when `with_command` and
/// it is our own user's ([`command_of`]). Pid 0 is the idle pseudo-process, never a real one: gone.
fn read(pid: Pid, with_command: bool) -> Opened {
    if pid.0 == 0 {
        return Opened::Gone;
    }
    let texts = my_owner().filter(|_| with_command).map(|owner| Texts {
        owner,
        command: true,
        image: false,
    });
    windows_direct::read(pid.0, texts)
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

/// A `FILETIME` start as whole seconds since the epoch, computed exactly as sysinfo's (a record written by an older
/// build, which read it through sysinfo, is compared with it). 0 or earlier is unknown, never "started at the
/// epoch", which would make any pid look older than every record and pass for its old process.
fn started_at_ticks(ticks: u64) -> Option<UnixSeconds> {
    i64::try_from((ticks / 10_000_000).saturating_sub(11_644_473_600))
        .ok()
        .filter(|s| *s > 0)
        .map(UnixSeconds)
}

/// The start of a read process ([`started_at_ticks`]); `None` when the kernel did not say.
fn started(facts: &Facts) -> Option<UnixSeconds> {
    facts.created.and_then(started_at_ticks)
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
                started_at: started(facts),
                uid,
                euid: uid,
                // An exited process reads as gone (`windows_direct::read`), so never a zombie.
                zombie: false,
                ..unknown
            })
        }
    }
}

/// The command line a read process carried, joined like `ps -o args=` ([`joined_args`]).
fn joined(facts: &Facts) -> Option<String> {
    joined_args(facts.command.as_deref()?)
}

/// The command line of a pid read directly, joined like `ps -o args=` ([`joined_args`]); only for a process of
/// our own user. The kernel would hand over another user's too (it needs only the limited access right), but
/// sysinfo's read of the other process's memory never could, and macOS answers only for our own uid: no matcher
/// ever sees another user's agents: [`windows_direct::read`] copies it only for a process [`my_owner`] owns.
fn command_of(opened: &Opened) -> Option<String> {
    match opened {
        Opened::Read(facts) => joined(facts),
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

/// The hard stop: [`windows_direct::terminate`] (Windows has no SIGTERM to catch, and a console control event
/// reaches only a console sharer). In-process, never a `taskkill.exe` child: a console program that ends
/// processes is one more thing a behaviour engine scores. Never the idle (0) or System (4) process.
pub(super) fn terminate(pid: Pid) -> bool {
    pid.0 > 4 && windows_direct::terminate(pid.0, |_| true)
}

/// [`terminate`], only while `pid` runs the process that started at `started`, checked on the handle the stop
/// goes through ([`windows_direct::terminate`]): no gap between the check and the stop for the pid to be reused.
pub(super) fn terminate_started(pid: Pid, started: UnixSeconds) -> bool {
    pid.0 > 4 && windows_direct::terminate(pid.0, |created| started_at_is(created, started))
}

/// A process's `FILETIME` start ([`windows_direct::Facts::created`]) is `started`: the same whole second. An
/// unknown start never is.
fn started_at_is(created: Option<u64>, started: UnixSeconds) -> bool {
    created.and_then(started_at_ticks) == Some(started)
}

/// A chain hop counts only when the parent started no later than its child ([`walk`]): a later one got a dead
/// parent's pid. Either start unknown proves nothing, so the hop does not count.
fn started_first(parent: &Facts, child: &Facts) -> bool {
    started(parent)
        .zip(started(child))
        .is_some_and(|(parent, child)| parent.0 <= child.0)
}

/// `pid`'s ancestors ([`super::ancestors`]' walk: at most `max_depth` hops, stopping at pid ≤ 1, a cycle or a
/// process that cannot be read), each with its command line when `with_commands`. A hop also ends the chain when
/// the parent started after its child: Windows keeps a dead parent's pid on the child and gives the pid to the
/// next process, which starts later. A start time that cannot be read proves nothing, so it ends the chain too.
/// Whole seconds: a pid reused within the child's own start second would pass.
///
/// Each hop is ONE direct read of that process (its parent pid, start time and command line from one handle), so
/// only the chain's own processes are opened and a command line always belongs to the process whose start was
/// checked. No snapshot: a direct read costs microseconds, a whole-table read milliseconds.
fn walk(pid: Pid, max_depth: usize, with_commands: bool) -> Vec<(Pid, Option<String>)> {
    let mut chain: Vec<(Pid, Option<String>)> = Vec::new();
    let Opened::Read(mut child) = read(pid, false) else {
        return chain;
    };
    for _ in 0..max_depth {
        let cur = Pid(child.parent);
        if cur.0 <= 1 || cur == pid || chain.iter().any(|(p, _)| *p == cur) {
            break;
        }
        let Opened::Read(parent) = read(cur, with_commands) else {
            break;
        };
        if !started_first(&parent, &child) {
            break;
        }
        chain.push((cur, joined(&parent)));
        child = parent;
    }
    chain
}

/// [`super::ancestors`] on Windows: [`walk`].
pub(super) fn ancestors(pid: Pid, max_depth: usize) -> Vec<Pid> {
    walk(pid, max_depth, false)
        .into_iter()
        .map(|(p, _)| p)
        .collect()
}

/// [`super::ancestor_commands`] on Windows: [`walk`], each ancestor's command line read with its facts.
pub(super) fn ancestor_commands(pid: Pid, max_depth: usize) -> Vec<(Pid, Option<String>)> {
    walk(pid, max_depth, true)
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
        Opened::Read(facts) => Some((started(&facts)?, Pid(facts.parent))),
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
fn runs_since(opened: &Opened, started_at: UnixSeconds) -> bool {
    match opened {
        Opened::Read(facts) => started_at_is(facts.created, started_at),
        Opened::Refused | Opened::Gone => false,
    }
}

/// A whole-table read never opens the Local Security Authority, not even with the least access right: any open
/// of `lsass.exe` is what behaviour engines watch for credential theft, and it is SYSTEM's, so its command line
/// was never ours to read.
fn never_opened(exe: &str) -> bool {
    exe.eq_ignore_ascii_case("lsass.exe")
}

/// The command line of every process of ours that answers (see [`command_line`]): the pids from one
/// [`windows_direct::list`], which opens nothing, then each read directly with the least access right (owner and
/// text from the same handle). The helper's whole-table matchers, never a hook.
pub(super) fn all_command_lines() -> Vec<(Pid, String)> {
    windows_direct::list()
        .into_iter()
        .filter(|p| !never_opened(&p.exe))
        .filter_map(|p| {
            let pid = Pid(p.pid);
            Some((pid, command_line(pid)?))
        })
        .collect()
}

/// The start time and program file of each of our own processes whose program's file name `named` accepts (the
/// start, read with the path, is what a stop of it checks: [`terminate_started`]): the names from one
/// [`windows_direct::list`], which opens nothing, then ONLY the processes named so read directly, the path by
/// `QueryFullProcessImageNameW`. Never a hook's (setup's uninstall finds what runs from the install folder with
/// it). Another user's process is not listed, as sysinfo's `GetModuleFileNameEx` could not read it.
pub(super) fn exe_paths(named: impl Fn(&str) -> bool) -> Vec<(Pid, Option<UnixSeconds>, PathBuf)> {
    let Some(owner) = my_owner() else {
        return Vec::new();
    };
    let texts = Texts {
        owner,
        command: false,
        image: true,
    };
    windows_direct::list()
        .into_iter()
        .filter(|p| p.pid != 0 && named(&p.exe))
        .filter_map(|p| match windows_direct::read(p.pid, Some(texts)) {
            Opened::Read(facts) => Some((Pid(p.pid), started(&facts), facts.image?)),
            Opened::Gone | Opened::Refused => None,
        })
        .collect()
}

/// The program file of one of our own processes (`QueryFullProcessImageNameW`, the least access right), or `None`
/// when it is gone, refused or another user's. Nomo Desktop asks it of the helper alone (`desktop::keeper`).
pub(super) fn exe_path(pid: Pid) -> Option<PathBuf> {
    if pid.0 == 0 {
        return None;
    }
    let texts = Texts {
        owner: my_owner()?,
        command: false,
        image: true,
    };
    match windows_direct::read(pid.0, Some(texts)) {
        Opened::Read(facts) => facts.image,
        Opened::Gone | Opened::Refused => None,
    }
}

/// Empty: no Windows process has a controlling terminal ([`Proc::tty`] is always `None`).
pub(super) fn terminal_command_lines() -> Vec<(Pid, String)> {
    Vec::new()
}

/// `None`: another process's working folder lives only in its own memory (its parameters block), and reading it
/// takes `PROCESS_VM_READ` and `ReadProcessMemory`, which Nomo never does (see the module notes). Only the Codex
/// rollout fallbacks ask, behind a terminal check that never passes on Windows or with "unknown" as their safe
/// answer.
pub(super) fn cwd(_pid: Pid) -> Option<PathBuf> {
    None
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
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    fn sys_pid(pid: Pid) -> sysinfo::Pid {
        sysinfo::Pid::from_u32(pid.0)
    }

    /// One Toolhelp snapshot through sysinfo, with `kind` read for `pid` and this process only: the reference the
    /// direct read is compared with (sysinfo is a dev-dependency only: never in a shipped build).
    fn refresh(pid: Pid, kind: ProcessRefreshKind) -> Option<System> {
        let mut sys = System::new().ok()?;
        let me = sys_pid(Pid::current());
        let seen = sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[sys_pid(pid), me]),
            false,
            kind,
        );
        (seen > 0).then_some(sys)
    }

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
        let p = sys.process(sys_pid(pid))?;
        let uid = if mine.is_some() && p.user_id() == mine {
            THIS_USER
        } else {
            OTHER_USER
        };
        Some(Proc {
            pid,
            ppid: p.parent().map_or(Pid(0), |p| Pid(p.as_u32())),
            tty: None,
            started_at: i64::try_from(p.start_time())
                .ok()
                .filter(|s| *s > 0)
                .map(UnixSeconds),
            uid,
            euid: uid,
            zombie: false,
        })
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

        assert!(terminate(pid), "a hard stop of our own child");
        child.wait().unwrap();
        // Everything below runs while our `Child` still holds its handle, so the pid cannot go to another
        // process (another test's child, say) before the last check. The direct read says gone the moment
        // `wait` returns: the exit status is set before the process is signalled (0 of 400 read alive on a
        // runner, NOM-381).
        assert!(!alive(pid), "a killed child reads as dead");
        assert_eq!(process(pid), None);
        assert_eq!(trimmed_command_line(pid), None);
        // Our handle keeps the exited process in existence; `TerminateProcess` refuses it ("access denied").
        assert!(!terminate(pid), "an exited process is not stopped again");
        drop(child);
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
                image: None,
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
            cwd(Pid::current()),
            None,
            "never read from another process's memory"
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
    }

    /// The Toolhelp list names this process (by its program's name) and its parent; the start times the direct
    /// read gives both match sysinfo's; the program file is this test binary's.
    #[test]
    fn the_list_finds_this_process_and_its_parent() {
        let me = process(Pid::current()).unwrap();
        let list = windows_direct::list();
        let listed = |pid: Pid| list.iter().find(|p| p.pid == pid.0);
        let mine = listed(Pid::current()).expect("this process is listed");
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        assert!(
            mine.exe.eq_ignore_ascii_case(name),
            "{} vs {name}",
            mine.exe
        );
        assert!(listed(me.ppid).is_some(), "cargo is listed");
        for pid in [Pid::current(), me.ppid] {
            let direct = process(pid).unwrap().started_at;
            assert!(direct.is_some(), "{pid:?}");
            assert_eq!(
                direct,
                sysinfo_facts(pid).and_then(|p| p.started_at),
                "{pid:?}"
            );
        }
        assert_eq!(
            verified_parent(Pid::current()),
            Some((me.ppid, process(me.ppid).unwrap().started_at.unwrap()))
        );
        // Only the processes named like this one are read, and the path is this binary's.
        let paths = exe_paths(|n| n.eq_ignore_ascii_case(name));
        let (_, started, path) = paths.iter().find(|(p, _, _)| *p == Pid::current()).unwrap();
        assert_eq!(path.canonicalize().unwrap(), exe.canonicalize().unwrap());
        assert_eq!(*started, me.started_at, "the start a stop of it checks");
        assert_eq!(exe_paths(|_| false), []);
        // The System process (pid 4) is listed and is never ours: no program file for it.
        assert!(listed(Pid(4)).is_some_and(|p| p.exe == "System"));
        assert_eq!(exe_paths(|n| n == "System"), []);
        assert!(never_opened("LSASS.EXE") && !never_opened("nomo.exe"));
        // One pid's program file (Nomo Desktop's look at the helper): this binary's; none for System or pid 0.
        assert_eq!(
            exe_path(Pid::current()).unwrap().canonicalize().unwrap(),
            exe.canonicalize().unwrap()
        );
        assert_eq!(exe_path(Pid(4)), None);
        assert_eq!(exe_path(Pid(0)), None);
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
            windows_direct::list()
                .into_iter()
                .filter(|p| p.exe.eq_ignore_ascii_case("ping.exe"))
                .map(|p| Pid(p.pid))
                .find(|p| parent_pid(*p) == Some(parent))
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
        assert_eq!(
            ancestor_commands(grandchild, ANCESTOR_DEPTH)
                .first()
                .map(|(p, line)| (
                    *p,
                    line.as_deref().is_some_and(|l| l.contains("ping -n 38"))
                )),
            Some((parent, true)),
            "the parent's own command line, read with its facts"
        );

        child.kill().unwrap();
        child.wait().unwrap();
        drop(child);
        eventually(|| (!still_running(parent, parent_started)).then_some(()))
            .expect("a killed parent reads as gone");
        // Windows keeps the dead parent's pid on the child; none of the checks follow it.
        assert_eq!(process(grandchild).map(|p| p.ppid), Some(parent));
        assert_eq!(verified_parent(grandchild), None);
        assert_eq!(ancestors(grandchild, ANCESTOR_DEPTH), Vec::<Pid>::new());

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
        // The snapshot drops it too, handle or not, but only once the kernel has finished tearing it down:
        // on a runner it still listed 87 of 200 such children right after `wait`, each gone within 7 to 55 ms
        // (NOM-381). That lag is why the exit checks read the pid directly.
        eventually(|| sysinfo_facts(pid).is_none().then_some(()))
            .expect("the snapshot drops an exited process whose handle we hold");
        drop(child);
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

    /// A hard stop that names the start time stops only the process that started then: a pid whose start differs
    /// (a reused pid) is refused and left running.
    #[test]
    fn a_stop_with_another_start_time_is_refused() {
        let mut child = Command::new("ping")
            .args(["-n", "43", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = Pid(child.id());
        let started = process(pid).unwrap().started_at.unwrap();
        for other in [UnixSeconds(started.0 - 1), UnixSeconds(started.0 + 1)] {
            assert!(!terminate_started(pid, other), "{other:?}");
            assert!(still_running(pid, started), "left running");
        }
        assert!(
            !terminate_started(Pid(4), started),
            "never the System process"
        );
        assert!(terminate_started(pid, started));
        child.wait().unwrap();
        assert!(!alive(pid));
        assert!(!terminate_started(pid, started), "an exited process");
    }

    /// The hop decision: a parent counts only when it started no later than its child, and an unknown start
    /// never counts.
    #[test]
    fn a_hop_counts_only_for_a_parent_that_started_first() {
        let at = |secs: Option<u64>| windows_direct::Facts {
            parent: 8,
            created: secs.map(|s| (s + 11_644_473_600) * 10_000_000),
            owner: None,
            command: None,
            image: None,
        };
        let child = at(Some(1_800_000_000));
        assert!(started_first(&at(Some(1_799_999_999)), &child));
        assert!(
            started_first(&at(Some(1_800_000_000)), &child),
            "the same second"
        );
        assert!(
            !started_first(&at(Some(1_800_000_001)), &child),
            "a reused pid"
        );
        assert!(!started_first(&at(None), &child));
        assert!(!started_first(&at(Some(1_799_999_999)), &at(None)));
        let started = UnixSeconds(1_800_000_000);
        assert!(started_at_is(child.created, started));
        assert!(!started_at_is(at(Some(1_800_000_001)).created, started));
        assert!(!started_at_is(None, started));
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
        let processes = windows_direct::list().len();
        let (list_lo, list, _) = median(
            (0..30)
                .map(|_| {
                    let start = Instant::now();
                    assert!(!windows_direct::list().is_empty());
                    start.elapsed()
                })
                .collect(),
        );
        // What the chain cost before (AV audit item 1): sysinfo's whole table, which opened every process with
        // `PROCESS_VM_READ`, before a single command line was read.
        let (table_lo, table, _) = median(
            (0..10)
                .map(|_| {
                    let start = Instant::now();
                    let mut sys = System::new().unwrap();
                    sys.refresh_processes_specifics(
                        ProcessesToUpdate::All,
                        false,
                        ProcessRefreshKind::nothing(),
                    );
                    start.elapsed()
                })
                .collect(),
        );
        eprintln!(
            "one snapshot {snapshot:?} (min {snapshot_lo:?}); the Toolhelp list ({processes} processes) {list:?} (min {list_lo:?}); sysinfo's whole table, the chain's old first step, {table:?} (min {table_lo:?})"
        );
        // No fixed milliseconds: a shared runner can be 2-3x slower than another (PR #118's run took 17.6 ms
        // for the chain against a 15 ms limit), so every bound is a count of this run's own measurements, and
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
        // - The chain is direct reads of the parent and each ancestor, no table at all: below the whole table
        //   it used to read first.
        assert!(
            first_lo < table_lo,
            "with the chain {first_lo:?} not below sysinfo's whole table {table_lo:?}"
        );
    }
}
