//! The LAN loopback answer poller (`permission.ts` `createLoopbackAnswerPoller`, NOM-44 phase 2;
//! `lan-wire.ts` `parseLanState`).
//!
//! The helper's LAN listener can be handed the phone's answer directly over the local network (~100 ms
//! instead of a worker round trip). The hold is a separate process with no IPC to the helper, so it reads
//! the listener's answer store the only way it can: a sealed loopback `answer-poll` every ~300 ms.
//!
//! THE NON-NEGOTIABLE: the worker poll is the Mac's liveness proof (30 s of silence and the worker expires
//! the hold), so nothing here slows, skips or reorders it. The ticker is its OWN task and the hold merely
//! RACES its unchanged sleep against "an answer arrived". A loopback failure is silent (one trace line per
//! hold, never per attempt) and is never a worker strike; with no `lan.json` there is no HTTP at all. The
//! ticker delivers at most ONE answer per hold, then retires.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::base::clock::Clock;
use crate::base::config::Config;
use crate::base::fsx;
use crate::base::json::{LenientStr, from_object_text, to_js_json};
use crate::base::trace::TraceFile;
use crate::crypto::{SymmetricKey, b64, blob, kdf, random_bytes};
use crate::wire::relay::{Method, RelayClient, Request};

use super::{Either, Trace, Tracer, race};

/// Loopback poll cadence: ~10 ticks inside one worker poll interval.
const LOOPBACK_POLL_INTERVAL: Duration = Duration::from_millis(300);
/// Per-attempt ceiling: the peer is a socket on this machine; slower than this is a wedged listener.
const LOOPBACK_FETCH_TIMEOUT: Duration = Duration::from_millis(250);
/// Consecutive failures before this hold stops trying (the helper can die mid-hold; the worker poll
/// carries on, so there is nothing to recover).
const LOOPBACK_MAX_CONSECUTIVE_ERRORS: u32 = 5;
use crate::lan::wire::{LAN_ENVELOPE_VERSION, LAN_PATH, LAN_STATE_READ_LIMIT};
/// `lan.json` and its parse live with the rest of the wire contract (`lan::wire`); re-exported so a
/// hold's loopback client and the helper's listener share one definition.
pub use crate::lan::wire::{LanState, parse_lan_state};

fn read_port(state_path: &Path) -> Option<u16> {
    parse_lan_state(&fsx::read_limited(state_path, LAN_STATE_READ_LIMIT).ok()?).map(|s| s.port)
}

#[derive(Serialize)]
struct AnswerPoll<'a> {
    v: u8,
    op: &'static str,
    ts: i64,
    nonce: &'a str,
    payload: AnswerPollPayload<'a>,
}

#[derive(Serialize)]
struct AnswerPollPayload<'a> {
    #[serde(rename = "requestId")]
    request_id: &'a str,
}

#[derive(Serialize)]
struct Sealed<'a> {
    p: &'a str,
}

#[derive(Deserialize)]
struct OuterReply<'a> {
    #[serde(borrow, default)]
    p: LenientStr<'a>,
}

#[derive(Deserialize)]
struct OpenedReply<'a> {
    #[serde(rename = "reqNonce", borrow, default)]
    req_nonce: LenientStr<'a>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
    /// Request-only keys: a request reflected back as a reply is never one (plan D84).
    #[serde(borrow, default)]
    nonce: Option<&'a RawValue>,
    #[serde(borrow, default)]
    op: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ReplyPayload<'a> {
    #[serde(borrow, default)]
    status: LenientStr<'a>,
    #[serde(rename = "answerBlob", borrow, default)]
    answer_blob: LenientStr<'a>,
}

/// What one loopback reply means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyVerdict {
    /// Not a well-formed sealed reply to THIS poll: a strike.
    Bad,
    /// A healthy listener with no answer yet.
    Pending,
    /// The phone's sealed answer blob.
    Answered(String),
}

