//! One process: parent, controlling tty, start time, owner, liveness, command line, working directory,
//! open files (today: `ps`/`lsof` calls in `shared.ts:2557-2602`, `adapter.ts:1193-1667`,
//! `lan-frames.ts:388`). Kernel calls, not child processes, wherever a safe interface exists (plan 3.8,
//! D2); see `procs/macos.rs` for the one fact that still comes from `/bin/ps` and why.
//!
//! The cheap facts ([`Proc`]) are one kernel call per process. The command line, the working directory
//! and the open files cost more, so they are separate calls a caller makes only when it needs them: a
//! hook never pays for what it does not use (plan 3.2).
//!
//! Every matcher (headless, daemon ring, desktop, Codex TUI, Cursor owner, helper identity) runs on the
//! same joined command-line text as today, so the patterns port unchanged.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub mod macos_argv;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

use std::path::PathBuf;

use super::clock::UnixSeconds;
use super::jsstr::js_trim;

/// A process id. Distinct from every other integer in the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pid(pub u32);

impl Pid {
    /// This process.
    pub fn current() -> Self {
        Pid(std::process::id())
    }

    /// A pid read as a JavaScript number (a pidfile, a record's `pid`): a whole number in the kernel's
    /// range, else `None` (no live process can have it).
    pub fn from_f64(n: f64) -> Option<Self> {
        if n.fract() != 0.0 || n < 0.0 || n > f64::from(i32::MAX) {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked above: a whole number in 0..=i32::MAX"
        )]
        let pid = n as u32;
        Some(Pid(pid))
    }
}

/// A controlling-terminal device number as the kernel reports it (`dev_t` on macOS, `tty_nr` on Linux).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TtyDev(pub i64);

/// The cheap kernel facts about one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: Pid,
    /// The parent; `Pid(0)` when there is none (launchd/init), as `ps -o ppid=` prints it. Windows: the pid
    /// the kernel names, which a dead parent leaves behind and Windows reuses; [`ancestors`] and
    /// [`ParentAtStart`] check it against start times.
    pub ppid: Pid,
    /// The controlling terminal, `None` when there is none (`ps` prints `??` on macOS, `?` on Linux).
    pub tty: Option<TtyDev>,
    /// Start time, whole seconds since the epoch (replaces parsing `ps -o lstart=` text; plan 3.8).
    pub started_at: Option<UnixSeconds>,
    /// The real user id (`ps -o ruid=`). Windows has no numeric uid: [`THIS_USER`] or another value.
    pub uid: u32,
    /// The effective user id: what decides whether the kernel shows us its argv. Windows: as `uid`.
    pub euid: u32,
    /// A zombie: exited, not yet reaped. Still "alive" to `kill(pid, 0)`, but it has no command line.
    pub zombie: bool,
}

/// [`Proc::uid`] and [`Proc::euid`] on Windows for a process whose owner (its token's SID) is this process's
/// owner; any other value is another user, or an owner that could not be read. Windows names users by SID,
/// so "the same user as us?" is the one question the number answers there.
#[cfg(windows)]
pub const THIS_USER: u32 = 0;

/// The facts for `pid`, or `None` when no such process exists (or it vanished while being read).
pub fn process(pid: Pid) -> Option<Proc> {
    platform::process(pid)
}

/// Every process the kernel lists, read one by one; a process that exits mid-scan is simply absent.
pub fn all_processes() -> Vec<Proc> {
    platform::all_processes()
}

/// `kill(pid, 0)`: the process exists, whoever owns it (EPERM counts as alive) and even as a zombie. The
/// signal-0 probe itself, not a facts read: the sweep asks this for every record every cycle, and a
/// `KERN_PROC_PID` read costs ~12 µs on macOS where the probe is a bare syscall (NOM-246).
#[cfg(unix)]
pub fn alive(pid: Pid) -> bool {
    let Some(target) = i32::try_from(pid.0)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false; // pid 0 (a process group) or past the kernel's range: no process
    };
    match rustix::process::test_kill_process(target) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

/// [`alive`] on Windows: the pid is in the kernel's process table, whoever owns it. "Unknown" (the table
/// could not be read) reads as alive, so nothing is reaped, taken over or replaced on a guess (a live
/// session's record, a held lock, a running helper).
#[cfg(windows)]
pub fn alive(pid: Pid) -> bool {
    platform::alive(pid)
}

