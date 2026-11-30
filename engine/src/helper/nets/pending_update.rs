//! The undelivered-update net and the shared resend back-off (`correctPendingUpdate`,
//! `shouldPendingUpdateCheck`, `resendBackoffMs`, `resendAllowed`, `noteResend`; `cc-watchdog.ts:3158-3262`).
//!
//! The back-off clock is pairing-wide and in memory: it throttles this process's long-timeout sends (the
//! debt resends, the staleness beat, and the courier's held-`end` retries all ride it).

#![allow(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::cell::Cell;
use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::base::seams::scaled;
use crate::session::SessionId;
use crate::session::record::Record;

use super::Fix;
use crate::helper::run::Cycle;

/// `RESEND_BACKOFF_MAX_MS` before scaling: well inside the island's 600 s stale-date.
const RESEND_BACKOFF_MAX_MS: f64 = 60_000.0;

/// `resendBackoff = {failures, nextAt}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResendBackoff {
    pub failures: u32,
    pub next_at: i64,
}

/// `resendBackoffMs(failures)`: `min(POLL_MS * 2^(failures-1), RESEND_BACKOFF_MAX_MS)`, 0 for none.
/// `poll_ms` and `time_scale` are the seams (`NOMO_POLL_MS`, `NOMO_TIME_SCALE`).
pub fn backoff_ms(failures: u32, poll_ms: f64, time_scale: f64) -> f64 {
    if failures == 0 {
        return 0.0;
    }
    let doubling = 2f64.powi(i32::try_from(failures - 1).unwrap_or(i32::MAX));
    (poll_ms * doubling).min(scaled(RESEND_BACKOFF_MAX_MS, time_scale))
}

/// `resendAllowed(now)`.
pub fn resend_allowed(clock: &Cell<ResendBackoff>, now: UnixMillis) -> bool {
    now.0 >= clock.get().next_at
}

/// `noteResend(delivered, now)`: feed one long-timeout send's result in; returns the wait it armed (0 on
/// delivery).
pub fn note_resend(
    clock: &Cell<ResendBackoff>,
    delivered: bool,
    now: UnixMillis,
    poll_ms: f64,
    time_scale: f64,
) -> f64 {
    let failures = if delivered {
        0
    } else {
        clock.get().failures.saturating_add(1)
    };
    let wait = backoff_ms(failures, poll_ms, time_scale);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a back-off of at most 60 s in ms fits i64 exactly"
    )]
    let next_at = if delivered { 0 } else { now.0 + wait as i64 };
    clock.set(ResendBackoff { failures, next_at });
    wait
}

/// `correctPendingUpdate`. M6 IN PROGRESS: not ported yet.
pub async fn correct(
    _cx: &mut Cycle<'_>,
    _path: &Path,
    _id: &SessionId,
    _record: &Record,
    _now: UnixMillis,
) -> Fix {
    Fix::Uncorrected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_its_cap_and_resets_on_delivery() {
        assert_eq!(backoff_ms(0, 5000.0, 1.0), 0.0);
        let waits: Vec<f64> = (1..=6).map(|f| backoff_ms(f, 5000.0, 1.0)).collect();
        assert_eq!(
            waits,
            [5000.0, 10_000.0, 20_000.0, 40_000.0, 60_000.0, 60_000.0]
        );
        assert_eq!(backoff_ms(40, 5000.0, 1.0), 60_000.0);
        let clock = Cell::new(ResendBackoff::default());
        assert!(resend_allowed(&clock, UnixMillis(0)));
        assert_eq!(
            note_resend(&clock, false, UnixMillis(1000), 5000.0, 1.0),
            5000.0
        );
        assert!(!resend_allowed(&clock, UnixMillis(5999)));
        assert!(resend_allowed(&clock, UnixMillis(6000)));
        assert_eq!(
            note_resend(&clock, false, UnixMillis(6000), 5000.0, 1.0),
            10_000.0
        );
        assert_eq!(
            note_resend(&clock, true, UnixMillis(7000), 5000.0, 1.0),
            0.0
        );
        assert_eq!(clock.get(), ResendBackoff::default());
    }
}
