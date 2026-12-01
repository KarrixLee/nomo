//! The helper's own `POST /v1/cc/event` (`cc-watchdog.ts` `postEvent`, `watchdogEventHeaders`,
//! `postOutcomeForStatus`). Every net, the heartbeat, discovery and the reap send through here.
//!
//! The ONE poster that sends `x-cc-role: watchdog`: the worker attaches queued phone commands only to such
//! requests and consumes them as it answers, so it must be the one caller that reads the response body. A
//! hook frame relayed by the courier is NOT this (it keeps the hook's headers and version).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::base::clock::UnixMillis;
use crate::base::json::{JsonObject, LenientStr, from_object_text, set_key, to_js_json};
use crate::base::tier;
use crate::base::version::PluginVersion;
use crate::session::SessionId;
use crate::session::record::Record;
use crate::wire::relay::{self, Auth, RelayError, Role};

use super::envelope;
use super::nets::retire::RETIRE_AFTER_MS;
use super::run::Cycle;

/// The default budget for every watchdog POST (`POST_TIMEOUT_MS`): the same 2 s the hooks use, because the
/// sweep awaits its POSTs one after another.
pub const POST_TIMEOUT: Duration = Duration::from_millis(2000);

/// The long budget of the debt nets and the staleness beat (`PENDING_DONE_POST_TIMEOUT_MS`).
pub const SLOW_POST_TIMEOUT: Duration = Duration::from_millis(5000);

/// `PostOutcome`: 2xx delivered; 404/410 revoked (one gone strike, gated in `run`); anything else, a
/// thrown request included, failed (transient: never a reason to delete a healthy config).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostOutcome {
    Delivered,
    Revoked,
    Failed,
}

impl PostOutcome {
    /// `postOutcomeForStatus`.
    pub const fn for_status(status: u16) -> Self {
        match status {
            200..=299 => PostOutcome::Delivered,
            404 | 410 => PostOutcome::Revoked,
            _ => PostOutcome::Failed,
        }
    }

    /// The trace literal.
    pub const fn as_str(self) -> &'static str {
        match self {
            PostOutcome::Delivered => "delivered",
            PostOutcome::Revoked => "revoked",
            PostOutcome::Failed => "failed",
        }
    }
}

/// Why a thrown request failed, in the trace's vocabulary (`detail.error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostError {
    Timeout,
    Network,
}

impl PostError {
    pub const fn as_str(self) -> &'static str {
        match self {
            PostError::Timeout => "timeout",
            PostError::Network => "network",
        }
    }
}

/// `PostDetail`: status code, error class and elapsed time ONLY (never a header, body or blob), plus whether
/// a 2xx said the worker dropped the frame as a watchdog restatement. All absent for a free-mode
/// short-circuit (no request was made).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PostDetail {
    pub status: Option<u16>,
    pub error: Option<PostError>,
    pub ms: Option<i64>,
    /// The 2xx body was `{dropped:"watchdog-restatement"}` (D78): the worker has NO row for the session, so
    /// it threw away this watchdog `op:"done"` rather than create one from bookkeeping.
    pub restated: bool,
}

/// The worker's `dropped` reason for a watchdog `op:"done"` on a session it has no row for (`cc.ts`
/// `driveCCEnvelopeCore`, "NO RESURRECTION FROM BOOKKEEPING").
pub const RESTATEMENT_DROP: &str = "watchdog-restatement";

/// Does a 2xx body say the frame was dropped as a watchdog restatement? The relay's reply is a stranger's
/// input: anything but a JSON object whose `dropped` is exactly that string is "no".
fn restatement_dropped(body: &str) -> bool {
    #[derive(Deserialize)]
    struct Body<'a> {
        #[serde(borrow, default)]
        dropped: LenientStr<'a>,
    }
    let mut scratch = None;
    from_object_text::<Body<'_>>(body, &mut scratch)
        .is_some_and(|b| b.dropped.get() == Some(RESTATEMENT_DROP))
}

