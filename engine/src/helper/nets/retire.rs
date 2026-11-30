//! The idle-done retire (`retireDoneStale`, `isRetireEligible`; `cc-watchdog.ts:3343-3497`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::session::SessionId;
use crate::session::record::Record;

use super::Retire;
use crate::helper::run::Cycle;

/// `retireDoneStale`. M6 IN PROGRESS: not ported yet.
pub async fn retire_done_stale(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Retire {
    Retire::Skip
}
