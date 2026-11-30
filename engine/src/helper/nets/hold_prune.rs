//! The `.hold` marker gate and housekeeping (`decisionHoldIsLive`, `pruneStaleDecisionHolds`;
//! `cc-watchdog.ts:2095-2135`, `:3805-3854`).

use std::path::Path;

use serde::Serialize;

use crate::base::clock::UnixMillis;
use crate::base::config::Config;
use crate::base::json::to_js_json;
use crate::base::procs::{self, Pid};
use crate::base::version::PluginVersion;
use crate::hook::guards::HOLD_MAX_AGE_MS;
use crate::session::SessionId;
use crate::session::marker::{DECISION_HOLD_SUFFIX, parse_hold, read_decision_hold_text};
use crate::wire::relay::{Auth, decision_resolve_request};

use crate::helper::post::POST_TIMEOUT;
use crate::helper::run::HelperEnv;

/// `stateHoldLive(hold, alive, now)` over the marker on disk (`decisionHoldIsLive`): a non-empty blob, a
/// finite `at` within 600 s, a finite holder pid that is alive. FAILS OPEN (false) on any read problem:
/// failing closed would suppress every corrective on the machine.
pub fn decision_hold_is_live(sessions_dir: &Path, id: &SessionId, now: UnixMillis) -> bool {
    let Some(text) = read_decision_hold_text(sessions_dir, id) else {
        return false;
    };
    let mut scratch = None;
    let Some(hold) = parse_hold(&text, &mut scratch) else {
        return false;
    };
    let Some(at) = hold.at.0.filter(|a| a.is_finite()) else {
        return false;
    };
    if hold.blob.non_empty().is_none() {
        return false;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let age = now.0 as f64 - at;
    if age > HOLD_MAX_AGE_MS {
        return false;
    }
    hold.pid
        .0
        .filter(|p| p.is_finite())
        .and_then(Pid::from_f64)
        .is_some_and(procs::alive)
}

/// `{event:"hold-prune", removed}`.
#[derive(Debug, Serialize)]
struct HoldPruneTrace {
    event: &'static str,
    removed: usize,
}

/// `{requestId}`, the resolve body.
#[derive(Debug, Serialize)]
struct ResolveBody<'a> {
    #[serde(rename = "requestId")]
    request_id: &'a str,
}

/// `pruneStaleDecisionHolds(files, {resolveCard})`: remove every `.hold` marker among `names` (the sweep's
/// one listing) whose holding process is gone. A hook killed before its `finally` could compare-and-clear
/// leaves its marker behind, one file per killed hook, indefinitely. Returns how many were removed.
///
/// CONSERVATIVE BY DESIGN: only a marker NOBODY COULD OWN is removed: unreadable or corrupt (markers are
/// written through an atomic rename, so a parse failure is real corruption), no usable holder pid, or a
/// holder pid that is gone. A marker whose holder is still ALIVE is left alone even past its TTL: every
/// reader already ignores it, and unlinking a file a live hook still expects to compare-and-clear buys
/// nothing.
///
/// NOM-165: when the holder is gone (Codex SIGKILLs the hook when a network approval ends; a closed
/// terminal SIGTERMs it) nobody will ever read an answer, so a paired sweep retires the phone's card now
/// instead of leaving live Allow/Deny up until the worker's 30 s poll-liveness sweep. Fire-and-forget off
/// the sweep path; a resolve on an already-answered record is a worker no-op.
#[expect(
    clippy::unused_async,
    reason = "the sweep's fixed call site awaits it; the marker reads are small local files, read synchronously"
)]
pub async fn prune_stale_holds(
    env: &HelperEnv,
    config: Option<&Config>,
    dir: &Path,
    names: &[String],
    _now: UnixMillis,
) -> usize {
    let mut removed = 0;
    for name in names {
        let Some(id) = name
            .strip_suffix(DECISION_HOLD_SUFFIX)
            .and_then(SessionId::parse)
        else {
            continue;
        };
        let text = read_decision_hold_text(dir, &id);
        let mut scratch = None;
        let hold = text.as_deref().and_then(|t| parse_hold(t, &mut scratch));
        if let Some(pid) = hold
            .as_ref()
            .and_then(|h| h.pid.0)
            .filter(|p| p.is_finite())
        {
            // Only a marker this sweep has POSITIVELY established nobody owns may go: guessing the other
            // way would delete a card the user is looking at.
            if Pid::from_f64(pid).is_some_and(procs::alive) {
                continue;
            }
        }
        if let (Some(config), Some(request_id)) =
            (config, hold.as_ref().and_then(|h| h.request_id.get()))
        {
            resolve_card_detached(env, config, request_id);
        }
        // Best-effort, like every write here: a marker already gone still counts.
        let _ = std::fs::remove_file(dir.join(name));
        removed += 1;
    }
    if removed > 0 {
        env.trace(&HoldPruneTrace {
            event: "hold-prune",
            removed,
        });
    }
    removed
}

/// `resolveOnRelay(config, requestId)`, fire-and-forget: `POST /v1/cc/decision/resolve {requestId}` with
/// the default 2 s budget, every failure swallowed (the worker's poll-liveness sweep expires the card if
/// this cleanup misses). The request is owned by the detached task, which shares the helper's one client.
fn resolve_card_detached(env: &HelperEnv, config: &Config, request_id: &str) {
    let Ok(body) = to_js_json(&ResolveBody { request_id }) else {
        return;
    };
    let auth = Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    };
    let request = decision_resolve_request(
        &config.url,
        auth,
        &PluginVersion::current(),
        body,
        POST_TIMEOUT,
    );
    // Ownership splits on purpose: the detached send outlives this sweep (the client is a shared handle).
    let client = env.relay.clone();
    tokio::task::spawn_local(async move {
        let _ = client.send(&request).await;
    });
}
