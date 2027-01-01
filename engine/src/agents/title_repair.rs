//! Each agent's title-repair seam (`AgentAdapter.titleRepair` of `codexAdapter`, `cursorAdapter`,
//! `antigravityAdapter`, `devinAdapter` in `adapter.ts`): which rows the helper's title-repair net looks at,
//! and where a late title comes from. Claude names its session from the transcript on the very first hook,
//! so it has no seam; neither do OpenCode and an agent this build does not know.

use std::path::Path;

use crate::activity::sqlite::{
    antigravity_chat_title, cursor_chat_title, cursor_state_db, devin_session_meta,
    devin_sessions_db,
};
use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::paths::{EnvLookup, codex_home};
use crate::hook::HookInput;
use crate::session::SessionId;
use crate::session::record::Record;

/// How long the helper keeps looking for a chat name after a Cursor / Antigravity / Devin turn's stop
/// (`CURSOR_TITLE_REPAIR_MS`, one lookup per sweep). Cursor names a chat within seconds of its first
/// prompt; this is slack for its disk flush.
pub const CURSOR_TITLE_REPAIR_MS: f64 = 120_000.0;

/// How much of a Codex rollout HEAD the fallback scans (`TITLE_REPAIR_HEAD_BYTES`): the first
/// `user_message` rides the opening lines. Matches the hook's title scan.
const TITLE_REPAIR_HEAD_BYTES: usize = 128 * 1024;

/// `adapter.titleRepair.due(record, now)` for the record's agent (`agentKindOf`). The provisional exclusion
/// is the net's, not the agent's.
pub fn due(record: &Record, now: UnixMillis) -> bool {
    match record.agent() {
        // A SessionStart ships title:"" and Codex can drop every later hook: repair until one lands.
        Some(Agent::Codex) => record.title().is_none_or(str::is_empty),
        // DONE rows only, and only for a short while after the stop. A finished row is the one state no
        // hook is about to rewrite, so a title-only frame cannot cross a live turn's own frames; and a row
        // whose chat has no name (the CLI) stops costing a lookup per sweep after the window.
        Some(Agent::Cursor | Agent::Antigravity | Agent::Devin) => {
            record.last_event() == Some("done")
                && record
                    .number_field("ts")
                    .is_some_and(|ts| f64_of(now.0) - ts < CURSOR_TITLE_REPAIR_MS)
        }
        Some(Agent::Claude | Agent::OpenCode | Agent::Muse) | None => false,
    }
}

/// The title the agent's own store now holds for this session, or `None` (not there yet, or no seam).
///
/// Codex has no lookup seam: its adapter title re-runs with no hook input, which reduces to the PRIMARY
/// `session_index.jsonl` thread name plus the rollout-prefix fallback (both readable by sweep time even if
/// every post-SessionStart hook was dropped). An unreadable rollout leaves the index lookup alone.
pub fn resolve(id: &SessionId, record: &Record, env: &impl EnvLookup) -> Option<String> {
    match record.agent()? {
        Agent::Codex => {
            let prefix = record
                .transcript()
                .filter(|t| !t.is_empty())
                .and_then(|t| fsx::read_prefix(Path::new(t), TITLE_REPAIR_HEAD_BYTES).ok())
                .unwrap_or_default();
            crate::agents::codex::title(
                id.as_str(),
                &prefix,
                &HookInput::default(),
                &codex_home(env),
            )
        }
        Agent::Cursor => cursor_chat_title(id.as_str(), &cursor_state_db(env)),
        Agent::Antigravity => antigravity_chat_title(id.as_str(), None, env),
        Agent::Devin => devin_session_meta(id.as_str(), &devin_sessions_db(env)).title,
        Agent::Claude | Agent::OpenCode | Agent::Muse => None,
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

    fn rec(json: &str) -> Record {
        Record::parse(json).unwrap()
    }

    #[test]
    fn who_is_due() {
        let now = UnixMillis(1_000_000);
        assert!(due(&rec(r#"{"agent":"codex"}"#), now));
        assert!(due(&rec(r#"{"agent":"codex","title":""}"#), now));
        assert!(due(&rec(r#"{"agent":"codex","title":5}"#), now));
        assert!(!due(&rec(r#"{"agent":"codex","title":"T"}"#), now));
        assert!(!due(&rec(r#"{"title":""}"#), now), "Claude has no seam");
        assert!(!due(&rec(r#"{"agent":"opencode","title":""}"#), now));
        assert!(!due(&rec(r#"{"agent":"newer-thing","title":""}"#), now));
        for agent in ["cursor", "antigravity", "devin"] {
            let row = |last: &str, ts: i64| {
                rec(&format!(
                    r#"{{"agent":"{agent}","lastEvent":"{last}","ts":{ts}}}"#
                ))
            };
            assert!(due(&row("done", 1_000_000 - 119_999), now), "{agent}");
            assert!(!due(&row("done", 1_000_000 - 120_000), now), "{agent}");
            assert!(!due(&row("working", 1_000_000), now), "{agent}");
        }
    }

    /// AG-149: the Cursor adapter's title resolve is `cursorChatTitle`: the name the Cursor desktop app
    /// gave the chat, read from its global state database.
    #[test]
    fn a_cursor_row_resolves_its_title_from_cursors_chat_name() {
        let dir = crate::base::fsx::testdir::TestDir::new("title-repair-cursor");
        let home = dir.path().to_string_lossy().into_owned();
        let env = |k: &str| (k == "HOME").then(|| home.clone());
        let db = cursor_state_db(&env);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                r#"create table cursorDiskKV (key text unique on conflict replace, value blob);
                   insert into cursorDiskKV values ('composerData:c1', '{"name":"Fix the flaky retry"}');"#,
            )
            .unwrap();
        let id = SessionId::parse("c1").unwrap();
        assert_eq!(
            resolve(&id, &rec(r#"{"agent":"cursor"}"#), &env).as_deref(),
            Some("Fix the flaky retry")
        );
        assert_eq!(
            resolve(&id, &rec(r#"{"agent":"devin"}"#), &env),
            None,
            "only the Cursor row reads Cursor's store"
        );
    }
}