/// This process's parent, as `process.ppid` (Unix: `getppid(2)`).
#[cfg(unix)]
pub fn parent_of_this_process() -> Pid {
    Pid(std::os::unix::process::parent_id())
}

/// [`parent_of_this_process`] on Windows: the parent pid the kernel names, from one snapshot. Unchecked
/// against start times (that costs a second snapshot on every hook): a hook's parent is the agent waiting
/// for it to exit, so it is alive and its pid not reused. A check that outlives that moment pins the
/// parent with [`ParentAtStart`].
#[cfg(windows)]
pub fn parent_of_this_process() -> Pid {
    platform::parent_pid(Pid::current()).unwrap_or(Pid(0))
}

/// This process's parent as it was first read, for "has the process that started us gone away?" (an
/// approval hold whose agent gives up by killing our parent, or by ending the hook it `exec`ed).
///
/// Unix: an orphan is re-parented (to init or a subreaper), so the parent pid changes. Windows leaves the
/// dead parent's pid on the child and hands that pid to the next process, so the parent is pinned by its
/// pid AND its start time: gone once that pid no longer runs a process that started then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentAtStart {
    pid: Pid,
    /// Windows: the parent's start time; `None` when there was no parent that could be pinned (gone
    /// before we read it, or its start time unreadable), which never reads as gone, as an orphan's
    /// re-parented pid never changes again on Unix.
    #[cfg(windows)]
    started_at: Option<UnixSeconds>,
}

impl ParentAtStart {
    /// Read the parent now.
    #[cfg(unix)]
    pub fn read() -> Self {
        Self {
            pid: parent_of_this_process(),
        }
    }

    /// Read the parent now: the snapshot's parent pid, kept only when it started no later than we did.
    #[cfg(windows)]
    pub fn read() -> Self {
        let parent = platform::verified_parent(Pid::current());
        Self {
            pid: parent.map_or(Pid(0), |(pid, _)| pid),
            started_at: parent.map(|(_, started)| started),
        }
    }

    /// The parent has gone away since [`ParentAtStart::read`].
    #[cfg(unix)]
    pub fn gone(&self) -> bool {
        parent_of_this_process() != self.pid
    }

    /// The parent has gone away since [`ParentAtStart::read`]: its pid no longer runs a process that
    /// started when it did. A failed snapshot is "unknown", never gone.
    #[cfg(windows)]
    pub fn gone(&self) -> bool {
        self.started_at
            .is_some_and(|started| !platform::still_running(self.pid, started))
    }
}

/// The command line exactly as `ps -o args= -p <pid>` prints it, trimmed (`pidCommand`): argv joined by
/// single spaces, control characters escaped the way `ps` escapes them. `None` when the process is gone
/// or its arguments are unreadable.
pub fn command_line(pid: Pid) -> Option<String> {
    platform::command_line(pid)
        .map(|s| js_trim(&s).to_owned())
        .filter(|s| !s.is_empty())
}

/// The command line of every process (`ps -axo pid=,args=` in one pass), for whole-table matchers such
/// as the Codex locate. Untrimmed, as the table prints it.
pub fn all_command_lines() -> Vec<(Pid, String)> {
    platform::all_command_lines()
}

/// [`all_command_lines`] restricted to the processes with a controlling terminal ([`Proc::tty`] set), for
/// matchers that require one (Codex TUI discovery). The terminal is checked first with a cheap kernel
/// call, so the many terminal-less processes (daemons, apps, their helpers) never pay for an argv read:
/// the helper runs this every sweep (NOM-246).
pub fn terminal_command_lines() -> Vec<(Pid, String)> {
    platform::terminal_command_lines()
}

/// The working directory, `None` when unreadable (another user's process, or gone).
pub fn cwd(pid: Pid) -> Option<PathBuf> {
    platform::cwd(pid)
}

/// The paths of the files and directories the process has open by name (what `lsof -p` lists as
/// REG/DIR). Empty when unreadable.
pub fn open_files(pid: Pid) -> Vec<PathBuf> {
    platform::open_files(pid)
}

