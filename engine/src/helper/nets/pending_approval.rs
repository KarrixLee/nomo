//! The pending-approval backstop (`correctPendingApproval`, `shouldPendingApprovalCheck`;
//! `cc-watchdog.ts:2362-2465`).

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

/// `correctPendingApproval`. M6 IN PROGRESS: not ported yet.
pub async fn correct(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}
