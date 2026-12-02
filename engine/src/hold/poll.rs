//! The decision relay's timing and give-up rules, and its replies (`decision-poll.ts`; the poll half of
//! `permission.ts`). The same constants govern the in-helper Codex relay (M7), so they live here once.
//!
//! The worker's liveness rule bounds all of it: a PENDING decision record whose hook has not polled for
//! 30 s is expired. At the maximum budget the widest gap between two GET arrivals is
//! 2 × 8 s + 3 s + 0.5 s = 19.5 s, with 10.5 s to spare.

use std::time::Duration;

use serde::Deserialize;

use crate::base::json::{LenientStr, from_json_text};
use crate::base::seams::scaled;

/// How often a granted hold re-reads its decision record (ms, before jitter); scaled by `NOMO_HOLD_POLL_MS`.
pub const POLL_INTERVAL_MS: f64 = 3000.0;
/// The widest jitter added to each interval, so concurrent holds do not poll in lockstep.
pub const POLL_JITTER_MAX_MS: f64 = 500.0;
/// The steady-state GET budget's FLOOR: what a healthy network keeps forever.
pub const POLL_TIMEOUT: Duration = Duration::from_millis(2000);
/// The adaptive budget's CEILING, bounded by the worker's 30 s staleness (see the module notes).
pub const POLL_TIMEOUT_CEILING: Duration = Duration::from_millis(8000);
/// Budget ≈ this × the median round trip this very process measured.
pub const POLL_BUDGET_LATENCY_FACTOR: u64 = 3;
/// The observation window: five samples (an odd count, so the median is a real sample).
pub const POLL_LATENCY_SAMPLES: usize = 5;
/// The first GET a process makes on the route (the did-it-land probe, seq 0, and a fresh hold's seq 1)
/// pays the proxy/tunnel handshake with nothing yet measured (field report 2026-08-03).
pub const POLL_FIRST_CONTACT_TIMEOUT: Duration = Duration::from_millis(4000);
/// The decision POST's ceiling: the one fetch the agent's dialog waits behind before it is held or
/// released (NOM-45: 6 s buys a slow tunnel's handshake; a black-holed network
/// costs at most 6 s + two 4 s probes, NOM-287).
pub const POST_FIRST_CONTACT_TIMEOUT: Duration = Duration::from_millis(6000);
/// After a POST timeout, the did-it-land probe is asked this many times while it gets no response at all
/// (NOM-287: on a slow link the first probe times out too, though the card landed): ~8 s of probing.
pub const LAND_CHECK_ATTEMPTS: u8 = 2;
/// One retry of the decision POST, and only after a FAST transport failure.
pub const POST_MAX_ATTEMPTS: u8 = 2;
/// The pause before that retry (ms); scaled by `NOMO_HOLD_POLL_MS`.
pub const POST_RETRY_PAUSE_MS: f64 = 1000.0;
/// A fresh session's first `hold:false` is re-asked once after this wait (ms; scaled): the phone may not
/// have added the session to its island yet.
pub const HOLD_RETRY_DELAY_MS: f64 = 4000.0;
/// Only a session this young (or with no record yet) can still be mid-add on the phone.
pub const FRESH_SESSION_MS: i64 = 60_000;
/// Consecutive polls without a usable 2xx before the hold fails open (~5 min): a tolerance, not a
/// tripwire. A plain `{status:"pending"}` resets it.
pub const MAX_CONSECUTIVE_MISSES: u32 = 100;
/// Consecutive definitive statuses (401/403/404/410) before the hold lets go (~3 s instead of ~5 min).
pub const MAX_DEFINITIVE_POLL_FAILURES: u32 = 2;
/// How many times the SAME terminal `answered` record with an unknown verb is read before letting go
/// (a re-answer 409s, so the same blob would be served for the record's whole 24 h TTL).
pub const MAX_UNKNOWN_ANSWER_READS: u32 = 3;
/// Withdrawing a card (`POST /v1/cc/decision/resolve`) is best-effort with this cap.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_millis(3000);

/// A poll status that is DEFINITIVE: this pairing cannot read this record at all.
pub fn is_definitive(status: u16) -> bool {
    matches!(status, 401 | 403 | 404 | 410)
}

/// The hold's waits under `NOMO_HOLD_POLL_MS` (timeouts are never scaled).
#[derive(Debug, Clone, Copy)]
pub struct HoldWaits {
    pub interval: Duration,
    pub jitter_max_ms: u64,
    pub post_retry_pause: Duration,
    pub hold_retry_delay: Duration,
}

fn ms(value: f64) -> Duration {
    // `scaled` returns a whole, positive number of milliseconds well inside u64.
    Duration::from_millis(js_ms(value))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "`scaled` yields a whole number of milliseconds >= 1 and <= 4000 × the seam factor"
)]
fn js_ms(value: f64) -> u64 {
    value.max(0.0) as u64
}