/// The terminal's short name as `ps -o tty=` prints it (`ttys003` on macOS, `pts/3` on Linux).
pub fn tty_name(dev: TtyDev) -> Option<String> {
    platform::tty_name(dev)
}

/// Send SIGTERM to `pid` (`kill(2)`); true when it was delivered. Used on the eviction of an outranked
/// helper. Never pid 0 or 1 (a process group, init).
#[cfg(unix)]
pub fn terminate(pid: Pid) -> bool {
    let Some(target) = i32::try_from(pid.0)
        .ok()
        .filter(|p| *p > 1)
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    rustix::process::kill_process(target, rustix::process::Signal::TERM).is_ok()
}

/// [`terminate`] on Windows: a HARD stop (`taskkill /F`), true when it was carried out. Windows has no
/// SIGTERM, so the process gets no shutdown of its own: a caller that can ask it to stop first does, and
/// calls this only as the fallback after a grace period (NOM-328 builds the asking for the helper). Never
/// the idle or System process.
#[cfg(windows)]
pub fn terminate(pid: Pid) -> bool {
    platform::terminate(pid)
}

#[cfg(windows)]
pub use platform::Pinned;

/// Windows: hold `pid` (a child just spawned) so its pid is never reused while the [`Pinned`] lives, for
/// [`terminate_tree`]. `None` when it is gone or its start time cannot be read.
#[cfg(windows)]
pub fn pin(pid: Pid) -> Option<Pinned> {
    platform::pin(pid)
}

/// Windows: hard-stop the pinned `root` and the processes it started that are still linked to it by parent
/// ([`grow_tree`]), and theirs (Unix callers kill a process group instead). Never the idle or System
/// process. Blocking: a snapshot of every process and a `taskkill.exe` run per member.
#[cfg(windows)]
pub fn terminate_tree(root: &Pinned) {
    platform::terminate_tree(root);
}

/// One process as the tree kill reads it from a snapshot: pid, the parent pid the snapshot names
/// (unchecked), start time. A process whose start time cannot be read is left out: it proves nothing.
#[cfg(any(windows, test))]
type TreeRow = (Pid, Option<Pid>, UnixSeconds);

/// Grow `tree` ((pid, start time) pairs, seeded with the root) to a fixed point over one snapshot's `rows`.
/// A process joins when its parent pid is a member's and it started no earlier than that member: Windows
/// leaves a dead parent's pid on its children and hands the pid to later processes, so an older process
/// naming it belongs to an earlier owner. A member whose pid is now held by a process with another start
/// time was killed and its pid reused: what names that pid is the new owner's. Members stay when they exit
/// (a later round still finds what they started), but a process whose parent was gone before the first
/// snapshot has no link left and is never found. Never the idle (0) or System (4) process.
#[cfg(any(windows, test))]
fn grow_tree(rows: &[TreeRow], tree: &mut Vec<(Pid, UnixSeconds)>) {
    loop {
        let before = tree.len();
        for &(pid, parent, started) in rows {
            let Some(parent) = parent else {
                continue;
            };
            if pid.0 <= 4 || tree.iter().any(|(t, _)| *t == pid) {
                continue;
            }
            let holder = rows.iter().find(|r| r.0 == parent).map(|r| r.2);
            let joins = tree.iter().any(|&(t, t_started)| {
                t == parent && t_started.0 <= started.0 && holder.is_none_or(|now| now == t_started)
            });
            if joins {
                tree.push((pid, started));
            }
        }
        if tree.len() == before {
            break;
        }
    }
}

/// The redaction mark a redacted command-line token becomes (`REDACTED`).
pub const REDACTED: &str = "‹…›";
/// The cap on a redacted command line, UTF-16 units (`REDACTED_COMMAND_MAX_CHARS`).
pub const REDACTED_COMMAND_MAX_CHARS: usize = 256;

/// Fixed classifier words, never user data (`KEPT_COMMAND_WORDS`: the headless, daemon-ring and fork
/// flags, and the words the helper's Codex TUI and herdr matchers read off the persisted line).
fn kept_command_word(word: &str) -> bool {
    matches!(
        word,
        "-p" | "--print"
            | "--output-format"
            | "--fork-session"
            | "--reply-on-resume"
            | "--resume"
            | "--bg-spare"
            | "--bg-pty-host"
            | "--origin"
            | "daemon"
            | "run"
            | "transient"
            | "app-server"
            | "exec"
            | "server"
    )
}