/// `postEvent(config, body, {timeoutMs, detail})`. `envelope` is the clear v2 envelope in its built key
/// order; a LAN host hint, when the publisher hands one out, is appended as its LAST key. Never fails:
/// every error is an outcome.
///
/// - A fresh free-mode marker: no request at all, and the outcome is `Delivered` (nothing is owed to a
///   relay that refuses session events, so the caller's bookkeeping proceeds).
/// - A 2xx clears free mode; a not-Pro 403 marks it. A 2xx body may carry `commands` (phone → Mac); they
///   are buffered for the drain, never executed on the POST path.
pub async fn post_event(
    cx: &mut Cycle<'_>,
    mut envelope: JsonObject,
    timeout: Duration,
) -> (PostOutcome, PostDetail) {
    if tier::is_free_mode(&cx.env.paths, cx.env.now()) {
        return (PostOutcome::Delivered, PostDetail::default());
    }
    let started = Instant::now();
    // LAN-gated: no hint while any free-mode marker exists, even an expired one that lets this POST out.
    let lan_config = lan_keyed(cx).then_some(cx.config);
    let hint = cx.services.take_lan_hint(lan_config);
    let had_hint = hint.is_some();
    if let Some(hint) = hint {
        set_key(&mut envelope, "lanHint", hint.into());
    }
    let Ok(body) = to_js_json(&envelope) else {
        if had_hint {
            cx.services.settle_lan_hint(false);
        }
        return (PostOutcome::Failed, PostDetail::default());
    };
    let auth = Auth {
        pairing_id: &cx.config.pairing_id,
        pc_secret: &cx.config.pc_secret,
    };
    let mut request = relay::event_request(
        &cx.config.url,
        auth,
        &PluginVersion::current(),
        tier::local_approvals(&cx.env.paths),
        Role::Watchdog,
        body,
    );
    request.timeout = timeout;
    let response = cx.env.relay.send(&request).await;
    let mut detail = PostDetail {
        ms: i64::try_from(started.elapsed().as_millis()).ok(),
        ..PostDetail::default()
    };
    match response {
        Ok(response) => {
            detail.status = Some(response.status);
            let outcome = PostOutcome::for_status(response.status);
            let signal =
                tier::tier_signal(response.status, || Some(response.body_text().into_owned()));
            tier::apply_tier(&cx.env.paths, signal, cx.env.now());
            if had_hint {
                cx.services
                    .settle_lan_hint(outcome == PostOutcome::Delivered);
            }
            if outcome == PostOutcome::Delivered {
                let body = response.body_text();
                detail.restated = restatement_dropped(&body);
                cx.state
                    .commands
                    .buffer(super::commands::extract_commands(&body));
            }
            (outcome, detail)
        }
        Err(error) => {
            detail.error = Some(match error {
                RelayError::Timeout => PostError::Timeout,
                _ => PostError::Network,
            });
            if had_hint {
                cx.services.settle_lan_hint(false);
            }
            (PostOutcome::Failed, detail)
        }
    }
}

/// The `reintroduce` line: `{event, sessionId, outcome, delivered, status?, error?, ms?}`, the last POST of
/// the start-then-done pair.
#[derive(Debug, Serialize)]
struct ReintroduceTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    outcome: &'static str,
    delivered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
}