impl HoldWaits {
    pub fn from_scale(hold_scale: f64) -> Self {
        Self {
            interval: ms(scaled(POLL_INTERVAL_MS, hold_scale)),
            jitter_max_ms: js_ms(scaled(POLL_JITTER_MAX_MS, hold_scale)),
            post_retry_pause: ms(scaled(POST_RETRY_PAUSE_MS, hold_scale)),
            hold_retry_delay: ms(scaled(HOLD_RETRY_DELAY_MS, hold_scale)),
        }
    }

    /// `floor(Math.random() * POLL_JITTER_MAX_MS)`.
    pub fn jitter(&self) -> Duration {
        if self.jitter_max_ms == 0 {
            return Duration::ZERO;
        }
        let random = crate::crypto::random_bytes::<8>().map_or(0, u64::from_le_bytes);
        Duration::from_millis(random % self.jitter_max_ms)
    }
}

/// `createPollBudget`: what this process's polls actually cost, and the per-GET budget from it:
/// `clamp(floor(seq), 3 × median(last 5 completed round trips), 8 s)`. A median of a bounded window is
/// unmoved by one slow sample and turns over within one window when the slowness is real; an even window
/// takes the UPPER middle (the safe direction).
#[derive(Debug, Default)]
pub struct PollBudget {
    window: std::collections::VecDeque<u64>,
}

impl PollBudget {
    /// The budget for the GET about to start at `seq` (0 = the did-it-land probe, 1 = a fresh hold's
    /// first GET, 2+ = steady state).
    pub fn next(&self, seq: u32) -> Duration {
        let floor = if seq <= 1 {
            POLL_FIRST_CONTACT_TIMEOUT
        } else {
            POLL_TIMEOUT
        };
        let mut sorted: Vec<u64> = self.window.iter().copied().collect();
        if sorted.is_empty() {
            return floor;
        }
        sorted.sort_unstable();
        let typical = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        Duration::from_millis(typical.saturating_mul(POLL_BUDGET_LATENCY_FACTOR))
            .clamp(floor, POLL_TIMEOUT_CEILING.max(floor))
    }

    /// Record ONE completed round trip (a response arrived, ok or not). A throw is never fed: a timeout is
    /// a censored observation and a refusal measures nothing. A negative reading (a clock step) is not a
    /// measurement either.
    pub fn observe(&mut self, round_trip_ms: i64) {
        let Ok(ms) = u64::try_from(round_trip_ms) else {
            return;
        };
        self.window.push_back(ms);
        if self.window.len() > POLL_LATENCY_SAMPLES {
            self.window.pop_front();
        }
    }
}

/// A 2xx decision reply, read the way TypeScript reads `await res.json()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollReply {
    /// A truthy JSON value: an object's `status` and `answerBlob` when they are strings (`data.status`).
    Data {
        status: Option<String>,
        answer_blob: Option<String>,
    },
    /// `null`, `false`, `0` or `""`: no data (`if (data)` is false), a miss like a non-2xx.
    Falsy,
}

impl PollReply {
    /// The record's status when it is a string.
    pub fn status(&self) -> Option<&str> {
        match self {
            PollReply::Data { status, .. } => status.as_deref(),
            PollReply::Falsy => None,
        }
    }
}

#[derive(Deserialize)]
struct ReplyFields<'a> {
    #[serde(borrow, default)]
    status: LenientStr<'a>,
    #[serde(rename = "answerBlob", borrow, default)]
    answer_blob: LenientStr<'a>,
}

/// Parse a 2xx body. `None` = not JSON at all (`res.json()` throws: a transport-class miss, status 0).
pub fn parse_poll_reply(body: &str) -> Option<PollReply> {
    let mut scratch = None;
    let value: serde_json::Value = from_json_text(body, &mut scratch)?;
    let truthy = match &value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    };
    if !truthy {
        return Some(PollReply::Falsy);
    }
    let mut scratch = None;
    let fields = value
        .is_object()
        .then(|| from_json_text::<ReplyFields<'_>>(body, &mut scratch))
        .flatten();
    Some(PollReply::Data {
        status: fields
            .as_ref()
            .and_then(|f| f.status.get().map(str::to_owned)),
        answer_blob: fields.and_then(|f| f.answer_blob.get().map(str::to_owned)),
    })
}

/// A 2xx decision-POST body's verdict: `{hold: true}` is a hold; an unreadable body is not a hold
/// (a captive portal answering 200 must not be retried behind another ceiling).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PostReply {
    pub hold: bool,
    pub reason: Option<String>,
}

