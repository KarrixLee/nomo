//! The Antigravity settle tick (`antigravitySettleTick`, `antigravityRunSettled`, `antigravityTurnContinuing`,
//! `antigravityOwnerGone`; `cc-watchdog.ts:2621-2703`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use crate::base::config::Config;
use crate::helper::run::{HelperEnv, HelperState};

/// One settle tick (every 10 s, scaled; between sweeps). M6 IN PROGRESS: not ported yet.
pub async fn settle_tick(_env: &HelperEnv, _config: &Config, _state: &mut HelperState) {}
