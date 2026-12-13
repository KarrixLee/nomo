//! The `.hold` marker gate and housekeeping (`decisionHoldIsLive`, `pruneStaleDecisionHolds`;
//! `cc-watchdog.ts:2095-2135`, `:3805-3854`).

use std::collections::HashMap;
use std::path::Path;
use std::pin::Pin;
use std::task::Poll;

use serde::Serialize;

use crate::base::clock::UnixMillis;
use crate::base::config::Config;
use crate::base::json::to_js_json;
use crate::base::procs::{self, Pid};
use crate::base::version::PluginVersion;
use crate::hold::poll::RESOLVE_TIMEOUT;
use crate::hook::guards::HOLD_MAX_AGE_MS;
use crate::outbox::courier::ResolveState;
use crate::session::SessionId;
use crate::session::marker::{
    DECISION_HOLD_SUFFIX, HoldMarker, clear_decision_hold, parse_hold, read_decision_hold_text,
};
use crate::wire::relay::{Auth, RelayError, decision_resolve_request};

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

/// `{requestId}`, the resolve body (the courier's resolve frames send it too).
#[derive(Debug, Serialize)]
pub struct ResolveBody<'a> {
    #[serde(rename = "requestId")]
    pub request_id: &'a str,
}

/// `{event:"hold-resolve", requestId, status | error}`: one dead holder's card resolve, as it went.
#[derive(Debug, Serialize)]
struct HoldResolveTrace<'a> {
    event: &'static str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

/// How many sweeps try a dead holder's card resolve before its marker goes anyway: the sweep right after
/// the holder died, then two more (~15 s at the 5 s cadence), inside the worker's own 30 s poll-liveness
/// expiry, which is the net after that.
const RESOLVE_TRIES: u8 = 3;

/// The dead holders whose card resolve has failed so far, by requestId, with the sweeps that tried it.
/// BOUND: every pass rebuilds it from the markers it saw that are still owed a resolve, so an entry lives
/// at most [`RESOLVE_TRIES`] sweeps and never outlives its marker.
#[derive(Debug, Default)]
pub struct ResolveRetries(HashMap<String, u8>);

impl ResolveRetries {
    /// One more failed try of `request_id`'s resolve, kept in `next` while it may still be retried. True
    /// when the marker must stay for the next sweep.
    fn retry(&self, request_id: &str, next: &mut HashMap<String, u8>) -> bool {
        let tries = self.0.get(request_id).map_or(1, |t| t.saturating_add(1));
        if tries >= RESOLVE_TRIES {
            return false;
        }
        next.insert(request_id.to_owned(), tries);
        true
    }
}

/// A marker whose holder is gone (or never named), as this sweep read it.
struct Dead<'a> {
    id: &'a SessionId,
    name: &'a str,
    hold: Option<HoldMarker<'a>>,
    holder: Option<Pid>,
}

/// What became of a dead holder's card this sweep.
enum Card {
    /// The courier is resolving it: the marker waits.
    Wait,
    /// Resolved for good (true), or the resolve failed (false).
    Resolved(bool),
}

