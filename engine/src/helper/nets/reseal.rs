//! The re-pair reseal (`resealForPairing`, `shouldReseal`; `cc-watchdog.ts:3264-3341`).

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

/// `resealForPairing`. M6 IN PROGRESS: not ported yet.
pub async fn reseal_for_pairing(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}
