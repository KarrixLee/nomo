//! Which live process is a Codex session's window (`adapter.ts` `codexLocateTuiPid`,
//! `codexSessionIsDesktop`, `codexDesktopOriginator`, `codexDesktopAppPid`), for "Open on Mac".
//!
//! Claude is trivial; Codex is not — the record's pid can be an `app-server` host, a resumed thread, or a
//! provisional discovery sentinel — so this is an explicit, ordered correlation heuristic that STOPS at
//! the first unambiguous hit and otherwise gives up. Precision over magic: focusing the WRONG window is
//! worse than doing nothing, so every tie, every unresolvable set and every failed probe yields nothing.

use std::collections::HashSet;
use std::path::Path;

use super::live::{self, ProcRow};
use super::rollout;
use crate::agents::locate::{LocateReason, Located};
use crate::base::fsx;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::record::Record;

/// `session_meta` embeds the whole base instructions (~41 KB measured): the head read must hold it.
const ROLLOUT_META_HEAD_BYTES: usize = 64 * 1024;

/// Rollout `originator` values that mean "this session was created by the Codex DESKTOP app" (current
/// "Codex Desktop", 0.147; `codex_work_desktop`, the same app's older stamp still on disk). Every other
/// originator — "codex-tui", an editor extension's — is deliberately absent: only a session whose
/// front-end IS a Mac app has a Mac app window to raise.
///
/// ponytail: matched literally, so an OpenAI rename silently reverts this to a no-op. Upgrade path: a
/// structural signal (the app's bundle path in the rollout) — none exists in 0.147's `session_meta`.
const DESKTOP_ORIGINATORS: [&str; 2] = ["Codex Desktop", "codex_work_desktop"];

/// `codexDesktopOriginator(head)`.
pub fn desktop_originator(head: &str) -> bool {
    rollout::rollout_meta_originator(head)
        .is_some_and(|o| DESKTOP_ORIGINATORS.contains(&o.as_str()))
}

/// `codexDesktopAppPid(rows)`: the app's Electron main is the ONE process whose argv carries the bundle's
/// executable path `…/ChatGPT.app/Contents/MacOS/…`; every helper (renderer, GPU, the bundled `codex`
/// app-server) lives under `Contents/Frameworks/` or `Contents/Resources/`. Two copies are no answer.
pub fn desktop_app_pid(rows: &[ProcRow]) -> Option<Pid> {
    let mut matched = rows
        .iter()
        .filter(|r| r.args.contains("/ChatGPT.app/Contents/MacOS/"));
    let first = matched.next()?;
    matched.next().is_none().then_some(first.pid)
}

/// `codexSessionIsDesktop`: the session's rollout says its front-end is the desktop app. No rollout path,
/// an unreadable rollout or any other originator is no evidence.
fn session_is_desktop(record: &Record) -> bool {
    record
        .transcript()
        .filter(|t| !t.is_empty())
        .and_then(|t| fsx::read_prefix(Path::new(t), ROLLOUT_META_HEAD_BYTES).ok())
        .is_some_and(|head| desktop_originator(&head))
}

fn found(pid: Pid, reason: LocateReason) -> Located {
    Located {
        pid: Some(pid),
        reason: Some(reason),
    }
}

fn none(reason: LocateReason) -> Located {
    Located {
        pid: None,
        reason: Some(reason),
    }
}