/// `postWatchdogDone`: EVERY net's watchdog `op:"done"` goes through here (the undelivered-done net, the
/// idle reap and with it the Antigravity settle tick, the interrupt net), so all of them share one rule
/// (D78).
///
/// The worker drops a watchdog done for a session it has NO row for (`{dropped:"watchdog-restatement"}`:
/// no resurrection from bookkeeping). The row is missing when the session's start never reached it (the
/// start failed, and the done record wiped its `updatePending` debt; an Antigravity turn is often just a
/// start and a done) or when it was dismissed or evicted before this turn. Every done a net sends reports
/// something that really happened on this computer, so it is not left there: the session is introduced
/// the way the hook would have, all `x-cc-role: watchdog`. First an `op:"start"` with a fresh working blob
/// (a watchdog start for an unknown id is discovery, which the worker accepts), then the SAME done again
/// with a `ts` strictly above the start's. That done is a working → done transition, the frame a Claude
/// done re-send is, so the phone's "Task finished" behaves the same. Each net's owner checks (D38, D77)
/// ran before it built the done; nothing here sends unless the net already decided to.
///
/// Returns the LAST POST's outcome and detail (the start's when it did not land); the caller settles or
/// retries on it exactly as for a plain send.
pub async fn post_done(
    cx: &mut Cycle<'_>,
    id: &SessionId,
    record: &Record,
    done: JsonObject,
    timeout: Duration,
) -> (PostOutcome, PostDetail) {
    // Ownership splits on purpose: one copy goes out now, the other is the re-send if the worker has no
    // row. A done is a rare frame (never a hook's hot path).
    let resend = done.clone();
    let (outcome, detail) = post_event(cx, done, timeout).await;
    if outcome != PostOutcome::Delivered || !detail.restated {
        return (outcome, detail);
    }
    // NOM-256: a turn past the retire horizon is not re-introduced. Its done would settle a record the next
    // sweep retires (the record's `ts`, the retention clock, is that old), so the new row would live one
    // sweep: the phone would show it "working" (a start is stamped now) and then lose it to the retire's
    // delete. The relay already dropped the row; the done stays settled here as delivered, and the row gone.
    if past_retire_horizon(record, cx.env.now()) {
        cx.env.trace(&ReintroduceTrace {
            event: "reintroduce",
            session_id: id.as_str(),
            outcome: "expired",
            delivered: false,
            status: None,
            error: None,
            ms: None,
        });
        return (outcome, detail);
    }
    let start_ts = cx.env.now();
    let Some(mut start) = envelope::working(
        id,
        record,
        envelope::record_agent(record),
        start_ts,
        &cx.config.e2e_key,
        None,
        cx.state.codex_bridge_down,
    ) else {
        return (PostOutcome::Failed, PostDetail::default()); // the seal failed: the net retries
    };
    // Same key, same place: the working envelope with only its op changed.
    start.insert("op".to_owned(), "start".into());
    let (mut outcome, mut detail) = post_event(cx, start, timeout).await;
    if outcome == PostOutcome::Delivered {
        // Strictly above the start's ts: a session's ts only ever rises (and a done older than the row it
        // closes would be dropped as stale).
        let ts = UnixMillis(cx.env.now().0.max(start_ts.0 + 1));
        let mut resend = resend;
        resend.insert("ts".to_owned(), ts.0.into());
        (outcome, detail) = post_event(cx, resend, timeout).await;
    }
    cx.env.trace(&ReintroduceTrace {
        event: "reintroduce",
        session_id: id.as_str(),
        outcome: outcome.as_str(),
        delivered: outcome == PostOutcome::Delivered,
        status: detail.status,
        error: detail.error.map(PostError::as_str),
        ms: detail.ms,
    });
    (outcome, detail)
}

/// Is the record's last real event (`ts`, the retention clock the retire keys on) at least
/// [`RETIRE_AFTER_MS`] old? No numeric `ts` → no (such a record is never retired either).
fn past_retire_horizon(record: &Record, now: UnixMillis) -> bool {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let (now, horizon) = (now.0 as f64, RETIRE_AFTER_MS as f64);
    record
        .number_field("ts")
        .is_some_and(|ts| now - ts >= horizon)
}

/// `lanConfigFor(config) !== null` for a paired cycle: the LAN is keyed off while ANY free-mode marker
/// exists (even an expired one that lets event POSTs out), unlike sending's 15-minute freshness.
pub fn lan_keyed(cx: &Cycle<'_>) -> bool {
    !tier::lan_blocked_by_free_mode(&cx.env.paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_by_status() {
        assert_eq!(PostOutcome::for_status(200), PostOutcome::Delivered);
        assert_eq!(PostOutcome::for_status(204), PostOutcome::Delivered);
        assert_eq!(PostOutcome::for_status(404), PostOutcome::Revoked);
        assert_eq!(PostOutcome::for_status(410), PostOutcome::Revoked);
        for s in [301, 400, 401, 403, 409, 429, 500, 503] {
            assert_eq!(PostOutcome::for_status(s), PostOutcome::Failed, "{s}");
        }
    }

    #[test]
    fn the_retire_horizon_is_the_record_ts_age() {
        let now = UnixMillis(10_000_000_000);
        let at = |age: i64| Record::parse(&format!(r#"{{"ts":{}}}"#, now.0 - age)).unwrap();
        assert!(past_retire_horizon(&at(RETIRE_AFTER_MS), now));
        assert!(past_retire_horizon(&at(2 * RETIRE_AFTER_MS), now));
        assert!(!past_retire_horizon(&at(RETIRE_AFTER_MS - 1), now));
        assert!(!past_retire_horizon(
            &Record::parse(r#"{"ts":"old"}"#).unwrap(),
            now
        ));
    }

    #[test]
    fn only_the_exact_restatement_reason_counts() {
        assert!(restatement_dropped(
            r#"{"ok":true,"dropped":"watchdog-restatement"}"#
        ));
        for body in [
            r#"{"ok":true,"pushed":true}"#,
            r#"{"ok":true,"dropped":"stale"}"#,
            r#"{"ok":true,"dropped":["watchdog-restatement"]}"#,
            r#"{"ok":true,"dropped":"watchdog-restatement "}"#,
            r#""watchdog-restatement""#,
            "not json",
            "",
        ] {
            assert!(!restatement_dropped(body), "{body}");
        }
    }
}