/// Read one loopback reply (a stranger can reach this parser: any local process can bind a port and
/// write `lan.json`): 2xx, `{p}` opening under `K_lan` to `{reqNonce: <our nonce>, payload}`. A reply
/// echoing another nonce is a replay, never an answer.
pub fn read_answer_poll_reply(
    key: &SymmetricKey,
    status: u16,
    body: &[u8],
    nonce: &str,
) -> ReplyVerdict {
    if !(200..300).contains(&status) {
        return ReplyVerdict::Bad;
    }
    let text = String::from_utf8_lossy(body);
    let mut scratch = None;
    let Some(outer) = from_object_text::<OuterReply<'_>>(&text, &mut scratch) else {
        return ReplyVerdict::Bad;
    };
    let Some(p) = outer.p.get() else {
        return ReplyVerdict::Bad;
    };
    let Ok(plain) = blob::open(key, p) else {
        return ReplyVerdict::Bad;
    };
    let plain = String::from_utf8_lossy(&plain);
    let mut scratch = None;
    let Some(opened) = from_object_text::<OpenedReply<'_>>(&plain, &mut scratch) else {
        return ReplyVerdict::Bad;
    };
    if opened.nonce.is_some() || opened.op.is_some() || opened.req_nonce.get() != Some(nonce) {
        return ReplyVerdict::Bad;
    }
    let mut scratch = None;
    let payload = opened
        .payload
        .and_then(|raw| from_object_text::<ReplyPayload<'_>>(raw.get(), &mut scratch));
    match payload {
        Some(p) if p.status.get() == Some("answered") => p
            .answer_blob
            .non_empty()
            .map_or(ReplyVerdict::Pending, |b| {
                ReplyVerdict::Answered(b.to_owned())
            }),
        _ => ReplyVerdict::Pending,
    }
}

/// Everything one loopback attempt needs; shared (read-only) by the ticker task and the final `settle`.
#[derive(Debug)]
struct Attempts {
    client: RelayClient,
    key: SymmetricKey,
    request_id: String,
    clock: Clock,
}

impl Attempts {
    /// ONE loopback poll; every failure is the same silent strike.
    async fn attempt(&self, port: u16) -> ReplyVerdict {
        let Ok(nonce_bytes) = random_bytes::<16>() else {
            return ReplyVerdict::Bad;
        };
        let nonce = b64::encode_url(&nonce_bytes);
        let inner = AnswerPoll {
            v: LAN_ENVELOPE_VERSION,
            op: "answer-poll",
            ts: self.clock.now().0,
            nonce: &nonce,
            payload: AnswerPollPayload {
                request_id: &self.request_id,
            },
        };
        let Some(body) = to_js_json(&inner)
            .ok()
            .and_then(|json| blob::seal(&self.key, json.as_bytes()).ok())
            .and_then(|sealed| to_js_json(&Sealed { p: &sealed }).ok())
        else {
            return ReplyVerdict::Bad;
        };
        let request = Request {
            method: Method::Post,
            url: format!("http://127.0.0.1:{port}{LAN_PATH}"),
            headers: vec![(
                "content-type",
                crate::wire::relay::HeaderValue::Plain("application/json".to_owned()),
            )],
            body: Some(bytes::Bytes::from(body)),
            timeout: LOOPBACK_FETCH_TIMEOUT,
        };
        match self.client.send(&request).await {
            Ok(response) => {
                read_answer_poll_reply(&self.key, response.status, &response.body, &nonce)
            }
            Err(_) => ReplyVerdict::Bad, // timeout, refused socket: all silent, all the same
        }
    }
}

/// How the ticker task ended.
#[derive(Debug)]
enum TickerEnd {
    Delivered(String),
    GaveUp,
}

/// The detached ticker: the only thing here that touches the network; the hold never awaits it except
/// in a race against its own sleep.
async fn ticker(
    attempts: Arc<Attempts>,
    state_path: PathBuf,
    discover_interval: Duration,
    tracer: Tracer,
) -> TickerEnd {
    let mut port: Option<u16> = None;
    let mut last_discover: Option<i64> = None;
    let mut errors = 0_u32;
    let interval_ms = i64::try_from(discover_interval.as_millis()).unwrap_or(i64::MAX);
    loop {
        tokio::time::sleep(LOOPBACK_POLL_INTERVAL).await;
        let p = if let Some(p) = port {
            p
        } else {
            // No listener yet: re-check lan.json at most once per worker cycle, never per tick.
            let now = attempts.clock.now().0;
            if last_discover.is_some_and(|at| now - at < interval_ms) {
                continue;
            }
            last_discover = Some(now);
            let Some(found) = read_port(&state_path) else {
                continue;
            };
            port = Some(found);
            found
        };
        match attempts.attempt(p).await {
            ReplyVerdict::Answered(blob) => return TickerEnd::Delivered(blob),
            ReplyVerdict::Pending => errors = 0,
            ReplyVerdict::Bad => errors += 1,
        }
        if errors >= LOOPBACK_MAX_CONSECUTIVE_ERRORS {
            tracer.trace(&Trace::LanPoll { result: "give-up" });
            return TickerEnd::GaveUp;
        }
    }
}

