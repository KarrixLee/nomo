//! Time units and "now", with the `NOMO_TEST_NOW_MS` seam (`test-seams.ts` `installTestClock`).
//!
//! The wire mixes units and a mix-up is silent (facts, "Traps" 6): envelope `ts`, `startedAt` and every
//! record stamp are epoch MILLISECONDS; the blob's `at` and `turnStartedAt` are epoch SECONDS. Two types,
//! so the compiler keeps them apart.

use std::time::{SystemTime, UNIX_EPOCH};

/// Epoch milliseconds (`Date.now()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixMillis(pub i64);

/// Epoch seconds (the blob's `at` and `turnStartedAt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixSeconds(pub i64);

/// A JavaScript number read as a whole time value: finite only, fraction dropped. Every writer of the
/// files these come from stores `Date.now()`-style integers, so the floor never changes a real value.
fn js_whole(n: f64) -> Option<i64> {
    if !n.is_finite() || n.abs() > 9.007_199_254_740_992e15 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "finite and within ±2^53, so it fits i64 exactly after floor"
    )]
    let whole = n.floor() as i64;
    Some(whole)
}

impl UnixSeconds {
    /// A JavaScript number of epoch seconds (`turnStartedAt`, `at`), as [`UnixMillis::from_js`].
    pub fn from_js(n: f64) -> Option<Self> {
        js_whole(n).map(Self)
    }
}

impl UnixMillis {
    /// A JavaScript number of epoch milliseconds read from a record, a config or a marker: `None` unless
    /// finite (and within the exact range of a double); a fraction is dropped.
    pub fn from_js(n: f64) -> Option<Self> {
        js_whole(n).map(Self)
    }

    /// `Math.floor(ms / 1000)`: floor, also for a (theoretical) negative stamp.
    pub const fn to_seconds(self) -> UnixSeconds {
        UnixSeconds(self.0.div_euclid(1000))
    }
}

/// "Now" for one process. Under `NOMO_TEST_NOW_MS=<n>` it starts at `<n>` and then advances in real
/// time: a frozen clock would turn every "wait until" loop into a hang.
#[derive(Debug, Clone, Copy, Default)]
pub struct Clock {
    offset_ms: i64,
}

impl Clock {
    /// The real clock.
    pub const fn real() -> Self {
        Self { offset_ms: 0 }
    }

    /// The clock the seam asks for: `start` (a finite number > 0) becomes "now" at this moment.
    pub fn starting_at(start: Option<f64>) -> Self {
        match start {
            Some(start) if start.is_finite() && start > 0.0 => {
                let real = system_now_ms();
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a finite epoch-ms value is far inside i64; fractions of a ms are dropped like Date.now() has none"
                )]
                let start = start as i64;
                Self {
                    offset_ms: start - real,
                }
            }
            _ => Self::real(),
        }
    }

    pub fn now(self) -> UnixMillis {
        UnixMillis(system_now_ms() + self.offset_ms)
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_numbers_become_whole_times() {
        assert_eq!(
            UnixMillis::from_js(1_795_960_992_221.0),
            Some(UnixMillis(1_795_960_992_221))
        );
        assert_eq!(UnixMillis::from_js(10.9), Some(UnixMillis(10)));
        assert_eq!(UnixMillis::from_js(f64::INFINITY), None);
        assert_eq!(UnixMillis::from_js(f64::NAN), None);
        assert_eq!(UnixMillis::from_js(1e300), None);
        assert_eq!(UnixSeconds::from_js(5.0), Some(UnixSeconds(5)));
    }

    #[test]
    fn units_and_the_test_clock() {
        assert_eq!(
            UnixMillis(1_795_960_992_221).to_seconds(),
            UnixSeconds(1_795_960_992)
        );
        let clock = Clock::starting_at(Some(1_000_000.0));
        let now = clock.now().0;
        assert!((1_000_000..1_010_000).contains(&now), "{now}");
        assert!(Clock::starting_at(Some(-5.0)).now().0 > 1_700_000_000_000);
        assert!(Clock::starting_at(None).now().0 > 1_700_000_000_000);
    }
}
