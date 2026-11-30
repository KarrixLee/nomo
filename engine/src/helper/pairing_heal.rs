//! The pending-pairing self-heal (`cc-watchdog.ts` `pendingPairingExpired`, `removePendingConfig`,
//! `selfHealPairing`): if `pair wait` never ran (Ctrl-C, closed terminal) but the phone claimed, this
//! long-lived process completes the pairing.

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use crate::base::clock::UnixMillis;
use crate::base::config::PendingConfig;
use crate::base::fsx;
use crate::base::paths::StatePaths;

use super::run::{HelperEnv, PAIRING_TTL_MS};

/// `selfHealPairing`'s verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heal {
    /// Completed, or transient (pending / network): keep looping.
    Continue,
    /// Rejected or tampered claim: stop, leave the config in place.
    Stop,
    /// The pending record is gone and the config did not complete under us: delete it and stop.
    Cleanup,
}

/// `pendingPairingExpired`: `createdAt + PAIRING_TTL_MS`, else this process's fallback deadline.
pub fn pending_pairing_expired(
    pending: &PendingConfig,
    now: UnixMillis,
    fallback_deadline: UnixMillis,
) -> bool {
    let deadline = pending
        .created_at
        .map_or(fallback_deadline, |c| UnixMillis(c.0 + PAIRING_TTL_MS));
    now.0 >= deadline.0
}

/// `removePendingConfig`: delete the pending `config.json` and the pairing page beside it (it embeds the
/// QR secret and the one-time code). ENOENT is fine.
pub fn remove_pending_config(paths: &StatePaths) {
    fsx::remove_if_present(&paths.config());
    fsx::remove_if_present(&paths.pair_html());
}

/// `selfHealPairing`. M6 IN PROGRESS: not ported yet (always "continue").
pub async fn self_heal_pairing(_env: &HelperEnv, _pending: &PendingConfig) -> Heal {
    Heal::Continue
}