/// Every future run to its end at once, the outputs in order (`futures::join_all`; that crate is not a
/// dependency, and these few futures borrow the sweep's markers, so they cannot be spawned).
async fn join_all<F: Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut pending: Vec<Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    let mut done: Vec<Option<F::Output>> = std::iter::repeat_with(|| None)
        .take(pending.len())
        .collect();
    std::future::poll_fn(|cx| {
        let mut all = true;
        for (future, out) in pending.iter_mut().zip(done.iter_mut()) {
            if out.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *out = Some(value),
                    Poll::Pending => all = false,
                }
            }
        }
        if all { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
    done.into_iter().flatten().collect()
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
/// terminal SIGTERMs it; Claude Code on Windows ends it on a terminal No while its own withdraw is still in
/// flight) nobody will ever read an answer, so a paired sweep retires the phone's card now instead of
/// leaving live Allow/Deny up until the worker's 30 s poll-liveness sweep. THE MARKER IS THE HAND-OFF: a
/// hold keeps it until its own withdraw is done, so a hook killed at any point before that leaves this
/// sweep its requestId. The resolves are AWAITED (all at once) and traced, and the marker goes only once the worker has
/// answered it: a resolve that fails (the old fire-and-forget lost one on the Windows PC, 2.5.8 test, Dec
/// 2026, and the phone kept a live card the user then tapped) keeps the marker for the next sweeps ([`RESOLVE_TRIES`]).
/// A resolve on an already-answered or unknown record is a worker no-op.
///
/// THE COURIER FIRST (`courier`, [`crate::outbox::courier::Courier::resolve_state`]): a hook killed right
/// after a terminal answer left both its marker and a resolve frame. While the courier is sending that
/// frame the marker waits for the next sweep (two resolves at once can both find the record pending and
/// push the phone twice); once the worker answered it, the marker goes without a POST.
pub async fn prune_stale_holds(
    env: &HelperEnv,
    config: Option<&Config>,
    courier: &dyn Fn(&str) -> ResolveState,
    retries: &mut ResolveRetries,
    dir: &Path,
    names: &[String],
) -> usize {
    // Every marker read first, so the dead holders' resolves can run at once: a worker that never answers
    // costs the sweep one resolve cap (3 s), not one per killed hook.
    let texts: Vec<_> = names
        .iter()
        .filter_map(|name| {
            let id = name
                .strip_suffix(DECISION_HOLD_SUFFIX)
                .and_then(SessionId::parse)?;
            let text = read_decision_hold_text(dir, &id);
            Some((id, name, text))
        })
        .collect();
    let mut scratches: Vec<Option<String>> =
        std::iter::repeat_with(|| None).take(texts.len()).collect();
    let dead: Vec<Dead<'_>> = texts
        .iter()
        .zip(scratches.iter_mut())
        .filter_map(|((id, name, text), scratch)| {
            let hold = text.as_deref().and_then(|t| parse_hold(t, scratch));
            let holder = hold
                .as_ref()
                .and_then(|h| h.pid.0)
                .filter(|p| p.is_finite())
                .and_then(Pid::from_f64);
            // Only a marker this sweep has POSITIVELY established nobody owns may go: guessing the other
            // way would delete a card the user is looking at.
            (!holder.is_some_and(procs::alive)).then_some(Dead {
                id,
                name,
                hold,
                holder,
            })
        })
        .collect();
    let resolved = join_all(dead.iter().map(|d| async move {
        let request_id = d.hold.as_ref().and_then(|h| h.request_id.get())?;
        let config = config?;
        let card = match courier(request_id) {
            ResolveState::Sending => Card::Wait,
            ResolveState::Sent => Card::Resolved(true),
            ResolveState::Idle => Card::Resolved(resolve_card(env, config, request_id).await),
        };
        Some((request_id, card))
    }))
    .await;
    let mut removed = 0;
    let mut owed = HashMap::new();
    for (d, resolved) in dead.iter().zip(resolved) {
        match resolved {
            Some((request_id, Card::Wait)) => {
                if let Some(tries) = retries.0.get(request_id) {
                    owed.insert(request_id.to_owned(), *tries);
                }
                continue;
            }
            Some((request_id, Card::Resolved(false))) if retries.retry(request_id, &mut owed) => {
                continue;
            }
            _ => {}
        }
        // The resolve was awaited: a hook of this session may have stamped a NEWER hold meanwhile, so a
        // marker with a holder is compare-and-cleared against that dead holder (NOM-265), never unlinked
        // blind. Best-effort, like every write here: a marker already gone still counts.
        let cleared = if let Some(pid) = d.holder {
            clear_decision_hold(
                dir,
                d.id,
                pid,
                d.hold.as_ref().and_then(|h| h.hold_id.get()),
                || {},
            )
        } else {
            let _ = std::fs::remove_file(dir.join(d.name));
            true
        };
        removed += usize::from(cleared);
    }
    retries.0 = owed;
    if removed > 0 {
        env.trace(&HoldPruneTrace {
            event: "hold-prune",
            removed,
        });
    }
    removed
}

/// `resolveOnRelay(config, requestId)`: `POST /v1/cc/decision/resolve {requestId}`, awaited within the
/// hook's own withdraw cap and traced. True once the worker has answered for good: any reply but a 5xx or
/// a 429 (an unknown or already-terminal record answers too, and a retry would change nothing).
async fn resolve_card(env: &HelperEnv, config: &Config, request_id: &str) -> bool {
    let Ok(body) = to_js_json(&ResolveBody { request_id }) else {
        return true; // a string body always serialises; nothing to retry if it ever did not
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
        RESOLVE_TIMEOUT,
    );
    let (status, error) = match env.relay.send(&request).await {
        Ok(res) => (Some(res.status), None),
        Err(RelayError::Timeout) => (None, Some("timeout")),
        Err(_) => (None, Some("network")),
    };
    env.trace(&HoldResolveTrace {
        event: "hold-resolve",
        request_id,
        status,
        error,
    });
    status.is_some_and(|s| s < 500 && s != 429)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BOUND: a failed resolve is tried on at most [`RESOLVE_TRIES`] sweeps in all, then leaves no entry.
    #[test]
    fn a_failed_resolve_is_retried_a_bounded_number_of_sweeps() {
        let mut retries = ResolveRetries::default();
        let mut sweeps = 0;
        loop {
            sweeps += 1;
            let mut next = HashMap::new();
            let keep = retries.retry("R", &mut next);
            retries.0 = next;
            if !keep {
                break;
            }
            assert!(sweeps < 10, "never gives up");
        }
        assert_eq!(sweeps, usize::from(RESOLVE_TRIES));
        assert!(retries.0.is_empty(), "the given-up marker leaves no entry");
    }

    /// A killed hook's marker whose card the courier is resolving waits (no second resolve at the same
    /// time); one the worker already answered for the courier goes without a POST. The relay is a closed
    /// port: a POST here would fail, keep the marker and write a `hold-resolve` line.
    #[cfg(unix)] // the helper test rig is Unix-only
    #[test]
    fn the_prune_leaves_a_card_the_courier_resolves_to_the_courier() {
        let rig = crate::helper::run::test_rig::Rig::new("prune-courier");
        let dir = rig.sessions();
        let marker = |id: &str, request: &str| {
            std::fs::write(
                dir.join(format!("{id}{DECISION_HOLD_SUFFIX}")),
                format!(r#"{{"blob":"x","at":1,"requestId":"{request}"}}"#),
            )
            .unwrap();
        };
        marker("s1", "SENT");
        marker("s2", "SENDING");
        let names: Vec<String> = ["s1", "s2"]
            .iter()
            .map(|id| format!("{id}{DECISION_HOLD_SUFFIX}"))
            .collect();
        let courier = |request_id: &str| match request_id {
            "SENT" => ResolveState::Sent,
            "SENDING" => ResolveState::Sending,
            _ => ResolveState::Idle,
        };
        let mut retries = ResolveRetries::default();
        let removed = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(prune_stale_holds(
                &rig.env,
                Some(&rig.config),
                &courier,
                &mut retries,
                &dir,
                &names,
            ));
        assert_eq!(removed, 1);
        assert!(
            !dir.join(&names[0]).exists(),
            "answered: cleared without a POST"
        );
        assert!(
            dir.join(&names[1]).exists(),
            "being sent: left for the next sweep"
        );
        assert!(retries.0.is_empty());
        let trace = std::fs::read_to_string(rig.env.paths.session_trace()).unwrap_or_default();
        assert!(!trace.contains("hold-resolve"), "{trace}");
    }

    /// The dead holders' resolves run at once: N slow ones cost one wait, and the outputs keep their order.
    #[test]
    fn join_all_runs_the_resolves_at_once_in_order() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        rt.block_on(async {
            let started = tokio::time::Instant::now();
            let out = join_all((1..=4_u64).map(|n| async move {
                tokio::time::sleep(std::time::Duration::from_millis(1000 - n * 100)).await;
                n
            }))
            .await;
            assert_eq!(out, [1, 2, 3, 4]);
            assert_eq!(started.elapsed(), std::time::Duration::from_millis(900));
        });
    }
}