/// The poller for ONE hold.
#[derive(Debug)]
pub struct LoopbackPoller {
    attempts: Arc<Attempts>,
    state_path: PathBuf,
    discover_interval: Duration,
    trace_path: PathBuf,
    /// The hold's trace tag (OpenCode's lines carry `agent` last).
    trace_agent: Option<&'static str>,
    state: State,
}

#[derive(Debug)]
enum State {
    NotStarted,
    Running(tokio::task::JoinHandle<TickerEnd>),
    /// Delivered its one answer, gave up, or was stopped.
    Retired,
}

impl LoopbackPoller {
    /// A poller for `request_id`, reading the listener's port from `state_path`. `K_lan` is derived here
    /// from the pairing key.
    ///
    /// # Errors
    ///
    /// Only if the key cannot be derived (never for a 32-byte key).
    pub fn new(
        config: &Config,
        request_id: &str,
        client: RelayClient,
        clock: Clock,
        state_path: PathBuf,
        discover_interval: Duration,
        trace_path: PathBuf,
    ) -> Result<Self, crate::crypto::CryptoError> {
        let key = kdf::derive_lan_key(&config.e2e_key, config.pairing_id.as_str())?;
        Ok(Self {
            attempts: Arc::new(Attempts {
                client,
                key,
                request_id: request_id.to_owned(),
                clock,
            }),
            state_path,
            discover_interval,
            trace_path,
            trace_agent: None,
            state: State::NotStarted,
        })
    }

    /// Tag this poller's trace lines like its hold's ([`super::trace_agent_tag`]).
    #[must_use]
    pub fn tagged(mut self, agent: Option<&'static str>) -> Self {
        self.trace_agent = agent;
        self
    }

    /// Race the hold's OWN, untouched wait against a LAN-delivered answer: the sealed answer when one
    /// arrived first, else `None` once `sleeping` finished (the worker cadence is unchanged).
    pub async fn wait<F: std::future::Future<Output = ()>>(
        &mut self,
        sleeping: F,
    ) -> Option<String> {
        let mut sleeping = std::pin::pin!(sleeping);
        if matches!(self.state, State::NotStarted) {
            let clock = self.attempts.clock;
            self.state = State::Running(tokio::spawn(ticker(
                Arc::clone(&self.attempts),
                self.state_path.clone(),
                self.discover_interval,
                Tracer::new(TraceFile::new(self.trace_path.clone()), clock)
                    .tagged(self.trace_agent),
            )));
        }
        let State::Running(handle) = &mut self.state else {
            sleeping.await;
            return None;
        };
        match race(&mut sleeping, handle).await {
            Either::Left(()) => None,
            Either::Right(end) => {
                self.state = State::Retired;
                match end {
                    Ok(TickerEnd::Delivered(blob)) => Some(blob),
                    // Gave up (or the task died): the worker poll carries on; finish this wait.
                    Ok(TickerEnd::GaveUp) | Err(_) => {
                        sleeping.await;
                        None
                    }
                }
            }
        }
    }

    /// ONE last look before the hold fails open on a TERMINAL worker status: a worker `superseded` is the
    /// routine consequence of the phone answering over LAN (the helper echoes `/decision/resolve`), so it is
    /// not evidence the user did not answer. Hands over an answer the ticker already read, or makes one more
    /// attempt. At most once per hold.
    pub async fn settle(&mut self) -> Option<String> {
        let state = std::mem::replace(&mut self.state, State::Retired);
        match state {
            State::Retired => None,
            State::Running(handle) if handle.is_finished() => match handle.await {
                Ok(TickerEnd::Delivered(blob)) => Some(blob),
                Ok(TickerEnd::GaveUp) | Err(_) => None,
            },
            State::Running(handle) => {
                handle.abort();
                self.final_attempt().await
            }
            State::NotStarted => self.final_attempt().await,
        }
    }

