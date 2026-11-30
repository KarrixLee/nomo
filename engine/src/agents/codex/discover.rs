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
}