/// `codexLocateTuiPid`. ORDERED; the first unambiguous hit wins:
///   1. `record.pid` is itself a live Codex TUI.
///   2. the session id is the `codex-pid-<n>` sentinel and `<n>` is a live TUI.
///
///   2.5. the rollout says the front-end is the Codex DESKTOP app → the APP's own GUI process, or nothing:
///        decisive, so a desktop session never falls through to step 5's lone TUI (the wrong window).
///        It sits after the two exact hits so an ordinary terminal session never pays for the rollout read.
///
///   3. exact `record.origin.cwd` equality (never the label: basenames collide across checkouts). One →
///      it; several → continue with only those.
///   4. with a known `sessionStartedAt`, the candidate whose process start is STRICTLY closest. A tie or
///      no resolvable start → nothing.
///   5. nothing correlated: only a machine with exactly ONE Codex TUI is unambiguous.
pub fn locate_tui_pid(session_id: &SessionId, record: &Record, proc_tag: Option<&str>) -> Located {
    // The known set is EMPTY on purpose: discovery excludes tracked pids, but a locate asks about a
    // tracked session, so its own process must remain a candidate.
    let rows = live::process_rows(proc_tag);
    let candidates = live::tui_candidates(&rows, &HashSet::new());

    if let Some(pid) = record.number_field("pid").and_then(Pid::from_f64)
        && candidates.contains(&pid)
    {
        return found(pid, LocateReason::RecordPid);
    }
    if let Some(sentinel) = live::sentinel_pid(session_id.as_str())
        && candidates.contains(&sentinel)
    {
        return found(sentinel, LocateReason::SentinelPid);
    }
    if session_is_desktop(record) {
        return desktop_app_pid(&rows).map_or_else(
            // The desktop app is not running.
            || none(LocateReason::NoCandidate),
            |pid| found(pid, LocateReason::DesktopApp),
        );
    }
    if candidates.is_empty() {
        return none(LocateReason::NoCandidate);
    }

    let origin_cwd = record
        .origin()
        .and_then(|o| o.get("cwd"))
        .and_then(serde_json::Value::as_str)
        .filter(|c| !c.is_empty());
    let matched: Vec<Pid>;
    let subset: &[Pid] = if let Some(cwd) = origin_cwd {
        matched = candidates
            .iter()
            .copied()
            .filter(|pid| procs::cwd(*pid).is_some_and(|c| c.to_string_lossy() == cwd))
            .collect();
        if let [only] = matched.as_slice() {
            return found(*only, LocateReason::CwdUnique);
        }
        // Several → tiebreak within them; none → the empty-subset fallback below.
        &matched
    } else {
        &candidates
    };

    let session_start = record.number_field("sessionStartedAt");
    if subset.len() > 1 {
        let Some(session_start) = session_start else {
            // Several plausible TUIs and no tiebreak key.
            return none(LocateReason::Ambiguous);
        };
        let mut best: Option<(Pid, f64)> = None;
        let mut tied = false;
        for pid in subset {
            let Some(started) = procs::process(*pid).and_then(|p| p.started_at) else {
                continue;
            };
            let delta = (f64_of(started.0 * 1000) - session_start).abs();
            match best {
                Some((_, d)) if delta > d => {}
                #[expect(
                    clippy::float_cmp,
                    reason = "an exact tie of two whole-second distances is the case being detected"
                )]
                Some((_, d)) if delta == d => tied = true,
                _ => {
                    best = Some((*pid, delta));
                    tied = false;
                }
            }
        }
        return match best {
            Some((pid, _)) if !tied => found(pid, LocateReason::StartTime),
            // Equally close, or nothing resolved: refuse to guess.
            _ => none(LocateReason::Ambiguous),
        };
    }
    // A lone cwd match already returned above.
    match candidates.as_slice() {
        [only] => found(*only, LocateReason::OnlyCandidate),
        _ => none(LocateReason::Ambiguous),
    }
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
    fn the_desktop_app_is_exactly_one_main_process() {
        let row = |pid, args: &str| ProcRow {
            pid: Pid(pid),
            args: args.to_owned(),
        };
        let app = row(1, "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT");
        let server = row(
            2,
            "/Applications/ChatGPT.app/Contents/Resources/codex app-server",
        );
        assert_eq!(
            desktop_app_pid(&[server.clone(), app.clone()]),
            Some(Pid(1))
        );
        assert_eq!(desktop_app_pid(std::slice::from_ref(&server)), None);
        let copy = row(
            3,
            "/Users/x/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
        );
        assert_eq!(desktop_app_pid(&[app, server, copy]), None);
        let meta =
            |o: &str| format!(r#"{{"type":"session_meta","payload":{{"originator":"{o}"}}}}"#);
        assert!(desktop_originator(&meta("Codex Desktop")));
        assert!(desktop_originator(&meta("codex_work_desktop")));
        assert!(!desktop_originator(&meta("codex-tui")));
    }
}
