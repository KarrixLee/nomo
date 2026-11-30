//! Retirement-grade Codex TUI ownership (`cc-watchdog.ts` `locateCodexOwnedTui`, `correlateCodexTuiPid`,
//! `resolveCodexTuiOwner`; `:251-264`, `:590-643`): the exact evidence the retire net, the idle reap and
//! the Plan-picker nets accept before calling a Codex session's terminal its owner.
//!
//! The general focus locator may use a lone machine-wide TUI or a cwd match as a convenience; neither alone
//! is enough to suppress discovery or declare a working row idle. Only direct pid/sentinel ownership, or
//! the strict cwd + process/session-birth correlation, counts.

use serde_json::Value;

use crate::agents::locate::{LocateReason, locate_tui_pid};
use crate::base::jsstr::is_js_whitespace;
use crate::base::paths::node;
use crate::base::procs::{self, Pid};
use crate::session::SessionId;
use crate::session::record::Record;

use super::run::HelperEnv;

/// Maximum distance between the real-TTY process birth and the rollout/session birth
/// (`CODEX_TUI_SESSION_START_SKEW_MS`). The pair normally lands within seconds; a resume, an old idle TUI,
/// missing start data or two nearby TUIs deliberately fails the correlation and leaves the hard TTL as the
/// only terminal backstop.
pub const SESSION_START_SKEW_MS: f64 = 30_000.0;
/// How far the session may seem to start BEFORE its TUI (`CODEX_TUI_SESSION_START_FUTURE_SLOP_MS`).
const SESSION_START_FUTURE_SLOP_MS: f64 = 2_000.0;

/// A record's number field as a live-checkable pid (a JavaScript number that can name a process).
fn pid_of(record: &Record, key: &str) -> Option<Pid> {
    record.number_field(key).and_then(Pid::from_f64)
}

fn origin_text<'r>(record: &'r Record, key: &str) -> Option<&'r str> {
    record.origin()?.get(key).and_then(Value::as_str)
}

/// `/(?:^|\/)codex app-server(?:\s|$)/`.
fn names_codex_app_server(command: &str) -> bool {
    const NEEDLE: &str = "codex app-server";
    command.match_indices(NEEDLE).any(|(at, _)| {
        let before_ok = command
            .get(..at)
            .and_then(|h| h.chars().next_back())
            .is_none_or(|c| c == '/');
        let after_ok = command
            .get(at + NEEDLE.len()..)
            .and_then(|t| t.chars().next())
            .is_none_or(is_js_whitespace);
        before_ok && after_ok
    })
}

/// `correlateCodexTuiPid`: precision-biased daemon-session → real-TTY correlation. All evidence is
/// mandatory: a standalone-daemon hook record, an exact cwd and finite birth time on both sides, births
/// within the skew, the candidate alive, and exactly ONE candidate qualifying.
pub fn correlate_codex_tui_pid(
    record: &Record,
    candidates: &[Record],
    alive: &dyn Fn(Pid) -> bool,
) -> Option<Pid> {
    if record.agent_literal() != Some("codex") || record.provisional() {
        return None;
    }
    let cwd = origin_text(record, "ppid_command")
        .filter(|owner| owner.contains("/standalone/") && names_codex_app_server(owner))
        .and_then(|_| origin_text(record, "cwd"))
        .filter(|c| !c.is_empty())?;
    let started_at = record.number_field("sessionStartedAt")?;
    let mut matches = candidates.iter().filter_map(|candidate| {
        let pid = pid_of(candidate, "pid");
        let tui_started = candidate.number_field("tuiStartedAt")?;
        let skew = started_at - tui_started;
        (candidate.provisional()
            && candidate.agent_literal() == Some("codex")
            && candidate.text_field("tuiCwd") == Some(cwd)
            && candidate.number_field("pid").is_some()
            && (-SESSION_START_FUTURE_SLOP_MS..=SESSION_START_SKEW_MS).contains(&skew)
            && pid.is_some_and(alive))
        .then_some(pid)
        .flatten()
    });
    let only = matches.next()?;
    matches.next().is_none().then_some(only)
}

