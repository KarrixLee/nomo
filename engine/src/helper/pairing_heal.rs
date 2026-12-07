//! The pending-pairing self-heal and the completion it shares with `pair wait` (`cc-watchdog.ts`
//! `pendingPairingExpired`, `removePendingConfig`, `selfHealPairing`; `shared.ts` `completePendingPairing`,
//! `flushPendingStash`). If `pair wait` never ran (Ctrl-C, closed terminal) but the phone claimed, the
//! long-lived helper completes the pairing: one status poll, completion, one ack, the stash flush.

use std::borrow::Cow;
use std::time::Duration;

use serde::Deserialize;

use crate::base::clock::UnixMillis;
use crate::base::config::{self, ClaimPath, PairingId, PendingConfig, PhoneClaim};
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonObject, LenientStr, from_object_text, parse_object, to_js_json};
use crate::base::paths::StatePaths;
use crate::base::procs::{self, Pid};
use crate::base::tier;
use crate::base::version::PluginVersion;
use crate::crypto::SymmetricKey;
use crate::crypto::blob as sealed;
use crate::session::SessionId;
use crate::session::marker::forget_all_devin_grants;
use crate::wire::relay::{self, Auth, RelayClient, Role};

use super::run::{HelperEnv, PAIRING_TTL_MS};

/// A stash older than this is from an expired turn and is dropped, never posted (`PENDING_STASH_STALE_MS`).
const PENDING_STASH_STALE_MS: f64 = 600_000.0;
/// The stash is one small event.
const STASH_READ_LIMIT: usize = 256 * 1024;
/// `ACK_RETRY_DELAY_MS`.
const ACK_RETRY_DELAY: Duration = Duration::from_millis(1000);

/// `selfHealPairing`'s verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heal {
    /// Completed, or transient (pending / network / an unexpected answer): keep looping.
    Continue,
    /// Rejected or tampered claim: stop, leave the config in place.
    Stop,
    /// The pending record is gone and the config did not complete under us: delete it and stop.
    Cleanup,
}

/// `PairPollResult`: one status poll of a pending pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairPoll {
    /// The request threw (timeout, offline).
    Network,
    /// 404: the worker has no such pairing.
    Gone,
    /// Any other non-2xx.
    Rejected { status: u16 },
    /// `claimed` without the nonce: a concurrent completer already acked it.
    AlreadyCompleted,
    /// Not claimed yet.
    Pending,
    /// The claim cannot be completed with our secrets, or its device name does not open.
    Tampered,
    /// The config is now completed (`deviceName` is the phone's name).
    Completed { device_name: String },
}

