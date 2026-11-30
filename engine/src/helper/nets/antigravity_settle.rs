//! The Antigravity settle tick and stranded-reply resume (`antigravitySettleTick`, `antigravityRunSettled`,
//! `antigravityTurnContinuing`, `antigravityOwnerGone`; `sweepStrandedReplies` from the sweep;
//! `cc-watchdog.ts:2621-2703`, `:3913-3926`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::base::config::Config;
use crate::session::SessionId;
use crate::session::record::Record;

use crate::helper::run::{Cycle, HelperEnv, HelperState};

/// One settle tick (every 10 s, scaled; between sweeps). M6 IN PROGRESS: not ported yet.
pub async fn settle_tick(_env: &HelperEnv, _config: &Config, _state: &mut HelperState) {}

/// A phone reply stranded behind an `agy` that has since exited is resumed; when paired, the new receipts
/// are published at once. M6 IN PROGRESS: not ported yet.
pub async fn resume_stranded_replies(
    _env: &HelperEnv,
    _cx: Option<&mut Cycle<'_>>,
    _dir: &Path,
    _id: &SessionId,
    _record: &Record,
) {
}