#[derive(Deserialize)]
struct PostFields<'a> {
    #[serde(default)]
    hold: crate::base::json::LenientTrue,
    #[serde(borrow, default)]
    reason: LenientStr<'a>,
}

pub fn parse_post_reply(body: &str) -> PostReply {
    let mut scratch = None;
    crate::base::json::from_object_text::<PostFields<'_>>(body, &mut scratch).map_or_else(
        PostReply::default,
        |f| PostReply {
            hold: f.hold.0,
            reason: f.reason.get().map(str::to_owned),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_floors_median_and_cap() {
        let mut b = PollBudget::default();
        assert_eq!(b.next(0), POLL_FIRST_CONTACT_TIMEOUT);
        assert_eq!(b.next(2), POLL_TIMEOUT);
        b.observe(3300);
        assert_eq!(b.next(2), POLL_TIMEOUT_CEILING); // 3 × 3.3 s capped at 8 s
        let mut b = PollBudget::default();
        for ms in [100, 100, 900] {
            b.observe(ms);
        }
        assert_eq!(b.next(1), POLL_FIRST_CONTACT_TIMEOUT); // 3 × 100 under the 4 s floor
        b.observe(900);
        assert_eq!(b.next(2), Duration::from_millis(2700)); // upper middle of [100,100,900,900]
        b.observe(-5);
        for ms in [1000, 1000, 1000, 1000, 1000] {
            b.observe(ms);
        }
        assert_eq!(
            b.next(5),
            Duration::from_millis(3000),
            "the window keeps the last five"
        );
    }

    #[test]
    fn a_post_timeout_waits_at_most_14_s_before_the_dialog() {
        // NOM-287: the 6 s POST, then up to two 4 s did-it-land probes.
        let worst = POST_FIRST_CONTACT_TIMEOUT
            + POLL_FIRST_CONTACT_TIMEOUT * u32::from(LAND_CHECK_ATTEMPTS);
        assert_eq!(worst, Duration::from_secs(14));
    }

    #[test]
    fn replies_read_like_res_json() {
        assert_eq!(parse_poll_reply("not json"), None);
        assert_eq!(parse_poll_reply("null"), Some(PollReply::Falsy));
        assert_eq!(parse_poll_reply("0"), Some(PollReply::Falsy));
        assert_eq!(
            parse_poll_reply(r#"{"status":"answered","answerBlob":"b"}"#),
            Some(PollReply::Data {
                status: Some("answered".into()),
                answer_blob: Some("b".into())
            })
        );
        assert_eq!(
            parse_poll_reply("[1]"),
            Some(PollReply::Data {
                status: None,
                answer_blob: None
            })
        );
        assert_eq!(
            parse_post_reply(r#"{"hold":true}"#),
            PostReply {
                hold: true,
                reason: None
            }
        );
        assert_eq!(
            parse_post_reply(r#"{"hold":"yes","reason":"toggle-off"}"#),
            PostReply {
                hold: false,
                reason: Some("toggle-off".into())
            }
        );
        assert_eq!(parse_post_reply("<html>"), PostReply::default());
    }

    #[test]
    fn waits_scale_with_the_seam() {
        let w = HoldWaits::from_scale(100.0 / 3000.0);
        assert_eq!(w.interval, Duration::from_millis(100));
        assert_eq!(w.hold_retry_delay, Duration::from_millis(133));
        assert_eq!(w.jitter_max_ms, 17);
        let p = HoldWaits::from_scale(1.0);
        assert_eq!(
            (p.interval, p.jitter_max_ms),
            (Duration::from_millis(3000), 500)
        );
    }

    /// `spec/vectors/ledger-poll-budget.json`: ops on one fresh `createPollBudget`, and what each `next`
    /// returned. A non-finite observation (`"NaN"`, `"Infinity"`) cannot be built in Rust (`observe` takes
    /// the measured milliseconds as an integer, so the type rules it out); those ops are skipped, and the
    /// rows still check that the `next` values after them are TypeScript's.
    #[test]
    fn ledger_poll_budget_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-poll-budget.json") {
            let name = str_at(&r, "/name");
            let mut b = PollBudget::default();
            let mut got = Vec::new();
            for op in r["input"]["ops"].as_array().unwrap() {
                if let Some(seq) = op.get("next") {
                    let seq = u32::try_from(seq.as_u64().unwrap()).unwrap();
                    got.push(u64::try_from(b.next(seq).as_millis()).unwrap());
                } else if let Some(ms) = op["observe"].as_i64() {
                    b.observe(ms);
                } else {
                    assert!(op["observe"].is_string(), "{name}: {op}");
                }
            }
            assert_eq!(serde_json::json!(got), r["expected"], "{name}");
        }
    }
}