    async fn final_attempt(&self) -> Option<String> {
        let port = read_port(&self.state_path)?;
        match self.attempts.attempt(port).await {
            ReplyVerdict::Answered(blob) => Some(blob),
            ReplyVerdict::Pending | ReplyVerdict::Bad => None,
        }
    }

    /// Stop the ticker (every exit of the hold calls this).
    pub fn stop(&mut self) {
        if let State::Running(handle) = std::mem::replace(&mut self.state, State::Retired) {
            handle.abort();
        }
    }
}

impl Drop for LoopbackPoller {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SymmetricKey {
        SymmetricKey::from_slice(&[7; 32]).unwrap()
    }

    #[test]
    fn lan_state_is_strict() {
        assert_eq!(
            parse_lan_state(r#"{"port":4123,"lid":"x","createdAt":5}"#).map(|s| s.port),
            Some(4123)
        );
        for bad in [
            r#"{"port":0,"lid":"x"}"#,
            r#"{"port":65536,"lid":"x"}"#,
            r#"{"port":1.5,"lid":"x"}"#,
            r#"{"port":"80","lid":"x"}"#,
            r#"{"port":80,"lid":""}"#,
            "[1]",
            "nope",
        ] {
            assert_eq!(parse_lan_state(bad), None, "{bad}");
        }
        let long = format!(r#"{{"port":80,"lid":"{}"}}"#, "l".repeat(129));
        assert_eq!(parse_lan_state(&long), None);
    }

    #[test]
    fn a_request_reflected_back_is_never_a_reply() {
        let k = key();
        let seal =
            |json: &str| format!(r#"{{"p":"{}"}}"#, blob::seal(&k, json.as_bytes()).unwrap());
        // Even shaped to echo our nonce and carry an answer, a request-only key marks it as a request.
        for json in [
            r#"{"v":1,"op":"answer","nonce":"x","reqNonce":"n1","ts":1,"payload":{"status":"answered","answerBlob":"B"}}"#,
            r#"{"v":1,"nonce":"x","reqNonce":"n1","ts":1,"payload":{"status":"answered","answerBlob":"B"}}"#,
            r#"{"v":1,"op":"answer","reqNonce":"n1","ts":1,"payload":{"status":"answered","answerBlob":"B"}}"#,
        ] {
            assert_eq!(
                read_answer_poll_reply(&k, 200, seal(json).as_bytes(), "n1"),
                ReplyVerdict::Bad,
                "{json}"
            );
        }
    }

    #[test]
    fn replies_must_echo_our_nonce() {
        let k = key();
        let seal =
            |json: &str| format!(r#"{{"p":"{}"}}"#, blob::seal(&k, json.as_bytes()).unwrap());
        let answered = seal(
            r#"{"v":1,"reqNonce":"n1","ts":1,"payload":{"status":"answered","answerBlob":"B"}}"#,
        );
        assert_eq!(
            read_answer_poll_reply(&k, 200, answered.as_bytes(), "n1"),
            ReplyVerdict::Answered("B".into())
        );
        assert_eq!(
            read_answer_poll_reply(&k, 200, answered.as_bytes(), "n2"),
            ReplyVerdict::Bad
        );
        assert_eq!(
            read_answer_poll_reply(&k, 500, answered.as_bytes(), "n1"),
            ReplyVerdict::Bad
        );
        let pending = seal(r#"{"reqNonce":"n1","payload":{"status":"pending"}}"#);
        assert_eq!(
            read_answer_poll_reply(&k, 200, pending.as_bytes(), "n1"),
            ReplyVerdict::Pending
        );
        let empty_blob =
            seal(r#"{"reqNonce":"n1","payload":{"status":"answered","answerBlob":""}}"#);
        assert_eq!(
            read_answer_poll_reply(&k, 200, empty_blob.as_bytes(), "n1"),
            ReplyVerdict::Pending
        );
        assert_eq!(
            read_answer_poll_reply(&k, 200, b"{}", "n1"),
            ReplyVerdict::Bad
        );
        assert_eq!(
            read_answer_poll_reply(&k, 200, br#"{"p":"!!"}"#, "n1"),
            ReplyVerdict::Bad
        );
    }
}
