//! The Antigravity settle tick: between sweeps, every working Antigravity row runs the same idle reap the
//! sweep runs (`cc-watchdog.ts` `antigravitySettleTick`, `ANTIGRAVITY_SETTLE_TICK_MS`; `:2662-2690`). The
//! predicates it leans on live in `agents/antigravity/settle.rs`.
//!
//! A sweep that POSTs for several sessions can take a minute (each POST ~2 s), so an app Stop otherwise
//! waited that long. No working row → one directory listing and nothing else; the run-status read behind
//! it is one stat pair per data dir, plus a temp copy only when the database changed.

use crate::base::fsx;
use crate::session::SessionId;
use crate::session::record::Record;

use super::idle_reap::correct_idle;
use crate::helper::run::Cycle;
use crate::helper::sweep::RECORD_READ_LIMIT;

/// One settle tick (every 10 s, scaled by `NOMO_TIME_SCALE`; `run.rs` calls it between sweeps): every
/// non-done Antigravity row whose last event is `working`/`sessionStart` goes through the idle reap, every
/// guard included. Returns how many such rows there were.
pub async fn settle_tick(cx: &mut Cycle<'_>) -> usize {
    let dir = cx.env.paths.sessions_dir();
    let Ok(listing) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let names: Vec<String> = listing
        .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
        .collect();
    let mut active = 0;
    for name in names {
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        let path = dir.join(&name);
        let Some(record) = fsx::read_limited(&path, RECORD_READ_LIMIT)
            .ok()
            .and_then(|t| Record::parse(&t))
        else {
            continue;
        };
        if record.agent_literal() != Some("antigravity")
            || record.text_field("op") == Some("done")
            || !matches!(record.last_event(), Some("working" | "sessionStart"))
        {
            continue;
        }
        active += 1;
        // A name no session id can have cannot be POSTed for.
        let Some(id) = SessionId::parse(stem) else {
            continue;
        };
        let now = cx.env.now();
        correct_idle(cx, &path, &id, &record, now).await;
    }
    active
}