/// Bare (PATH-resolved) executable names the classifiers match (`KEPT_BARE_EXECUTABLES`).
fn kept_bare_executable(exe: &str) -> bool {
    matches!(
        exe,
        "claude"
            | "codex"
            | "node"
            | "bun"
            | "herdr"
            | "cursor-agent"
            | "agent"
            | "cursor"
            | "Cursor"
            | "devin"
            | "agy"
            | "antigravity"
    )
}

/// NOM-242 (`redactCommandLine`): the ONE shape a process command line may take on disk (a record's
/// `origin.ppid_command`, the trace's `create` line). A command line is unsafe to persist: an argument can
/// be a secret (`--api-key sk-…`), and TypeScript's `ps` printed an empty-argv[0] process's first
/// ENVIRONMENT variable as an argument. Classifiers keep reading the raw command line in memory.
///
/// Kept: the executable when it is an absolute path without `=` (at most 200 UTF-16 units) or a known
/// agent name, and the fixed classifier words (a kept `--flag=value` as `--flag=‹…›`). Every other token
/// becomes `‹…›`, a run of them one `‹…›`; capped at 256 UTF-16 units ending in `‹…›`. Idempotent.
pub fn redact_command_line(command: &str) -> String {
    use super::jsstr::{is_js_whitespace, utf16_len};
    let mut tokens = js_trim(command)
        .split(is_js_whitespace)
        .filter(|t| !t.is_empty());
    let exe = tokens.next().unwrap_or("");
    let exe_kept = (exe.starts_with('/') && !exe.contains('=') && utf16_len(exe) <= 200)
        || kept_bare_executable(exe);
    let first = if exe_kept { exe } else { REDACTED };
    let redacted_len = utf16_len(REDACTED);
    let mut out = String::from(first);
    let mut length = utf16_len(first);
    let mut last_redacted = !exe_kept;
    for tok in tokens {
        // `tok.indexOf("=")` only for a flag, and only `eq > 0` splits it.
        let eq = if tok.starts_with('-') {
            tok.find('=')
        } else {
            None
        }
        .filter(|i| *i > 0);
        let word = eq.and_then(|i| tok.get(..i)).unwrap_or(tok);
        let kept = if kept_command_word(word) {
            if eq.is_some() {
                format!("{word}={REDACTED}")
            } else {
                word.to_owned()
            }
        } else {
            REDACTED.to_owned()
        };
        let is_redacted = kept == REDACTED;
        if is_redacted && last_redacted {
            continue;
        }
        if length + 1 + utf16_len(&kept) > REDACTED_COMMAND_MAX_CHARS - redacted_len - 1 {
            if !last_redacted {
                out.push(' ');
                out.push_str(REDACTED);
            }
            break;
        }
        out.push(' ');
        out.push_str(&kept);
        length += 1 + utf16_len(&kept);
        last_redacted = is_redacted;
    }
    out
}

/// The default ancestor walk depth (`pidAncestors(pid, 12)`).
pub const ANCESTOR_DEPTH: usize = 12;

/// The ancestor chain of `pid` (parent, grandparent, …), at most `max_depth` hops, stopping at pid ≤ 1,
/// at a cycle or at a process that cannot be read (`pidAncestors`). Windows also stops at a parent that
/// started after its child: a dead parent's pid that Windows gave to another process.
#[cfg(windows)]
pub fn ancestors(pid: Pid, max_depth: usize) -> Vec<Pid> {
    platform::ancestors(pid, max_depth)
}

/// The ancestor chain of `pid` (parent, grandparent, …), at most `max_depth` hops, stopping at pid ≤ 1,
/// at a cycle or at a process that cannot be read (`pidAncestors`).
#[cfg(unix)]
pub fn ancestors(pid: Pid, max_depth: usize) -> Vec<Pid> {
    let mut chain = Vec::new();
    let mut cur = pid;
    for _ in 0..max_depth {
        let Some(proc) = process(cur) else { break };
        let parent = proc.ppid;
        if parent.0 <= 1 || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        cur = parent;
    }
    chain
}

