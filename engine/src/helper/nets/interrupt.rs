//! The interrupt-recovery net (`correctInterrupt`, `shouldInterruptCheck`, `devinTurnRejected`;
//! `cc-watchdog.ts:2137-2360`).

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

/// `correctInterrupt`. M6 IN PROGRESS: not ported yet.
pub async fn correct(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}