/// How `complete_pending_pairing` talks to the worker (the helper: 2 s, one ack; `pair wait`: 10 s, 3).
#[derive(Debug, Clone, Copy)]
pub struct CompleteOpts {
    pub timeout: Duration,
    pub ack_attempts: u32,
    /// `NOMO_SKIP_WATCHDOG=1`: the stash flush's `ensureWatchdog` checks and spawns nothing, as in TypeScript.
    pub skip_helper: bool,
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
///
/// ONLY WHILE `config.json` IS STILL THIS PENDING PAIRING (NOM-265): the caller decided from a copy read
/// earlier (a `pair wait` holds its pending config for up to 10 minutes), and a `pair` run meanwhile in
/// another window revoked that pairing and wrote its own pending config and page. The stale caller's next
/// poll answered 404, and the unconditional delete took the NEWER pairing's config and page with it.
pub fn remove_pending_config(paths: &StatePaths, pairing_id: &PairingId) {
    if !config::load_pending_config(paths).is_some_and(|on_disk| on_disk.pairing_id == *pairing_id)
    {
        return; // completed, gone, or another pairing's now
    }
    fsx::remove_if_present(&paths.config());
    fsx::remove_if_present(&paths.pair_html());
}

/// `selfHealPairing(pending)`: one completion attempt, 2 s budget, one ack.
pub async fn self_heal_pairing(env: &HelperEnv, pending: &PendingConfig) -> Heal {
    let opts = CompleteOpts {
        timeout: relay::PAIR_POLL_TIMEOUT_HELPER,
        ack_attempts: 1,
        skip_helper: env.seams.skip_helper,
    };
    match complete_pending_pairing(&env.relay, &env.paths, pending, opts, env.now()).await {
        // A concurrent completer may have written the completed config under us: then we simply stop.
        Some(PairPoll::Gone | PairPoll::AlreadyCompleted) => {
            if config::load_config(&env.paths).is_some() {
                Heal::Stop
            } else {
                Heal::Cleanup
            }
        }
        Some(PairPoll::Rejected { .. } | PairPoll::Tampered) => Heal::Stop,
        // `None` is TypeScript's thrown error (a non-JSON status body): try again next cycle.
        None | Some(PairPoll::Completed { .. } | PairPoll::Pending | PairPoll::Network) => {
            Heal::Continue
        }
    }
}

/// The `/pair/status` answer, every field lenient.
#[derive(Deserialize)]
struct StatusBody<'a> {
    #[serde(borrow, default)]
    state: LenientStr<'a>,
    #[serde(borrow, default, rename = "phoneNonce")]
    phone_nonce: LenientStr<'a>,
    #[serde(borrow, default, rename = "deviceNameEnc")]
    device_name_enc: LenientStr<'a>,
    #[serde(borrow, default)]
    path: LenientStr<'a>,
    #[serde(borrow, default, rename = "phoneEphPub")]
    phone_eph_pub: LenientStr<'a>,
    #[serde(borrow, default, rename = "phoneKemCt")]
    phone_kem_ct: LenientStr<'a>,
    #[serde(default)]
    suspended: crate::base::json::LenientTrue,
}

/// What a `/pair/status` 2xx body says (the parse half of `completePendingPairing`). A stranger can reach
/// this (the relay's reply), so it is fuzzed (`fuzz_targets/pair_status.rs`).
#[derive(Debug)]
pub enum StatusReply<'a> {
    /// `claimed` without the nonce: a concurrent completer already acked it.
    AlreadyCompleted,
    /// Not claimed yet, or the claim lacks its nonce or device name.
    Pending,
    /// Claimed without the phone's ephemeral key: the ratchet cannot finish (reported as tampered).
    NoPhoneKey,
    Claimed {
        phone_nonce: Cow<'a, str>,
        phone_eph_pub: Cow<'a, str>,
        device_name_enc: Cow<'a, str>,
        path: ClaimPath,
        suspended: bool,
        /// The phone's ML-KEM ciphertext on a hybrid (pairing v4) claim.
        phone_kem_ct: Option<Cow<'a, str>>,
    },
}

/// Parse a `/pair/status` body. `None` when it is not a JSON object (TypeScript's `res.json()` /
/// property read throws there; the self-heal retries next cycle).
pub fn read_status_reply<'a>(
    text: &'a str,
    scratch: &'a mut Option<String>,
) -> Option<StatusReply<'a>> {
    let body: StatusBody<'a> = from_object_text(text, scratch)?;
    let claimed = body.state.get() == Some("claimed");
    let has_nonce = body.phone_nonce.get().is_some();
    let (Some(nonce), Some(name_enc)) = (body.phone_nonce.0, body.device_name_enc.0) else {
        return Some(if claimed && !has_nonce {
            StatusReply::AlreadyCompleted
        } else {
            StatusReply::Pending
        });
    };
    if !claimed {
        return Some(StatusReply::Pending);
    }
    let Some(phone_eph_pub) = body.phone_eph_pub.0 else {
        return Some(StatusReply::NoPhoneKey);
    };
    Some(StatusReply::Claimed {
        phone_nonce: nonce,
        phone_eph_pub,
        device_name_enc: name_enc,
        path: ClaimPath::from_wire(body.path.get()),
        suspended: body.suspended.0,
        phone_kem_ct: body.phone_kem_ct.0,
    })
}