/// `resolveCodexTuiOwner`: only retirement-grade ownership. A cached precision correlation (`tuiPid`)
/// wins; provisional rows and direct CLI hook parents own themselves; a daemon-fronted record must pass the
/// strict join, so a headless app-server job cannot borrow an unrelated lone TUI.
pub fn resolve_codex_tui_owner(
    record: &Record,
    candidates: &[Record],
    alive: &dyn Fn(Pid) -> bool,
) -> Option<Pid> {
    if record.agent_literal() != Some("codex") {
        return None;
    }
    if let Some(tui) = pid_of(record, "tuiPid").filter(|p| alive(*p)) {
        return Some(tui);
    }
    let own = pid_of(record, "pid").filter(|p| alive(*p));
    if record.provisional() && own.is_some() {
        return own;
    }
    if let Some(command) = origin_text(record, "ppid_command") {
        let mut tokens = command.split(is_js_whitespace).filter(|t| !t.is_empty());
        let exe = tokens.next().map_or("", node::basename);
        let second = tokens.next();
        let exec = second == Some("exec") || tokens.any(|t| t == "exec");
        if exe == "codex" && second != Some("app-server") && !exec && own.is_some() {
            return own;
        }
    }
    correlate_codex_tui_pid(record, candidates, alive)
}

/// `locateCodexOwnedTui(sessionId, record)`: direct pid / sentinel ownership, a cached correlation, or the
/// strict cwd + start-time join; a lone machine-wide TUI or a cwd match alone is NOT enough.
#[expect(
    clippy::unused_async,
    reason = "the shared signature the retire net and the idle reap await; today's process facts are kernel calls"
)]
pub async fn locate_codex_owned_tui(
    env: &HelperEnv,
    id: &SessionId,
    record: &Record,
) -> Option<Pid> {
    // First spend the same exact evidence the LAN parity path persists: direct hook/discovery ownership,
    // a cached correlation, or the strict daemon↔provisional cwd/start join.
    let candidates = super::discover::read_all_records(&env.paths.sessions_dir());
    if let Some(owner) = resolve_codex_tui_owner(record, &candidates, &procs::alive) {
        return Some(owner);
    }
    let located = locate_tui_pid("codex", id, record, &env.seams);
    matches!(
        located.reason,
        Some(LocateReason::RecordPid | LocateReason::SentinelPid)
    )
    .then_some(located.pid)
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    /// `ledger-watchdog-codex-tui.json`: `correlateCodexTuiPid` and `resolveCodexTuiOwner` against an
    /// injected liveness set.
    #[test]
    fn codex_tui_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-codex-tui.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            let record = Record::parse(&input["record"].to_string()).unwrap();
            let candidates: Vec<Record> = input["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| Record::parse(&c.to_string()).unwrap())
                .collect();
            let alive_pids: Vec<u64> = input["alivePids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_u64().unwrap())
                .collect();
            let alive = |p: Pid| alive_pids.contains(&u64::from(p.0));
            let got = if name.starts_with("correlateCodexTuiPid") {
                correlate_codex_tui_pid(&record, &candidates, &alive)
            } else if name.starts_with("resolveCodexTuiOwner") {
                resolve_codex_tui_owner(&record, &candidates, &alive)
            } else {
                panic!("unknown function in {name}");
            };
            let expected = row["expected"]
                .as_u64()
                .map(|p| Pid(u32::try_from(p).unwrap()));
            assert_eq!(got, expected, "{name}");
            checked += 1;
        }
        assert_eq!(checked, 20);
    }

    #[test]
    fn the_app_server_pattern() {
        assert!(names_codex_app_server(
            "/x/standalone/current/codex app-server --listen"
        ));
        assert!(names_codex_app_server("codex app-server"));
        assert!(!names_codex_app_server("mycodex app-server"));
        assert!(!names_codex_app_server("codex app-servers"));
        assert!(!names_codex_app_server("codex  app-server"));
    }
}
