//! The idle-provisional corrective (`correctIdleProvisional`, `shouldIdleProvisionalCheck`;
//! `cc-watchdog.ts:2467-2541`).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::session::SessionId;
use crate::session::record::Record;

use super::Fix;
use crate::helper::run::Cycle;

/// `correctIdleProvisional`. M6 IN PROGRESS: not ported yet.
pub async fn correct_idle_provisional(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
) -> Fix {
    Fix::Uncorrected
}