/// `completePendingPairing(pending, configPath, opts)`: one status poll; when the phone has claimed,
/// derive K0 → K1, open the device name (the tamper gate), set the new pairing's tier marker, clear the gone
/// strikes, write the completed config (0600, atomic), forget the old pairing's Devin grants, ack, flush the
/// pending stash and delete the pairing page. `None` = the answer was not JSON (TypeScript throws there).
pub async fn complete_pending_pairing(
    client: &RelayClient,
    paths: &StatePaths,
    pending: &PendingConfig,
    opts: CompleteOpts,
    now: UnixMillis,
) -> Option<PairPoll> {
    let auth = Auth {
        pairing_id: &pending.pairing_id,
        pc_secret: &pending.pc_secret,
    };
    let Ok(response) = client
        .send(&relay::pair_status_request(
            &pending.url,
            auth,
            opts.timeout,
        ))
        .await
    else {
        return Some(PairPoll::Network);
    };
    if response.status == 404 {
        return Some(PairPoll::Gone);
    }
    if !(200..300).contains(&response.status) {
        return Some(PairPoll::Rejected {
            status: response.status,
        });
    }
    let text = response.body_text();
    let mut scratch = None;
    let (phone_nonce, phone_eph_pub, device_name_enc, path, suspended, phone_kem_ct) =
        match read_status_reply(&text, &mut scratch)? {
            StatusReply::AlreadyCompleted => return Some(PairPoll::AlreadyCompleted),
            StatusReply::Pending => return Some(PairPoll::Pending),
            StatusReply::NoPhoneKey => return Some(PairPoll::Tampered),
            StatusReply::Claimed {
                phone_nonce,
                phone_eph_pub,
                device_name_enc,
                path,
                suspended,
                phone_kem_ct,
            } => (
                phone_nonce,
                phone_eph_pub,
                device_name_enc,
                path,
                suspended,
                phone_kem_ct,
            ),
        };
    let claim = PhoneClaim {
        phone_nonce: &phone_nonce,
        phone_eph_pub: &phone_eph_pub,
        device_name_enc: &device_name_enc,
        path,
        phone_kem_ct: phone_kem_ct.as_deref(),
    };
    let Ok(completion) = config::complete_claim(pending, &claim) else {
        return Some(PairPoll::Tampered);
    };
    // The new pairing's tier, set BEFORE its config exists so no hook runs it on the previous pairing's
    // marker: a free claim is free from the first hook; anything else clears it (fail open).
    if suspended {
        tier::mark_free_mode(paths, now);
    } else {
        tier::clear_free_mode(paths);
    }
    tier::reset_gone_strikes(paths);
    if config::write_completed_config(
        &paths.config(),
        &pending.url,
        &pending.pairing_id,
        &pending.pc_secret,
        &completion.e2e_key,
        pending.machine_name.as_deref(),
    )
    .is_err()
    {
        // TypeScript's write throws out of the completion (the self-heal catches it: retry next cycle).
        return None;
    }
    // A new pairing starts with no Devin "Always allow" grants (they belong to the pairing that approved
    // them); only after the new config is saved.
    forget_all_devin_grants(&paths.sessions_dir());
    // Ack so the worker drops the nonce and the name blob. Retried only on a throw.
    for attempt in 0..opts.ack_attempts {
        let ack =
            relay::pair_ack_request(&pending.url, auth, &PluginVersion::current(), opts.timeout);
        if client.send(&ack).await.is_ok() {
            break;
        }
        if attempt + 1 < opts.ack_attempts {
            tokio::time::sleep(ACK_RETRY_DELAY).await;
        }
    }
    flush_pending_stash(client, paths, pending, &completion.e2e_key, opts, now).await;
    fsx::remove_if_present(&paths.pair_html());
    Some(PairPoll::Completed {
        device_name: completion.device_name,
    })
}

