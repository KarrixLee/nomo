//! Live Codex TUIs from the process table (`adapter.ts` `codexDiscoverLive`, `codexTuiCandidates`,
//! `filterCodexTuis`, `parseCodexProcs`, `codexSentinelSessionId`, `labelFromCwd`): the helper's discovery
//! of sessions the hooks cannot see yet, and the candidate set the TUI locate correlates against.
//!
//! REMOVABLE once openai/codex#15269 (`SessionStart` at TRUE session open) ships: the hook itself will then
//! see a freshly-opened Codex TUI and this whole process scan becomes dead weight.
//!
//! A live interactive Codex CLI is the `codex` executable running with a controlling tty. That tty is the
//! load-bearing filter: the `codex app-server` daemons spawned by the Codex.app desktop app and by editor
//! extensions run with NO controlling tty, so requiring one excludes them while keeping the real terminal
//! sessions. `codex exec …` (non-interactive automation) is excluded by argv, and any pid already tracked
//! is skipped.
//!
//! The table comes from the kernel (plan 3.8), not `ps`; under the suite's `NOMO_TEST_PROC_TAG` only the
//! tagged stand-ins are seen, with the tag removed (`testScopedProcessTable`).

use std::collections::HashSet;
use std::rc::Rc;

use super::turn;
use crate::base::clock::UnixMillis;
use crate::base::jsstr::is_js_whitespace;
use crate::base::paths::node;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::folder::folder_key_from_cwd;
use crate::session::record::Record;

/// The record/blob `agent` literal of a discovered row (the Codex adapter's `blobAgentFields`).
pub const AGENT: &str = "codex";

/// Does this agent (record literal, `agentKindOf`) implement live discovery (`adapter.discoverLive`)?
/// Only Codex: its `SessionStart` fires at the first prompt, not at session open.
pub fn is_discovery_agent(agent: &str) -> bool {
    agent == AGENT
}

/// One process-table row: the pid and its command line (`args`), the suite's tag already removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcRow {
    pub pid: Pid,
    pub args: String,
}

/// The process table as this helper may see it (`runPs` + `testScopedProcessTable`): every row, or, under
/// a test tag, only the rows whose command line starts with `<tag> `, with that prefix removed.
pub fn process_rows(proc_tag: Option<&str>) -> Vec<ProcRow> {
    rows_of(procs::all_command_lines(), proc_tag)
}

/// [`process_rows`] for discovery: only the processes with a controlling terminal. Exact, not a heuristic:
/// [`tui_candidates`] requires a real terminal of every candidate, so a terminal-less row can never pass.
pub fn terminal_process_rows(proc_tag: Option<&str>) -> Vec<ProcRow> {
    rows_of(procs::terminal_command_lines(), proc_tag)
}

fn rows_of(table: Vec<(Pid, String)>, proc_tag: Option<&str>) -> Vec<ProcRow> {
    table
        .into_iter()
        .filter_map(|(pid, line)| {
            let args = match proc_tag {
                Some(tag) => line.strip_prefix(tag)?.strip_prefix(' ')?.to_owned(),
                None => line,
            };
            Some(ProcRow { pid, args })
        })
        .collect()
}

/// The whitespace-separated tokens of a trimmed command line (`args.trim().split(/\s+/)`).
fn tokens(args: &str) -> impl Iterator<Item = &str> {
    args.split(is_js_whitespace).filter(|t| !t.is_empty())
}

/// A REAL controlling terminal (`isRealTty` over `ps -o tty=`): a process with no tty, or one that is
/// gone, has none.
pub fn has_real_tty(pid: Pid) -> bool {
    procs::process(pid)
        .and_then(|p| p.tty)
        .and_then(procs::tty_name)
        .is_some_and(|name| procs::is_real_tty(&name))
}

/// The argv half of a TUI candidate: executable basename `codex`, NOT a `codex exec` automation run.
fn is_tui_command(args: &str) -> bool {
    let mut words = tokens(args);
    words
        .next()
        .is_some_and(|exe| node::basename(exe) == "codex")
        && !words.any(|w| w == "exec")
}

/// `codexTuiCandidates(rows, knownPids)`: interactive Codex TUIs not already tracked. Executable basename
/// `codex`, NOT a `codex exec` automation run, and a real controlling tty (checked last: it is the one
/// kernel call per row).
pub fn tui_candidates<S: std::hash::BuildHasher>(
    rows: &[ProcRow],
    known: &HashSet<Pid, S>,
) -> Vec<Pid> {
    rows.iter()
        .filter(|r| !known.contains(&r.pid))
        .filter(|r| is_tui_command(&r.args))
        .filter(|r| has_real_tty(r.pid))
        .map(|r| r.pid)
        .collect()
}

/// `codexSentinelSessionId(pid)`: the provisional row's id. The worker accepts any 1–128-char id, so this
/// readable form needs no UUID-shaped encoding.
pub fn sentinel_session_id(pid: Pid) -> Option<SessionId> {
    SessionId::parse(&format!("codex-pid-{}", pid.0))
}

