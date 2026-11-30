//! The undelivered-done net (`correctPendingDone`, `shouldPendingDoneCheck`, `pendingDoneSettleWrite`,
//! `pendingDoneRetryWrite`; `cc-watchdog.ts:2942-3156`).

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

/// `correctPendingDone`. M6 IN PROGRESS: not ported yet (never takes a session).
pub async fn correct(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}