/// `flushPendingStash`: seal the stashed plaintext under the new key and POST it, so the phone sees the
/// session that ran the pairing at once; then track it (a record like the hook's) so a later terminal close
/// reaps it. Dropped silently when stale (10 min) or when its agent process is gone. One-shot: the stash is
/// deleted whatever happens.
async fn flush_pending_stash(
    client: &RelayClient,
    paths: &StatePaths,
    pending: &PendingConfig,
    key: &SymmetricKey,
    opts: CompleteOpts,
    now: UnixMillis,
) {
    let stash_path = paths.pending_stash();
    let Ok(text) = fsx::read_limited(&stash_path, STASH_READ_LIMIT) else {
        return; // no stash: the pairing ran outside a session (or was already flushed)
    };
    flush_stash_text(client, paths, pending, key, opts, now, &text).await;
    fsx::remove_if_present(&stash_path);
}

async fn flush_stash_text(
    client: &RelayClient,
    paths: &StatePaths,
    pending: &PendingConfig,
    key: &SymmetricKey,
    opts: CompleteOpts,
    now: UnixMillis,
    text: &str,
) {
    let Some(stash) = parse_object(text) else {
        return;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact integer range"
    )]
    let fresh = stash
        .get("stashedAt")
        .and_then(serde_json::Value::as_f64)
        .is_some_and(|at| (now.0 as f64) - at < PENDING_STASH_STALE_MS);
    if !fresh {
        return;
    }
    // Liveness gate: a stash whose session died while pairing was pending would resurrect a ghost row.
    let pid = stash.get("pid").and_then(serde_json::Value::as_f64);
    if pid.is_some_and(|p| !Pid::from_f64(p).is_some_and(procs::alive)) {
        return;
    }
    let Some(serde_json::Value::Object(blob_plain)) = stash.get("blob") else {
        return;
    };
    let Some(session_id) = stash
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .and_then(SessionId::parse)
    else {
        return;
    };
    let Ok(plain_text) = to_js_json(blob_plain) else {
        return;
    };
    let Ok(blob) = sealed::seal(key, plain_text.as_bytes()) else {
        return;
    };
    let op = stash.get("op").cloned().unwrap_or(serde_json::Value::Null);
    let prio = stash
        .get("prio")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut envelope = JsonObject::new();
    envelope.insert("v".to_owned(), 2.into());
    envelope.insert("sessionId".to_owned(), session_id.as_str().into());
    envelope.insert("op".to_owned(), op.clone());
    envelope.insert("prio".to_owned(), prio.clone());
    envelope.insert("ts".to_owned(), now.0.into());
    envelope.insert("blob".to_owned(), blob.as_str().into());
    // A free pairing sends no session events: the session is still tracked below, just not posted.
    if !tier::is_free_mode(paths, now)
        && let Ok(body) = to_js_json(&envelope)
    {
        let auth = Auth {
            pairing_id: &pending.pairing_id,
            pc_secret: &pending.pc_secret,
        };
        for attempt in 0..opts.ack_attempts {
            let mut request = relay::event_request(
                &pending.url,
                auth,
                &PluginVersion::current(),
                tier::local_approvals(paths),
                Role::Hook,
                body.clone(),
            );
            request.timeout = opts.timeout;
            if let Ok(response) = client.send(&request).await {
                let signal =
                    tier::tier_signal(response.status, || Some(response.body_text().into_owned()));
                tier::apply_tier(paths, signal, now);
                if (200..300).contains(&response.status) || tier::is_free_mode(paths, now) {
                    break;
                }
            }
            if attempt + 1 < opts.ack_attempts {
                tokio::time::sleep(ACK_RETRY_DELAY).await;
            }
        }
    }
    // Track the flushed (alive) session the way the hook would have, so a later terminal close reaps it.
    if let Some(pid) = pid {
        let record = flushed_record(
            pid,
            &stash,
            blob_plain,
            &blob,
            op,
            prio,
            &pending.pairing_id,
        );
        if let Ok(text) = to_js_json(&record)
            && fsx::atomic_write(
                &crate::session::record::record_path(&paths.sessions_dir(), &session_id),
                text.as_bytes(),
                Some(MODE_OWNER_ONLY),
            )
            .is_ok()
        {
            super::ownership::ensure_helper(&paths.watchdog_pid(), opts.skip_helper);
        }
    }
}