/// [`ancestors`] of `pid`, each with its [`command_line`] (`pidAncestors` + `pidCommand`): who invoked a
/// hook. One call so Windows can read it in two snapshots in all instead of two per hop.
#[cfg(windows)]
pub fn ancestor_commands(pid: Pid, max_depth: usize) -> Vec<(Pid, Option<String>)> {
    platform::ancestor_commands(pid, max_depth)
        .into_iter()
        .map(|(p, line)| {
            let line = line
                .map(|s| js_trim(&s).to_owned())
                .filter(|s| !s.is_empty());
            (p, line)
        })
        .collect()
}

/// [`ancestors`] of `pid`, each with its [`command_line`] (`pidAncestors` + `pidCommand`): who invoked a
/// hook. One call so Windows can read it in two snapshots in all instead of two per hop.
#[cfg(unix)]
pub fn ancestor_commands(pid: Pid, max_depth: usize) -> Vec<(Pid, Option<String>)> {
    ancestors(pid, max_depth)
        .into_iter()
        .map(|p| (p, command_line(p)))
        .collect()
}

/// A REAL controlling terminal name: non-empty and not one of the "no tty" spellings `ps` uses
/// (`??` on macOS, `?`/`-` elsewhere). Shared by Codex discovery and the terminal-focus locator.
pub fn is_real_tty(tty: &str) -> bool {
    !tty.is_empty() && tty != "??" && tty != "?" && tty != "-"
}

/// The `NOMO_TEST_PROC_ROOT` seam: keep only the processes descending from `root` (at most 64 hops up,
/// never counting pid ≤ 1), so concurrent behaviour cases never see each other's fake TUIs.
pub fn descendants_of(procs: &[Proc], root: Pid) -> Vec<&Proc> {
    let parent_of: std::collections::HashMap<Pid, Pid> =
        procs.iter().map(|p| (p.pid, p.ppid)).collect();
    procs
        .iter()
        .filter(|p| {
            let mut cur = parent_of.get(&p.pid).copied();
            for _ in 0..64 {
                match cur {
                    Some(parent) if parent.0 > 1 => {
                        if parent == root {
                            return true;
                        }
                        cur = parent_of.get(&parent).copied();
                    }
                    _ => return false,
                }
            }
            false
        })
        .collect()
}

/// Escape one argument byte the way macOS `ps` prints it (`vis` with octal for tab and newline, `^X` for
/// other C0 controls, `^?` for DEL). Printable ASCII passes through, and so does every byte ≥ 0x80: the
/// joined bytes are then decoded as UTF-8 with replacement characters. That is deliberate difference D9
/// (plan 5.6): `ps` output for non-ASCII arguments depends on the locale of whoever ran it (a C-locale
/// `ps` prints `M-x` escapes, a UTF-8 `ps` mangles wide characters such as CJK and emoji into raw wchar
/// bytes), so TypeScript saw different text in different environments; the kernel reader always gives
/// the true UTF-8. ASCII arguments are byte-identical to `ps` in every locale.
#[cfg(any(target_os = "macos", test))]
fn ps_escape_byte(b: u8, out: &mut Vec<u8>) {
    match b {
        b'\t' => out.extend_from_slice(b"\\011"),
        b'\n' => out.extend_from_slice(b"\\012"),
        0x00..=0x1f => out.extend_from_slice(&[b'^', b + 0x40]),
        0x7f => out.extend_from_slice(b"^?"),
        _ => out.push(b),
    }
}