/// The sentinel's embedded pid (`/^codex-pid-(\d+)$/`), or `None`.
pub fn sentinel_pid(session_id: &str) -> Option<Pid> {
    let digits = session_id.strip_prefix("codex-pid-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().map(Pid)
}

/// `labelFromCwd`: the cwd basename, `"session"` when the cwd is unknown or the filesystem root.
pub fn label_from_cwd(cwd: Option<&str>) -> String {
    let base = cwd.map_or("", node::basename);
    if base.is_empty() { "session" } else { base }.to_owned()
}

/// A live session found by the process scan that no hook has reported yet (`DiscoveredSession`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// The interactive TUI: the provisional is reaped when it dies and the hook reconcile matches it.
    pub pid: Pid,
    pub session_id: SessionId,
    /// The cwd basename: a freshly-opened TUI has no prompt yet, so the cwd names it.
    pub title: Option<String>,
    pub label: String,
    /// `folderKeyFromCwd(cwd)`, from the SAME path as `label`, so the pair can never name two folders.
    pub folder_key: Option<String>,
    /// The exact TUI cwd, kept locally for the daemon-fronted TUI correlation. Never enters a blob.
    pub cwd: Option<String>,
    /// The process start, epoch ms (whole seconds, as `ps lstart` gave).
    pub started_at: Option<i64>,
    /// No turn in flight: advertised done/idle, never "working" forever.
    pub idle: bool,
}

/// A record's number field as a pid (`typeof === "number" && Number.isFinite`; a fraction or a negative
/// number can never equal a live pid).
fn pid_field(record: &Record, key: &str) -> Option<Pid> {
    record.number_field(key).and_then(Pid::from_f64)
}

/// A Codex retired-owner marker (`agent === "codex"` with a finite `retiredAt`).
fn retired_at(record: &Record) -> Option<f64> {
    (record.agent_literal() == Some("codex"))
        .then(|| record.retired_at())
        .flatten()
}