/// The record `flushPendingStash` writes: `pid, machine, label, ts, lastEvent, sentDone, op, prio, blob,
/// agent?, title?, model?, pairingId?` (an absent `machine`/`label`/`lastEvent` is dropped as
/// `JSON.stringify` drops `undefined`).
fn flushed_record(
    pid: f64,
    stash: &JsonObject,
    blob_plain: &JsonObject,
    blob: &str,
    op: serde_json::Value,
    prio: serde_json::Value,
    pairing: &config::PairingId,
) -> JsonObject {
    let mut record = JsonObject::new();
    let mut put = |k: &str, v: Option<serde_json::Value>| {
        if let Some(v) = v {
            record.insert(k.to_owned(), v);
        }
    };
    put(
        "pid",
        serde_json::Number::from_f64(pid).map(serde_json::Value::Number),
    );
    put("machine", blob_plain.get("machine").cloned());
    put("label", blob_plain.get("label").cloned());
    put("ts", Some(crate::base::clock::Clock::real().now().0.into()));
    let last_event = if stash.get("op").and_then(serde_json::Value::as_str) == Some("start") {
        Some("sessionStart".into())
    } else {
        blob_plain.get("status").cloned()
    };
    put("lastEvent", last_event);
    put(
        "sentDone",
        Some((stash.get("op").and_then(serde_json::Value::as_str) == Some("done")).into()),
    );
    put("op", Some(op));
    put("prio", Some(prio));
    put("blob", Some(blob.into()));
    let text = |k: &str| {
        blob_plain
            .get(k)
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
    };
    if let Some(agent) = text("agent").filter(|a| *a != "claude") {
        put("agent", Some(agent.into()));
    }
    put("title", text("title").map(Into::into));
    put("model", text("model").map(Into::into));
    put("pairingId", Some(pairing.as_str().into()));
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_replies() {
        let read = |t: &str| {
            let mut scratch = None;
            read_status_reply(t, &mut scratch).map(|r| format!("{r:?}"))
        };
        assert_eq!(read("not json"), None);
        assert_eq!(read(r#"{"state":"pending"}"#).as_deref(), Some("Pending"));
        assert_eq!(
            read(r#"{"state":"claimed"}"#).as_deref(),
            Some("AlreadyCompleted")
        );
        assert_eq!(
            read(r#"{"state":"claimed","phoneNonce":"n"}"#).as_deref(),
            Some("Pending"),
            "a nonce without the device name is not completable yet"
        );
        assert_eq!(
            read(r#"{"state":"claimed","phoneNonce":"n","deviceNameEnc":"d"}"#).as_deref(),
            Some("NoPhoneKey")
        );
        let claimed = read(
            r#"{"state":"claimed","phoneNonce":"n","deviceNameEnc":"d","phoneEphPub":"k","path":"code","suspended":true}"#,
        )
        .unwrap();
        assert!(
            claimed.starts_with("Claimed")
                && claimed.contains("Code")
                && claimed.contains("suspended: true")
        );
    }

    #[test]
    fn the_pairing_window() {
        let pending = |created: Option<i64>| {
            let mut p = config::parse_pending_config(
                r#"{"url":"https://r","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"s","qrSecretB64":"AAAAAAAAAAAAAAAAAAAAAA","pcEphPrivB64":"x"}"#,
            )
            .unwrap();
            p.created_at = created.map(UnixMillis);
            p
        };
        let fallback = UnixMillis(5_000_000);
        assert!(!pending_pairing_expired(
            &pending(Some(1000)),
            UnixMillis(600_999),
            fallback
        ));
        assert!(pending_pairing_expired(
            &pending(Some(1000)),
            UnixMillis(601_000),
            fallback
        ));
        assert!(!pending_pairing_expired(
            &pending(None),
            UnixMillis(4_999_999),
            fallback
        ));
        assert!(pending_pairing_expired(
            &pending(None),
            UnixMillis(5_000_000),
            fallback
        ));
    }
}
