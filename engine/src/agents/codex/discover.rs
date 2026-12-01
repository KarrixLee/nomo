//! Live Codex session discovery: Codex fires no hook at session open (openai/codex#15269), so the helper
//! surfaces a PROVISIONAL row per live TUI and the first real hook reconciles it away (`adapter.ts`
//! discovery parts). M3 brings the hook side: matching a hook to its provisional row.

use crate::base::procs::Pid;
use crate::session::SessionId;

/// A provisional record on disk: its sentinel id and the TUI pid it was discovered for.
#[derive(Debug, Clone)]
pub struct Provisional {
    pub session_id: SessionId,
    pub pid: Pid,
}

/// `findProvisionalForPid`: equality first (Codex spawns the hook directly, so the hook's parent IS the
/// TUI), then — only if nothing matched — any provisional whose pid is an ANCESTOR of the hook's parent
/// (a future wrapper process between them). `ancestors` is called only for that second pass.
pub fn find_provisional_for_pid(
    provisionals: &[Provisional],
    hook_pid: Pid,
    ancestors: impl FnOnce(Pid) -> Vec<Pid>,
) -> Option<&Provisional> {
    if let Some(p) = provisionals.iter().find(|p| p.pid == hook_pid) {
        return Some(p);
    }
    let chain = ancestors(hook_pid);
    provisionals.iter().find(|p| chain.contains(&p.pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equality_before_ancestry() {
        let p = |id: &str, pid| Provisional {
            session_id: SessionId::parse(id).unwrap(),
            pid: Pid(pid),
        };
        let rows = [p("codex-pid-5", 5), p("codex-pid-9", 9)];
        let hit =
            find_provisional_for_pid(&rows, Pid(9), |_| unreachable!("no walk on a direct hit"));
        assert_eq!(hit.map(|p| p.session_id.as_str()), Some("codex-pid-9"));
        let via_ancestor = find_provisional_for_pid(&rows, Pid(42), |_| vec![Pid(7), Pid(5)]);
        assert_eq!(via_ancestor.map(|p| p.pid), Some(Pid(5)));
        assert!(find_provisional_for_pid(&rows, Pid(42), |_| vec![]).is_none());
    }

    /// `ledger-adapter-session-lineage`: TS `findProvisionalForPid`, `codexChildSessionGhost`,
    /// `claudeForkResumePredecessor`, `claudeClearPredecessor` and `codexDesktopAppPid`, dispatched on the
    /// row name's first word. `input.ps` rows are `ps` text, read here into rows the way `parseCodexProcs`
    /// did (pid, tty, then the command line).
    ///
    /// SKIPPED, the 4 `codexTuiCandidates` rows: TypeScript takes each candidate's tty from the `ps` row;
    /// the Rust port reads it from the kernel for the live pid (`live::tui_candidates` → `has_real_tty`,
    /// plan 3 `base/procs.rs`, which replaced `ps`), so the rows' made-up pids and tty columns have no input
    /// it could take, and `ProcRow` carries no tty.
    #[test]
    fn ledger_adapter_session_lineage_vectors() {
        use crate::agents::codex::{ghost, live::ProcRow, locate};
        use crate::agents::{TrackedSession, claude};
        use crate::crypto::vectors::{rows, str_at};
        use serde_json::{Value, json};
        let pid = |v: &Value| Pid(u32::try_from(v.as_u64().unwrap()).unwrap());
        let tracked = |v: &Value| -> Vec<TrackedSession> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|t| TrackedSession {
                    session_id: SessionId::parse(str_at(t, "/sessionId")).unwrap(),
                    pid: Some(pid(&t["pid"])),
                    provisional: false,
                    agent: t["agent"].as_str().map(str::to_owned),
                    ts: t["ts"].as_f64().unwrap_or(0.0),
                })
                .collect()
        };
        let mut skipped = 0;
        for r in rows("ledger-adapter-session-lineage.json") {
            let name = str_at(&r, "/name");
            let a = &r["input"];
            let got = match name.split(' ').next() {
                Some("findProvisionalForPid") => {
                    let provisionals: Vec<Provisional> = a["provisionals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| Provisional {
                            session_id: SessionId::parse(str_at(p, "/sessionId")).unwrap(),
                            pid: pid(&p["pid"]),
                        })
                        .collect();
                    let hit = find_provisional_for_pid(&provisionals, pid(&a["hookPid"]), |p| {
                        a["ancestors"][p.0.to_string()]
                            .as_array()
                            .map_or_else(Vec::new, |c| c.iter().map(pid).collect())
                    });
                    json!({ "sessionId": hit.map(|p| p.session_id.as_str()) })
                }
                Some("codexChildSessionGhost") => json!({
                    "ghost": ghost::child_session_ghost(
                        str_at(a, "/sessionId"),
                        str_at(a, "/transcriptPrefix"),
                        pid(&a["hookPid"]),
                        &tracked(&a["tracked"]),
                    )
                }),
                Some("codexTuiCandidates") => {
                    skipped += 1;
                    continue;
                }
                Some("claudeForkResumePredecessor") => json!({
                    "predecessor": claude::fork_resume_predecessor(Some(str_at(a, "/command")))
                }),
                Some("claudeClearPredecessor") => {
                    let t = tracked(&a["tracked"]);
                    let hit =
                        claude::clear_predecessor(str_at(a, "/sessionId"), pid(&a["hookPid"]), &t);
                    json!({ "predecessor": hit.map(|t| t.session_id.as_str()) })
                }
                Some("codexDesktopAppPid") => {
                    let procs: Vec<ProcRow> = match a["ps"].as_str() {
                        Some(ps) => ps
                            .lines()
                            .map(|line| {
                                let (p, rest) = line.trim_start().split_once(' ').unwrap();
                                let (_tty, args) = rest.trim_start().split_once(' ').unwrap();
                                ProcRow {
                                    pid: Pid(p.parse().unwrap()),
                                    args: args.trim_start().to_owned(),
                                }
                            })
                            .collect(),
                        None => a["rows"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|row| ProcRow {
                                pid: pid(&row["pid"]),
                                args: str_at(row, "/args").to_owned(),
                            })
                            .collect(),
                    };
                    json!({ "pid": locate::desktop_app_pid(&procs).map(|p| p.0) })
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
        assert_eq!(skipped, 4, "only the codexTuiCandidates rows are skipped");
    }
}
