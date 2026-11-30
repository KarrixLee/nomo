//! The idle-session reap (`correctIdleClaude`, `correctIdleOnce`, `isClaudeIdleReapEligible`;
//! `cc-watchdog.ts:2543-2940`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::session::SessionId;
use crate::session::record::Record;

use super::Fix;
use crate::helper::run::Cycle;

/// `isClaudeIdleReapEligible`: the predicate the reap AND every heartbeat key on, so the two always agree.
/// M6 IN PROGRESS: not ported yet (never eligible).
pub fn is_idle_reap_eligible(_record: &Record, _now: UnixMillis) -> bool {
    false
}

/// `correctIdleClaude`. M6 IN PROGRESS: not ported yet.
pub async fn correct_idle(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}