/// argv as `ps -o args=` joins it: every argument escaped, single spaces between, empty arguments kept
/// (two spaces in a row), nothing trimmed.
#[cfg(any(target_os = "macos", test))]
fn join_args<'a>(args: impl Iterator<Item = &'a [u8]>) -> String {
    let mut out = Vec::new();
    for (i, arg) in args.enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        for &b in arg {
            ps_escape_byte(b, &mut out);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The real and effective uid from a Linux `/proc/<pid>/status` (`Uid:\treal\teffective\tsaved\tfs`).
#[cfg(any(target_os = "linux", test))]
fn status_uids(status: &str) -> Option<(u32, u32)> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    let mut ids = line.split_whitespace().map(str::parse::<u32>);
    Some((ids.next()?.ok()?, ids.next()?.ok()?))
}

/// A Linux `/proc/<pid>/cmdline` as procps `ps -o args=` prints it: NULs become spaces, control
/// characters `?`. `None` when empty (a kernel thread or a zombie). A cmdline longer than the read cap
/// arrives cut, and is shown cut (procps would show it whole), never dropped.
#[cfg(any(target_os = "linux", test))]
fn cmdline_text(raw: &[u8]) -> Option<String> {
    let trimmed = raw.strip_suffix(b"\0").unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: Vec<u8> = trimmed
        .iter()
        .map(|&b| {
            if b == 0 {
                b' '
            } else if b < 0x20 || b == 0x7f {
                b'?'
            } else {
                b
            }
        })
        .collect();
    Some(String::from_utf8_lossy(&cleaned).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`grow_tree`] from a root (pid 100, started at 10) over `rows`, sorted pids.
    fn tree_over(rows: &[TreeRow]) -> Vec<u32> {
        let mut tree = vec![(Pid(100), UnixSeconds(10))];
        grow_tree(rows, &mut tree);
        let mut pids: Vec<u32> = tree.iter().map(|(p, _)| p.0).collect();
        pids.sort_unstable();
        pids
    }

    fn row(pid: u32, parent: u32, started: i64) -> TreeRow {
        (Pid(pid), Some(Pid(parent)), UnixSeconds(started))
    }

    #[test]
    fn the_tree_follows_children_and_theirs_in_any_snapshot_order() {
        let rows = [
            row(300, 200, 12),
            row(100, 1, 10),
            row(200, 100, 11),
            row(400, 1, 5),
        ];
        assert_eq!(tree_over(&rows), [100, 200, 300]);
    }

    #[test]
    fn an_older_process_naming_the_root_pid_belongs_to_an_earlier_owner() {
        // 300 started at 5, before the root took pid 100: its parent was another process with that pid.
        assert_eq!(tree_over(&[row(100, 1, 10), row(300, 100, 5)]), [100]);
    }

    #[test]
    fn a_member_pid_reused_by_a_new_process_does_not_adopt_its_children() {
        // Child 200 (started 11) was killed in an earlier round; pid 200 now belongs to a process started at
        // 20, whose child 300 is not ours.
        let mut tree = vec![(Pid(100), UnixSeconds(10)), (Pid(200), UnixSeconds(11))];
        grow_tree(
            &[row(100, 1, 10), row(200, 1, 20), row(300, 200, 21)],
            &mut tree,
        );
        assert_eq!(tree.len(), 2, "{tree:?}");
    }

    #[test]
    fn a_member_that_exited_still_leads_to_what_it_started() {
        // 200 was in the tree and is gone now; 300, which it started before dying, is still found.
        let mut tree = vec![(Pid(100), UnixSeconds(10)), (Pid(200), UnixSeconds(11))];
        grow_tree(&[row(100, 1, 10), row(300, 200, 12)], &mut tree);
        assert!(tree.contains(&(Pid(300), UnixSeconds(12))), "{tree:?}");
    }

    #[test]
    fn an_orphan_whose_parent_exited_before_the_snapshot_is_out_of_reach() {
        // The known limit (NOM-343's job object closes it): 200 started 300 and exited before the first
        // snapshot, so nothing links 300 to the root.
        assert_eq!(tree_over(&[row(100, 1, 10), row(300, 200, 12)]), [100]);
    }

    #[test]
    fn the_idle_and_system_processes_never_join() {
        assert_eq!(tree_over(&[row(100, 1, 10), row(4, 100, 11)]), [100]);
    }

    #[cfg(unix)] // Windows: procs/windows.rs `this_process_and_its_parent`
    #[test]
    fn this_process_and_its_parent() {
        let me = process(Pid::current()).expect("own process readable");
        assert_eq!(me.pid, Pid::current());
        assert!(alive(Pid::current()));
        assert!(!me.zombie);
        assert!(me.started_at.is_some_and(|s| s.0 > 1_600_000_000));
        let line = command_line(Pid::current()).expect("own command line");
        let exe = std::env::current_exe().unwrap();
        assert!(
            line.contains(exe.file_name().unwrap().to_str().unwrap()),
            "{line}"
        );
        assert_eq!(
            ancestors(Pid::current(), ANCESTOR_DEPTH).first(),
            Some(&me.ppid).filter(|p| p.0 > 1)
        );
        assert!(!alive(Pid(0)));
    }

    #[cfg(unix)] // Windows: procs/windows.rs `a_parent_chain_then_a_dead_parent` (no open files there)
    #[test]
    fn cwd_and_open_files_from_the_kernel() {
        let dir = crate::base::fsx::testdir::TestDir::new("procs");
        let canonical = dir.path().canonicalize().unwrap();
        let held = canonical.join("held.txt");
        std::fs::write(&held, b"x").unwrap();
        // A child sitting in the temp dir with the file open on stdin.
        let file = std::fs::File::open(&held).unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .current_dir(&canonical)
            .stdin(file)
            .spawn()
            .unwrap();
        let pid = Pid(child.id());
        let mut seen_cwd = None;
        let mut seen_files = Vec::new();
        for _ in 0..50 {
            seen_cwd = cwd(pid);
            seen_files = open_files(pid);
            if seen_cwd.is_some() && seen_files.contains(&held) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(seen_cwd.as_deref(), Some(canonical.as_path()));
        assert!(seen_files.contains(&held), "{seen_files:?}");
        assert_eq!(cwd(Pid(0)), None);
    }

    #[test]
    fn ps_style_escaping_and_joining() {
        // Bytes and output captured from macOS `ps -o args=` on the owner's Mac (macOS 27, NOM-227).
        let args: [&[u8]; 6] = [b"x\ty", b"n\nl", b"", b"bs\\q", b"ctl\x01\x7f", b"a\x1bb"];
        assert_eq!(
            join_args(args.iter().copied()),
            "x\\011y n\\012l  bs\\q ctl^A^? a^[b"
        );
        let more: [&[u8]; 1] = [b"r\rv\x0bf\x0cb\x08z"];
        assert_eq!(join_args(more.iter().copied()), "r^Mv^Kf^Lb^Hz");
    }

    #[test]
    fn helpers() {
        assert!(is_real_tty("ttys003"));
        for none in ["", "??", "?", "-"] {
            assert!(!is_real_tty(none));
        }
        assert_eq!(Pid::from_f64(42.0), Some(Pid(42)));
        assert_eq!(Pid::from_f64(1e20), None);
        assert_eq!(Pid::from_f64(1.5), None);
        assert_eq!(
            status_uids("Name:\tx\nUid:\t501\t0\t0\t0\nGid:\t20\n"),
            Some((501, 0))
        );
        assert_eq!(status_uids("Name:\tx\n"), None);
        assert_eq!(
            cmdline_text(b"sh\0-c\0\0x\ty\0").as_deref(),
            Some("sh -c  x?y")
        );
        assert_eq!(cmdline_text(b"").as_deref(), None);
        assert_eq!(
            cmdline_text(b"cut-in-the-mid").as_deref(),
            Some("cut-in-the-mid"),
            "a cut cmdline is shown, not dropped"
        );
        let p = |pid, ppid| Proc {
            pid: Pid(pid),
            ppid: Pid(ppid),
            tty: None,
            started_at: None,
            uid: 0,
            euid: 0,
            zombie: false,
        };
        let table = [p(1, 0), p(10, 1), p(11, 10), p(12, 11), p(20, 1), p(21, 20)];
        let scoped: Vec<u32> = descendants_of(&table, Pid(10))
            .iter()
            .map(|p| p.pid.0)
            .collect();
        assert_eq!(scoped, vec![11, 12]);
    }

    #[test]
    fn redact_command_line_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("redact-command-line.json") {
            let want = str_at(&r, "/expected");
            let got = redact_command_line(str_at(&r, "/input/command"));
            assert_eq!(got, want, "{}", str_at(&r, "/name"));
            assert_eq!(
                redact_command_line(&got),
                got,
                "idempotent: {}",
                str_at(&r, "/name")
            );
        }
    }

    /// `spec/vectors/ledger-misc-redact-command-line.json`: `redactCommandLine` (input is the bare line).
    #[test]
    fn ledger_misc_redact_command_line_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-misc-redact-command-line.json") {
            assert_eq!(
                redact_command_line(str_at(&r, "/input")),
                str_at(&r, "/expected"),
                "{}",
                str_at(&r, "/name")
            );
        }
    }
}
