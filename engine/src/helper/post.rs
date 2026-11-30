//! The helper's own `POST /v1/cc/event` (`cc-watchdog.ts` `postEvent`, `watchdogEventHeaders`,
//! `postOutcomeForStatus`). Every net, the heartbeat, discovery and the reap send through here.
//!
//! The ONE poster that sends `x-cc-role: watchdog`: the worker attaches queued phone commands only to such
//! requests and consumes them as it answers, so it must be the one caller that reads the response body. A
//! hook frame relayed by the courier is NOT this (it keeps the hook's headers and version).

use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::base::json::{JsonObject, LenientStr, from_object_text, set_key, to_js_json};
use crate::base::tier;
use crate::base::version::PluginVersion;
use crate::wire::relay::{self, Auth, RelayError, Role};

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