/// `codexDiscoverLive(known)`: the interactive Codex TUIs the hooks cannot see yet, each with an `idle`
/// verdict from its rollout tail. `read_known` (the records on disk) runs only when some process looks
/// like a TUI: with none, no record can change the (empty) answer, and the sweep skips reading them all.
pub fn discover_live(
    read_known: impl FnOnce() -> Vec<Rc<Record>>,
    proc_tag: Option<&str>,
    codex_home: &str,
    now: UnixMillis,
) -> Vec<Discovered> {
    let rows = terminal_process_rows(proc_tag);
    if !rows.iter().any(|r| is_tui_command(&r.args)) {
        return Vec::new();
    }
    let known = read_known();
    // Ordinary records reserve both their hook pid and any correlated TUI. A retired-owner marker is
    // different: a numeric pid alone is not durable identity and may be reused after the old TUI exits.
    // Markers are validated against the candidate's process birth below; unknown/newer birth fails open.
    let known_pids: HashSet<Pid> = known
        .iter()
        .filter(|r| retired_at(r).is_none())
        .flat_map(|r| [pid_field(r, "pid"), pid_field(r, "tuiPid")])
        .flatten()
        .collect();
    let mut out = Vec::new();
    for pid in tui_candidates(&rows, &known_pids) {
        let cwd = procs::cwd(pid).map(|p| p.to_string_lossy().into_owned());
        let started_at = procs::process(pid)
            .and_then(|p| p.started_at)
            .map(|s| s.0 * 1000);
        // The FIRST marker naming this pid decides, as `retiredOwners.find(…)` does.
        let marker_retired_at = known.iter().find_map(|r| {
            retired_at(r)
                .filter(|_| pid_field(r, "tuiPid") == Some(pid) || pid_field(r, "pid") == Some(pid))
        });
        if let (Some(at), Some(started)) = (marker_retired_at, started_at)
            && f64_of(started) <= at
        {
            continue;
        }
        let Some(session_id) = sentinel_session_id(pid) else {
            continue;
        };
        let label = label_from_cwd(cwd.as_deref());
        // Derived from the SAME cwd as the label, in the same pass (the hook's folderIdentity rule).
        let folder_key = cwd.as_deref().and_then(folder_key_from_cwd);
        // Idle unless a turn is PROVABLY open: a probe failure must never resurrect the stuck-"Running"
        // ghost this flag exists to kill.
        let active = turn::pid_turn_active(pid, codex_home, now);
        out.push(Discovered {
            pid,
            session_id,
            title: Some(label.clone()),
            label,
            folder_key,
            cwd,
            started_at,
            idle: !active,
        });
    }
    out
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn f64_of(ms: i64) -> f64 {
    ms as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentinels_and_labels() {
        assert_eq!(
            sentinel_session_id(Pid(42)).map(|s| s.as_str().to_owned()),
            Some("codex-pid-42".to_owned())
        );
        assert_eq!(sentinel_pid("codex-pid-42"), Some(Pid(42)));
        assert_eq!(sentinel_pid("codex-pid-"), None);
        assert_eq!(sentinel_pid("codex-pid-4x"), None);
        assert_eq!(sentinel_pid("x-codex-pid-4"), None);
        assert_eq!(label_from_cwd(Some("/w/proj")), "proj");
        assert_eq!(label_from_cwd(Some("/w/proj/")), "proj");
        assert_eq!(label_from_cwd(Some("/")), "session");
        assert_eq!(label_from_cwd(None), "session");
    }

    #[test]
    fn candidates_filter_by_argv_before_the_tty() {
        // Pid(0) has no tty, so every row that passes the argv filter still drops at the tty check; the
        // known set and argv filters are what this covers without a pty.
        let row = |pid, args: &str| ProcRow {
            pid: Pid(pid),
            args: args.to_owned(),
        };
        let rows = [
            row(0, "/opt/bin/codex"),
            row(0, "codex exec x"),
            row(0, "mycodex"),
        ];
        assert_eq!(tui_candidates(&rows, &HashSet::new()), Vec::<Pid>::new());
        // This process has no `codex` argv: never a candidate even though it is alive.
        let me = row(std::process::id(), "/usr/bin/codexx --flag");
        assert_eq!(tui_candidates(&[me], &HashSet::new()), Vec::<Pid>::new());
    }

    /// `command` run by bash inside a fresh pseudo-terminal (`script`), so it has a controlling tty the way
    /// a TUI in a terminal window does.
    #[cfg(unix)]
    fn in_terminal(command: &str) -> std::process::Child {
        let mut cmd = if cfg!(target_os = "macos") {
            let mut c = std::process::Command::new("/usr/bin/script");
            c.args(["-q", "/dev/null", "/bin/bash", "-c", command]);
            c
        } else {
            let mut c = std::process::Command::new("script");
            c.args(["-qec", &format!("/bin/bash -c '{command}'"), "/dev/null"]);
            c
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("script runs")
    }

    /// NOM-246: discovery reads argv only for processes with a terminal, and filters on nothing else, never
    /// on a process name. So a renamed binary (executable `sleep`, argv[0] `/opt/renamed/codex`) and a
    /// `codex` symlink to another binary, each in a terminal, are still candidates, and the terminal table
    /// agrees with the whole table on them.
    #[cfg(unix)] // Windows: process facts, not built yet
    #[test]
    fn a_renamed_or_symlinked_codex_in_a_terminal_is_still_a_candidate() {
        let dir = crate::base::fsx::testdir::TestDir::new("live-renamed");
        let link = dir.path().join("codex");
        std::os::unix::fs::symlink("/bin/sleep", &link).unwrap();
        // Unique durations name our two processes in the machine-wide table.
        let marks = [" 41.2501", " 41.2502"];
        let mut children = [
            in_terminal(&format!(
                "exec -a /opt/renamed/codex /bin/sleep{}",
                marks[0]
            )),
            in_terminal(&format!("exec {}{}", link.display(), marks[1])),
        ];
        let find =
            |rows: &[ProcRow], mark: &str| rows.iter().find(|r| r.args.ends_with(mark)).cloned();
        let mut seen = [None, None];
        for _ in 0..100 {
            let rows = terminal_process_rows(None);
            let candidates = tui_candidates(&rows, &HashSet::new());
            seen = marks.map(|m| find(&rows, m).filter(|r| candidates.contains(&r.pid)));
            if seen.iter().all(Option::is_some) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let whole = process_rows(None);
        for child in &mut children {
            let _ = child.kill();
            let _ = child.wait();
        }
        for row in seen.iter().flatten() {
            let _ = procs::terminate(row.pid);
        }
        let [renamed, symlinked] = seen;
        let renamed = renamed.expect("the renamed codex is a candidate");
        let symlinked = symlinked.expect("the symlinked codex is a candidate");
        assert_eq!(renamed.args, "/opt/renamed/codex 41.2501");
        assert_eq!(symlinked.args, format!("{} 41.2502", link.display()));
        for row in [&renamed, &symlinked] {
            assert!(
                whole.contains(row),
                "the whole table has the same row: {row:?}"
            );
        }
    }

    /// AD-03: `allAdapters = [claudeAdapter, codexAdapter]`, and of those only Codex implements
    /// `discoverLive`: the helper's discovery sweep and provisional reconcile run for Codex records alone;
    /// OpenCode, Cursor, Antigravity and Devin are deliberately absent, and so is an unknown literal or a
    /// Claude record (no `agent` key reads as Claude, never as discovery-capable).
    #[test]
    fn only_codex_is_discovery_capable() {
        use crate::agents::Agent;
        let capable: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|a| is_discovery_agent(a.as_str()))
            .collect();
        assert_eq!(capable, [Agent::Codex]);
        for literal in ["", "Codex", "codex ", "gemini"] {
            assert!(!is_discovery_agent(literal), "{literal:?}");
        }
    }
}
