//! The `.hold` marker gate and housekeeping (`decisionHoldIsLive`, `pruneStaleDecisionHolds`;
//! `cc-watchdog.ts:2095-2135`, `:3805-3854`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::base::config::Config;
use crate::base::procs::{self, Pid};
use crate::hook::guards::HOLD_MAX_AGE_MS;
use crate::session::SessionId;
use crate::session::marker::{parse_hold, read_decision_hold_text};

use crate::helper::run::HelperEnv;

/// `stateHoldLive(hold, alive, now)` over the marker on disk (`decisionHoldIsLive`): a non-empty blob, a
/// finite `at` within 600 s, a finite holder pid that is alive. FAILS OPEN (false) on any read problem:
/// failing closed would suppress every corrective on the machine.
pub fn decision_hold_is_live(sessions_dir: &Path, id: &SessionId, now: UnixMillis) -> bool {
    let Some(text) = read_decision_hold_text(sessions_dir, id) else {
        return false;
    };
    let mut scratch = None;
    let Some(hold) = parse_hold(&text, &mut scratch) else {
        return false;
    };
    let Some(at) = hold.at.0.filter(|a| a.is_finite()) else {
        return false;
    };
    if hold.blob.non_empty().is_none() {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let age = now.0 as f64 - at;
    if age > HOLD_MAX_AGE_MS {
        return false;
    }
    hold.pid
        .0
        .filter(|p| p.is_finite())
        .and_then(Pid::from_f64)
        .is_some_and(procs::alive)
}

/// `pruneStaleDecisionHolds(files, {resolveCard})`. M6 IN PROGRESS: not ported yet (removes nothing).
pub async fn prune_stale_holds(
    _env: &HelperEnv,
    _config: Option<&Config>,
    _dir: &Path,
    _names: &[String],
    _now: UnixMillis,
) -> usize {
    0
}
