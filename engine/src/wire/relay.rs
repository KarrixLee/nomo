//! The one HTTP client: exact header sets per route, timeouts, a capped response body, and the status
//! classes every caller acts on (today: every `fetch` call; `outbox.ts:273-400`, `shared.ts:493-520,
//! 1743-1840`, `cc-watchdog.ts:1036-1134`).
//!
//! Rules a port most easily breaks (plan 5.2), each made a type here:
//! - hook frames NEVER send `x-cc-role`; only the helper's own posts send `x-cc-role: watchdog` ([`Role`]);
//! - `x-cc-approvals` is exactly `on` or `off` ([`Approvals`]);
//! - `x-cc-version` is the version stored with the frame, plain dotted numbers, and `x-cc-os` follows it
//!   on every route that sends it (this computer's [`OS_ARCH`], NOM-318);
//! - 404 and 410 are "gone" strikes, nothing else is; a 200 with `dropped` is a success ([`Outcome`]).
//!
//! TLS is rustls (aws-lc-rs provider, post-quantum X25519MLKEM768 key exchange first: NOM-300) with bundled
//! Mozilla roots and verification always on. Redirects are NOT followed: the
//! relay never redirects, and following one would carry `x-cc-auth` (the pairing secret) to whatever host
//! the redirect names; Bun's fetch did follow them (proposed to the owner as a
//! deliberate difference for plan 5.6 in the NOM-227 report).
//! A hook builds this client only when it must upload directly; the normal path never does.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Deserialize;

use crate::base::config::{PairingId, PcSecret};
use crate::base::json::{LenientStr, from_object_text};
use crate::base::tier::Approvals;
use crate::base::version::{OS_ARCH, PluginVersion};

/// A direct hook POST gives up after 2 s: a dead network must never stall a session.
pub const HOOK_POST_TIMEOUT: Duration = Duration::from_millis(2000);
/// A full-text upload (up to ~350 KB of base64) rides in parallel and gets 5 s.
pub const FULL_TEXT_POST_TIMEOUT: Duration = Duration::from_millis(5000);
/// `pair wait` polls with 10 s; the helper's self-heal uses 2 s.
pub const PAIR_POLL_TIMEOUT: Duration = Duration::from_millis(10_000);
pub const PAIR_POLL_TIMEOUT_HELPER: Duration = Duration::from_millis(2000);
/// Responses the engine reads are small JSON; anything past this is cut off and the request fails.
pub const RESPONSE_BODY_LIMIT: usize = 1024 * 1024;

/// Who is posting. Only the helper's OWN posts (heartbeats, correctives, command drains) are `Watchdog`;
/// a hook frame relayed by the courier is still `Hook` (the server treats `watchdog` as bookkeeping: it
/// keeps the old `lastTs`, refuses a done over an open card, and delivers phone commands only to it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Hook,
    Watchdog,
}

/// The pairing credentials a request authenticates with.
#[derive(Debug, Clone, Copy)]
pub struct Auth<'a> {
    pub pairing_id: &'a PairingId,
    pub pc_secret: &'a PcSecret,
}

/// HTTP method of a relay request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// One request, fully built: the header list is in insertion order and is exactly what goes on the wire.
#[derive(Debug)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, HeaderValue)>,
    /// Shared, immutable bytes: a retry re-sends the same buffer (a reference-count bump, no copy).
    pub body: Option<bytes::Bytes>,
    pub timeout: Duration,
}

/// A header value; the pairing secret is kept out of `Debug`.
pub enum HeaderValue {
    Plain(String),
    Secret(zeroize::Zeroizing<String>),
}

impl HeaderValue {
    pub fn as_str(&self) -> &str {
        match self {
            HeaderValue::Plain(s) => s,
            HeaderValue::Secret(s) => s,
        }
    }
}

impl HeaderValue {
    /// The value as reqwest takes it. A secret is marked sensitive, so the HTTP stack never logs or
    /// prints it and HPACK never indexes it. `None` for bytes a header cannot carry (never for ours).
    fn to_reqwest(&self) -> Option<reqwest::header::HeaderValue> {
        let mut value = reqwest::header::HeaderValue::from_str(self.as_str()).ok()?;
        value.set_sensitive(matches!(self, HeaderValue::Secret(_)));
        Some(value)
    }
}

impl std::fmt::Debug for HeaderValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HeaderValue::Plain(s) => write!(f, "{s:?}"),
            HeaderValue::Secret(_) => f.write_str("<redacted>"),
        }
    }
}

fn plain(s: &str) -> HeaderValue {
    HeaderValue::Plain(s.to_owned())
}

pub fn auth_headers(auth: Auth<'_>) -> [(&'static str, HeaderValue); 2] {
    [
        ("x-cc-pairing", plain(auth.pairing_id.as_str())),
        (
            "x-cc-auth",
            HeaderValue::Secret(zeroize::Zeroizing::new(auth.pc_secret.expose().to_owned())),
        ),
    ]
}

/// `POST <url>/v1/cc/event`: `content-type, x-cc-pairing, x-cc-auth, x-cc-version, x-cc-approvals`, and
/// `x-cc-role: watchdog` last for the helper's own posts. `version` is the version stored with the frame
/// (an older hook's frame keeps its own), never the courier's.
pub fn event_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    approvals: Approvals,
    role: Role,
    envelope_json: String,
) -> Request {
    let mut headers = vec![("content-type", plain("application/json"))];
    headers.extend(auth_headers(auth));
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    headers.push(("x-cc-approvals", plain(approvals.header_value())));
    if role == Role::Watchdog {
        headers.push(("x-cc-role", plain("watchdog")));
    }
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/event"),
        headers,
        body: Some(bytes::Bytes::from(envelope_json)),
        timeout: HOOK_POST_TIMEOUT,
    }
}

/// `POST <url>/v1/cc/full`: the same identity headers WITHOUT `x-cc-approvals`, 5 s, never retried.
pub fn full_text_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    body_json: String,
) -> Request {
    let mut headers = vec![("content-type", plain("application/json"))];
    headers.extend(auth_headers(auth));
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/full"),
        headers,
        body: Some(bytes::Bytes::from(body_json)),
        timeout: FULL_TEXT_POST_TIMEOUT,
    }
}

/// `POST <url>/v1/cc/decision` (an approval hold's card): `content-type, x-cc-pairing, x-cc-auth,
/// x-cc-version`. No `x-cc-approvals` on this route from a hook.
pub fn decision_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    body_json: String,
    timeout: Duration,
) -> Request {
    let mut headers = vec![("content-type", plain("application/json"))];
    headers.extend(auth_headers(auth));
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/decision"),
        headers,
        body: Some(bytes::Bytes::from(body_json)),
        timeout,
    }
}

/// `GET <url>/v1/cc/decision/<requestId>` (the hold's heartbeat): the three pairing headers, no
/// `content-type`. `request_id` is the hold's own UUID, never input.
pub fn decision_poll_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    request_id: &str,
    timeout: Duration,
) -> Request {
    let mut headers: Vec<_> = auth_headers(auth).into();
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    Request {
        method: Method::Get,
        url: format!("{base_url}/v1/cc/decision/{request_id}"),
        headers,
        body: None,
        timeout,
    }
}

/// `POST <url>/v1/cc/decision/resolve` (withdraw a card): `x-cc-pairing, x-cc-auth, x-cc-version,
/// content-type`, in that order.
pub fn decision_resolve_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    body_json: String,
    timeout: Duration,
) -> Request {
    let mut headers: Vec<_> = auth_headers(auth).into();
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    headers.push(("content-type", plain("application/json")));
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/decision/resolve"),
        headers,
        body: Some(bytes::Bytes::from(body_json)),
        timeout,
    }
}

/// `POST <url>/v1/cc/pong` (the answer to a connection-test ping, NOM-293): `x-cc-pairing, x-cc-auth,
/// x-cc-version, content-type`, body `{"blob":"<sealed pong>"}`.
pub fn pong_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    body_json: String,
    timeout: Duration,
) -> Request {
    let mut headers: Vec<_> = auth_headers(auth).into();
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    headers.push(("content-type", plain("application/json")));
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/pong"),
        headers,
        body: Some(bytes::Bytes::from(body_json)),
        timeout,
    }
}

/// `GET <url>/v1/cc/commands/ws` (plugin 2.5.6, NOM-294): the computer's command socket. `x-cc-pairing,
/// x-cc-auth, x-cc-version`; the WebSocket headers are added per attempt by [`RelayClient::open_websocket`]
/// (each attempt needs a fresh key). `timeout` bounds the handshake only.
pub fn commands_socket_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    timeout: Duration,
) -> Request {
    let mut headers: Vec<_> = auth_headers(auth).into();
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    Request {
        method: Method::Get,
        url: format!("{base_url}/v1/cc/commands/ws"),
        headers,
        body: None,
        timeout,
    }
}

/// What a WebSocket upgrade came back with.
#[derive(Debug)]
pub enum Upgrade {
    /// 101 with the right accept key: the raw connection, frames from here on.
    Open(reqwest::Upgraded),
    /// Any other status (the body is not read).
    Refused(u16),
}

/// The presence ping's budget (`AbortSignal.timeout(5000)`).
pub const PRESENCE_POST_TIMEOUT: Duration = Duration::from_millis(5000);

/// `POST <url>/v1/cc/presence`: `content-type, x-cc-pairing, x-cc-auth, x-cc-version` (the helper's own
/// version), then `x-cc-codex-hooks` when given (NOM-290: Codex's verdict on Nomo's hooks), 5 s.
pub fn presence_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    body_json: String,
    codex_hooks: Option<&str>,
) -> Request {
    let mut headers = vec![("content-type", plain("application/json"))];
    headers.extend(auth_headers(auth));
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    if let Some(verdict) = codex_hooks {
        headers.push(("x-cc-codex-hooks", plain(verdict)));
    }
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/presence"),
        headers,
        body: Some(bytes::Bytes::from(body_json)),
        timeout: PRESENCE_POST_TIMEOUT,
    }
}

/// `GET <url>/v1/cc/pair/status?p=<pairingId>` with only `x-cc-auth`.
pub fn pair_status_request(base_url: &str, auth: Auth<'_>, timeout: Duration) -> Request {
    let [_, secret] = auth_headers(auth);
    Request {
        method: Method::Get,
        url: format!(
            "{base_url}/v1/cc/pair/status?p={}",
            auth.pairing_id.as_str()
        ),
        headers: vec![secret],
        body: None,
        timeout,
    }
}

/// `POST <url>/v1/cc/pair/ack`: `x-cc-pairing, x-cc-auth, x-cc-version`, no body.
pub fn pair_ack_request(
    base_url: &str,
    auth: Auth<'_>,
    version: &PluginVersion,
    timeout: Duration,
) -> Request {
    let mut headers: Vec<_> = auth_headers(auth).into();
    headers.push(("x-cc-version", plain(version.as_str())));
    headers.push(("x-cc-os", plain(OS_ARCH)));
    Request {
        method: Method::Post,
        url: format!("{base_url}/v1/cc/pair/ack"),
        headers,
        body: None,
        timeout,
    }
}

/// A response: the status and at most [`RESPONSE_BODY_LIMIT`] bytes of body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn body_text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }
}

/// What a session-route POST's answer means for the sender's bookkeeping (`outbox.ts:323-400`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 2xx. `dropped` names the server's reason when it accepted and deliberately dropped the frame
    /// (`{"dropped":"decision-pending"}`): still a success, never retried.
    Delivered { dropped: Option<String> },
    /// 404 or 410: one "gone" strike; two in a row tear the pairing down.
    Gone,
    /// 409 (pairing not claimed yet), 429 and 5xx: retry later; never a strike.
    Retryable,
    /// Anything else (400, 401, 403, …): not delivered, not retryable, and it RESETS the gone streak.
    Rejected,
}

/// Classify a response (`classifyStatus` in the outbox). The body is parsed only for a 2xx.
pub fn classify(response: &Response) -> Outcome {
    match response.status {
        200..=299 => {
            #[derive(Deserialize)]
            struct Body<'a> {
                #[serde(borrow, default)]
                dropped: LenientStr<'a>,
            }
            let text = response.body_text();
            let mut scratch = None;
            let dropped = from_object_text::<Body<'_>>(&text, &mut scratch)
                .and_then(|b| b.dropped.get().map(str::to_owned));
            Outcome::Delivered { dropped }
        }
        404 | 410 => Outcome::Gone,
        409 | 429 | 500..=599 => Outcome::Retryable,
        _ => Outcome::Rejected,
    }
}

/// Why a request produced no response.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("relay: client setup failed")]
    Setup,
    #[error("relay: timed out")]
    Timeout,
    #[error("relay: transport error")]
    Transport,
    #[error("relay: response body over {RESPONSE_BODY_LIMIT} bytes")]
    BodyTooLarge,
}

/// The one HTTP client: HTTP/1.1 with keep-alive (no HTTP/2: owner decision, NOM-227).
///
/// A request to this machine never goes through a proxy. reqwest takes `http_proxy`, `https_proxy` and
/// `ALL_PROXY` from the environment and has no loopback bypass of its own, so with a remote or socks-only
/// proxy in the agent's shell every hold's LAN `answer-poll` went to the proxy and failed (NOM-254). The
/// relay itself still honours the proxy: behind a corporate proxy it may be the only way out.
#[derive(Debug, Clone)]
pub struct RelayClient {
    /// Remote hosts (the relay), through the environment's proxy if it names one.
    client: reqwest::Client,
    /// Loopback hosts, never proxied, with a short connect timeout ([`LOOPBACK_CONNECT_TIMEOUT`]). Built on
    /// first use (only a hold's LAN poll and a local relay ever ask) and shared by every clone, so a hold
    /// builds it once.
    direct: Arc<OnceLock<reqwest::Client>>,
}

/// Make rustls's aws-lc-rs provider the process default (NOM-300): post-quantum X25519MLKEM768 offered
/// first (Cargo.toml says why). reqwest 0.12 without its ring feature reads the default when a client is
/// built and PANICS ("No provider set") without one, so every engine client goes through [`builder`],
/// which calls this first.
fn install_tls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return;
    }
    // `Err` only when another thread installed one between the check and here. aws-lc-rs is the only
    // provider compiled in (nothing in the tree enables rustls's `ring`), so it is this same provider and
    // there is nothing to do.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

fn builder() -> reqwest::ClientBuilder {
    install_tls_provider();
    reqwest::Client::builder()
        .use_rustls_tls()
        // A local relay (tests; `NOMO_WORKER_URL`, a developer's build only) is plain http, as today.
        .https_only(false)
        .redirect(reqwest::redirect::Policy::none())
}

/// How long a connect to THIS machine may take (NOM-343). The kernel answers a loopback SYN itself, at once:
/// with a connection when something listens (no program has to run), with a refusal when nothing does. But
/// Windows does not take a refusal for an answer: it sends the SYN again, twice, so a connect to a closed
/// local port failed only after ~2 s there (Mac and Linux: under a millisecond), and a hook uploading to a
/// local relay that was down spent its whole 2 s budget and traced a timeout instead of a network error.
///
/// 500 ms, for the whole connect (reqwest's timeout covers every address): `localhost` names `::1` first,
/// and against a listener on 127.0.0.1 only Windows retries that refusal too, so the second address must
/// still get its turn when hyper-util's happy-eyeballs fallback starts it at 300 ms (seen on the Windows
/// runner with a 200 ms cut). A connect to a listening loopback address finishes in microseconds, and
/// tokio polls the connect before the timer, so the cut lands only on a port that refuses, or on a Linux
/// listener whose accept queue is full and drops the SYN: a wedged local listener, which every caller
/// already treats as down (the hold's LAN poll allows 250 ms in all). The one connect that can succeed
/// late is a `localhost` dev relay on a loaded Windows machine, where the IPv4 fallback starts at ~300 ms
/// and can pass 500 ms. The helper's LAN peers and the test relays use 127.0.0.1, so only a hand-set
/// `NOMO_WORKER_URL=http://localhost:…` (a developer's build only) can hit it.
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Is `url`'s host this machine: `localhost`, 127.0.0.0/8 or `::1` (an IPv4-mapped one included)?
fn is_loopback_url(url: &str) -> bool {
    match reqwest::Url::parse(url)
        .ok()
        .as_ref()
        .and_then(reqwest::Url::host)
    {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip
            .to_ipv4_mapped()
            .map_or(ip.is_loopback(), |v4| v4.is_loopback()),
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

impl RelayClient {
    ///
    /// # Errors
    ///
    /// [`RelayError::Setup`] when the TLS client cannot be built.
    pub fn new() -> Result<Self, RelayError> {
        let client = builder().build().map_err(|_| RelayError::Setup)?;
        Ok(Self {
            client,
            direct: Arc::default(),
        })
    }

    /// The client for `url`: the never-proxied one for this machine, the relay one otherwise.
    fn client_for(&self, url: &str) -> Result<&reqwest::Client, RelayError> {
        if !is_loopback_url(url) {
            return Ok(&self.client);
        }
        if let Some(direct) = self.direct.get() {
            return Ok(direct);
        }
        let built = builder()
            .no_proxy()
            .connect_timeout(LOOPBACK_CONNECT_TIMEOUT)
            .build()
            .map_err(|_| RelayError::Setup)?;
        Ok(self.direct.get_or_init(|| built))
    }

    /// Send one request; the timeout covers the whole exchange including the body.
    ///
    /// # Errors
    ///
    /// [`RelayError::Timeout`], [`RelayError::Transport`] (connection, TLS, protocol) or [`RelayError::BodyTooLarge`].
    pub async fn send(&self, request: &Request) -> Result<Response, RelayError> {
        let client = self.client_for(&request.url)?;
        let mut builder = match request.method {
            Method::Get => client.get(&request.url),
            Method::Post => client.post(&request.url),
        };
        for (name, value) in &request.headers {
            let Some(value) = value.to_reqwest() else {
                return Err(RelayError::Setup);
            };
            builder = builder.header(*name, value);
        }
        if let Some(body) = &request.body {
            // reqwest takes the body by value and the caller keeps the request for a retry: `Bytes` is
            // shared, so this is a reference-count bump, never a copy of the frame.
            builder = builder.body(bytes::Bytes::clone(body));
        }
        let exchange = async {
            let mut response = builder.send().await.map_err(|_| RelayError::Transport)?;
            let status = response.status().as_u16();
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| RelayError::Transport)? {
                if body.len() + chunk.len() > RESPONSE_BODY_LIMIT {
                    return Err(RelayError::BodyTooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(Response { status, body })
        };
        tokio::time::timeout(request.timeout, exchange)
            .await
            .map_err(|_| RelayError::Timeout)?
    }

    /// GET `url` into `out`, streaming: at most `max` bytes (a `Content-Length` over it is refused before any
    /// body is read), `total` for the whole exchange, and `stall` for the answer and between any two chunks.
    /// Only a 200 counts. A redirect is never followed (the client has redirects off), so a 3xx is just
    /// another status: a download never leaves the host it was built for. No header of ours goes out (no
    /// `x-cc-*`, no ids): the self-updater's requests say nothing about the computer (NOM-368 L6).
    ///
    /// # Errors
    ///
    /// [`DownloadError`]; what was already written to `out` is the caller's to throw away.
    pub async fn download_to(
        &self,
        url: &str,
        out: &mut impl std::io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        self.get_into(url, None, out, max, total, stall).await
    }

    /// [`download_to`](Self::download_to), following a redirect (301, 302, 303, 307, 308) only to a URL
    /// `follow` accepts, at most [`MAX_REDIRECTS`] times, all within `total`. For a GitHub release asset
    /// (NOM-341): `github.com/…/releases/download/…` always answers with a redirect to its storage host. Still
    /// no header of ours on any hop, so a redirect carries nothing anywhere; what is downloaded is the caller's
    /// to check (a SHA-256 it already knows).
    ///
    /// # Errors
    ///
    /// As [`download_to`](Self::download_to), plus [`DownloadError::RedirectRefused`] (a redirect `follow`
    /// refuses) and [`DownloadError::TooManyRedirects`].
    pub async fn download_following(
        &self,
        url: &str,
        follow: impl Fn(&reqwest::Url) -> bool + Sync,
        out: &mut impl std::io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        self.get_into(url, Some(&follow), out, max, total, stall)
            .await
    }

    /// The two downloads: `follow` `None` follows no redirect (a 3xx is its status).
    async fn get_into(
        &self,
        url: &str,
        follow: Option<&(dyn Fn(&reqwest::Url) -> bool + Sync)>,
        out: &mut impl std::io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        let stalled = |_| DownloadError::Stalled(stall);
        let exchange = async {
            let mut url = reqwest::Url::parse(url).map_err(|_| DownloadError::Setup)?;
            let mut hops = 0;
            let mut response = loop {
                let client = self
                    .client_for(url.as_str())
                    .map_err(|_| DownloadError::Setup)?;
                let response = tokio::time::timeout(stall, client.get(url.as_str()).send())
                    .await
                    .map_err(stalled)?
                    .map_err(|_| DownloadError::Transport)?;
                let status = response.status().as_u16();
                let next = follow
                    .filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
                    .and_then(|follow| {
                        let next = response
                            .headers()
                            .get(reqwest::header::LOCATION)?
                            .to_str()
                            .ok()
                            .and_then(|v| url.join(v).ok())?;
                        Some((follow, next))
                    });
                let Some((follow, next)) = next else {
                    if status == 200 {
                        break response;
                    }
                    return Err(DownloadError::Status(status));
                };
                if hops == MAX_REDIRECTS {
                    return Err(DownloadError::TooManyRedirects);
                }
                if !follow(&next) {
                    return Err(DownloadError::RedirectRefused(host_port(&next)));
                }
                hops += 1;
                url = next;
            };
            if response.content_length().is_some_and(|n| n > max) {
                return Err(DownloadError::TooLarge(max));
            }
            let mut written: u64 = 0;
            while let Some(chunk) = tokio::time::timeout(stall, response.chunk())
                .await
                .map_err(stalled)?
                .map_err(|_| DownloadError::Transport)?
            {
                written = u64::try_from(chunk.len())
                    .ok()
                    .and_then(|n| written.checked_add(n))
                    .filter(|&n| n <= max)
                    .ok_or(DownloadError::TooLarge(max))?;
                out.write_all(&chunk).map_err(DownloadError::Write)?;
            }
            Ok(written)
        };
        tokio::time::timeout(total, exchange)
            .await
            .map_err(|_| DownloadError::Timeout)?
    }
}

/// How many redirects [`RelayClient::download_following`] follows: GitHub's release download needs one.
const MAX_REDIRECTS: u32 = 3;

/// `host[:port]` of `url`, for a refused redirect's message (never its path: a signed asset URL is long).
fn host_port(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("no host");
    url.port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"))
}

/// Why [`RelayClient::download_to`] produced no file.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("client setup failed")]
    Setup,
    #[error("timed out")]
    Timeout,
    #[error("no bytes for {} ms", .0.as_millis())]
    Stalled(Duration),
    #[error("transport error")]
    Transport,
    #[error("HTTP {0}")]
    Status(u16),
    #[error("redirect to {0} refused")]
    RedirectRefused(String),
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("over {0} bytes")]
    TooLarge(u64),
    #[error("write: {0}")]
    Write(std::io::Error),
}

impl RelayClient {
    /// Upgrade `request` (a GET) to a WebSocket over the same HTTP/1.1 client, TLS and proxy rules as every
    /// other relay call (reqwest's own upgrade: no second network stack). The key is fresh per call and
    /// the server's `Sec-WebSocket-Accept` must match it (RFC 6455). `request.timeout` bounds the handshake.
    ///
    /// # Errors
    ///
    /// [`RelayError::Timeout`], [`RelayError::Setup`] (no randomness, a bad header) or
    /// [`RelayError::Transport`] (connection, TLS, a 101 with the wrong accept key).
    pub async fn open_websocket(&self, request: &Request) -> Result<Upgrade, RelayError> {
        let key = crate::crypto::random_bytes::<16>().map_err(|_| RelayError::Setup)?;
        let key = crate::crypto::b64::encode_std(&key);
        let accept = crate::codex_bridge::transport::websocket_accept(&key);
        let mut builder = self
            .client_for(&request.url)?
            .get(&request.url)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", key);
        for (name, value) in &request.headers {
            let Some(value) = value.to_reqwest() else {
                return Err(RelayError::Setup);
            };
            builder = builder.header(*name, value);
        }
        let exchange = async {
            let response = builder.send().await.map_err(|_| RelayError::Transport)?;
            let status = response.status().as_u16();
            if status != 101 {
                return Ok(Upgrade::Refused(status));
            }
            let accepted = response
                .headers()
                .get("sec-websocket-accept")
                .is_some_and(|v| v.as_bytes() == accept.as_bytes());
            if !accepted {
                return Err(RelayError::Transport);
            }
            response
                .upgrade()
                .await
                .map(Upgrade::Open)
                .map_err(|_| RelayError::Transport)
        };
        tokio::time::timeout(request.timeout, exchange)
            .await
            .map_err(|_| RelayError::Timeout)?
    }
}

/// One request from synchronous code (a hook that must upload directly): a current-thread runtime is
/// built for it and shut down after without waiting for a name lookup still in flight, so the request's
/// timeout bounds the whole call (plan 3.3: the normal hook path starts no runtime at all).
///
/// # Errors
///
/// As [`RelayClient::send`], or [`RelayError::Setup`] when no runtime can be built.
pub fn send_blocking(request: &Request) -> Result<Response, RelayError> {
    send_blocking_with(RelayClient::new, request)
}

/// [`send_blocking`] with the client built by `client` (tests hand it one with a stand-in resolver).
fn send_blocking_with(
    client: impl FnOnce() -> Result<RelayClient, RelayError>,
    request: &Request,
) -> Result<Response, RelayError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| RelayError::Setup)?;
    let result = runtime.block_on(async { client()?.send(request).await });
    // Never wait for the blocking pool on the way out. The system resolver runs `getaddrinfo` there, and
    // against a black-holed name server it outlives the request's timeout by tens of seconds; dropping the
    // runtime would wait for it while the agent's tool call waits for the hook (NOM-252). The thread is
    // left to finish on its own; the process does not wait for it.
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(version: &str) -> PluginVersion {
        PluginVersion::parse(version).unwrap()
    }
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// A one-shot fake relay on 127.0.0.1 (never the real relay): records the raw request head and body,
    /// then answers `status` with `body` after `delay`.
    fn fake_relay(
        status: u16,
        body: &'static str,
        delay: Duration,
    ) -> (String, std::thread::JoinHandle<(Vec<String>, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = Vec::new();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end().to_owned();
                if line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = v.parse().unwrap();
                }
                head.push(line);
            }
            let mut buf = vec![0; length];
            reader.read_exact(&mut buf).unwrap();
            std::thread::sleep(delay);
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            (head, String::from_utf8(buf).unwrap())
        });
        (url, handle)
    }

    /// A fake host on 127.0.0.1 for the downloads: answers each request by its path from `answers`
    /// (`(path, status, location, body)`), 404 otherwise, until the test ends.
    fn fake_host(answers: Vec<(&'static str, u16, &'static str, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line.trim_end().is_empty() {
                        break;
                    }
                }
                let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
                let (status, location, body) = answers
                    .iter()
                    .find(|a| a.0 == path)
                    .map_or((404, "", ""), |a| (a.1, a.2, a.3));
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nlocation: {location}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    fn download(
        url: &str,
        follow: impl Fn(&reqwest::Url) -> bool + Sync,
        max: u64,
    ) -> Result<(u64, Vec<u8>), DownloadError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut out = Vec::new();
        let n = runtime.block_on(RelayClient::new().unwrap().download_following(
            url,
            follow,
            &mut out,
            max,
            Duration::from_secs(10),
            Duration::from_secs(5),
        ))?;
        Ok((n, out))
    }

    /// A redirect `follow` accepts is followed (relative locations too); one it refuses, or one past the cap,
    /// fails naming why (never as a bare "HTTP 302"); a body over `max` is refused; `download_to` follows none.
    #[test]
    fn downloads_follow_only_accepted_redirects_within_the_cap() {
        let base = fake_host(vec![
            ("/a", 302, "/b", ""),
            ("/b", 200, "", "hello"),
            ("/away", 302, "http://elsewhere.invalid:81/x", ""),
            ("/loop", 302, "/loop", ""),
        ]);
        let same = |u: &reqwest::Url| u.host_str() == Some("127.0.0.1");
        let (n, body) = download(&format!("{base}/a"), same, 64).unwrap();
        assert_eq!((n, body.as_slice()), (5, b"hello".as_slice()));
        let e = download(&format!("{base}/away"), same, 64).unwrap_err();
        assert_eq!(e.to_string(), "redirect to elsewhere.invalid:81 refused");
        let e = download(&format!("{base}/loop"), same, 64).unwrap_err();
        assert_eq!(e.to_string(), "too many redirects");
        let e = download(&format!("{base}/a"), same, 4).unwrap_err();
        assert!(matches!(e, DownloadError::TooLarge(4)), "{e}");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let e = runtime
            .block_on(RelayClient::new().unwrap().download_to(
                &format!("{base}/a"),
                &mut Vec::new(),
                64,
                Duration::from_secs(10),
                Duration::from_secs(5),
            ))
            .unwrap_err();
        assert!(matches!(e, DownloadError::Status(302)), "{e}");
    }

    fn auth_parts() -> (PairingId, PcSecret) {
        (
            PairingId::parse("0123abcd0123abcd0123abcd0123abcd").unwrap(),
            PcSecret::new("pc-secret"),
        )
    }

    #[test]
    fn hook_event_headers_in_order_and_never_a_role() {
        let (pid, secret) = auth_parts();
        let (url, server) = fake_relay(
            200,
            r#"{"ok":true,"dropped":"decision-pending"}"#,
            Duration::ZERO,
        );
        let request = event_request(
            &url,
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::Off,
            Role::Hook,
            "{\"v\":2}".into(),
        );
        let response = send_blocking(&request).unwrap();
        assert_eq!(
            classify(&response),
            Outcome::Delivered {
                dropped: Some("decision-pending".into())
            }
        );
        let (head, body) = server.join().unwrap();
        assert_eq!(head[0], "POST /v1/cc/event HTTP/1.1");
        let ours: Vec<&String> = head
            .iter()
            .filter(|h| h.starts_with("x-cc-") || h.starts_with("content-type"))
            .collect();
        assert_eq!(
            ours,
            [
                "content-type: application/json",
                "x-cc-pairing: 0123abcd0123abcd0123abcd0123abcd",
                "x-cc-auth: pc-secret",
                "x-cc-version: 2.5.4",
                &format!("x-cc-os: {OS_ARCH}"),
                "x-cc-approvals: off"
            ]
        );
        assert!(!head.iter().any(|h| h.starts_with("x-cc-role")));
        assert_eq!(body, "{\"v\":2}");
        assert!(
            !format!("{request:?}").contains("pc-secret"),
            "the secret never reaches Debug"
        );
    }

    #[test]
    fn watchdog_role_full_text_and_pairing_routes() {
        let (pid, secret) = auth_parts();
        let auth = Auth {
            pairing_id: &pid,
            pc_secret: &secret,
        };
        let names = |r: &Request| r.headers.iter().map(|(n, _)| *n).collect::<Vec<_>>();
        let wd = event_request(
            "u",
            auth,
            &v("2.5.4"),
            Approvals::On,
            Role::Watchdog,
            String::new(),
        );
        assert_eq!(names(&wd).last(), Some(&"x-cc-role"));
        assert_eq!(
            names(&full_text_request("u", auth, &v("2.5.4"), String::new())),
            [
                "content-type",
                "x-cc-pairing",
                "x-cc-auth",
                "x-cc-version",
                "x-cc-os"
            ]
        );
        let status = pair_status_request("https://r", auth, PAIR_POLL_TIMEOUT);
        assert_eq!(
            (status.url.as_str(), names(&status)),
            (
                "https://r/v1/cc/pair/status?p=0123abcd0123abcd0123abcd0123abcd",
                vec!["x-cc-auth"]
            )
        );
        assert_eq!(
            names(&pair_ack_request("u", auth, &v("2.5.4"), PAIR_POLL_TIMEOUT)),
            ["x-cc-pairing", "x-cc-auth", "x-cc-version", "x-cc-os"]
        );
    }

    #[test]
    fn the_pairing_secret_header_is_marked_sensitive() {
        let (pid, secret) = auth_parts();
        let request = event_request(
            "u",
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            String::new(),
        );
        for (name, value) in &request.headers {
            let wire = value.to_reqwest().unwrap();
            assert_eq!(wire.is_sensitive(), *name == "x-cc-auth", "{name}");
        }
    }

    #[test]
    fn a_retry_shares_the_body_instead_of_copying_it() {
        let (pid, secret) = auth_parts();
        let request = event_request(
            "u",
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            "{\"v\":2}".into(),
        );
        let body = request.body.as_ref().unwrap();
        let resent = bytes::Bytes::clone(body);
        assert_eq!(
            resent.as_ptr(),
            body.as_ptr(),
            "the same buffer, not a copy"
        );
    }

    #[test]
    fn status_classes() {
        let r = |status| Response {
            status,
            body: Vec::new(),
        };
        assert_eq!(classify(&r(204)), Outcome::Delivered { dropped: None });
        assert_eq!(classify(&r(404)), Outcome::Gone);
        assert_eq!(classify(&r(410)), Outcome::Gone);
        for s in [409, 429, 500, 503] {
            assert_eq!(classify(&r(s)), Outcome::Retryable, "{s}");
        }
        for s in [400, 401, 403, 302] {
            assert_eq!(classify(&r(s)), Outcome::Rejected, "{s}");
        }
    }

    /// NOM-343: a connect to a closed port on this machine fails at once as a transport error (the hook
    /// traces `network`), not after the request's whole budget as a timeout. Windows retries a refused SYN
    /// for ~2 s; both numbers are printed (`--nocapture`, run so on the Windows CI job).
    #[test]
    #[expect(
        clippy::print_stderr,
        reason = "the measured numbers are printed for the CI log"
    )]
    fn a_refused_loopback_connect_fails_fast_as_a_transport_error() {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        // What the OS alone takes to refuse it: what every relay call waited before the connect timeout.
        let started = std::time::Instant::now();
        let raw = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5));
        let os = started.elapsed();
        let request = Request {
            method: Method::Post,
            url: format!("http://{addr}/v1/cc/event"),
            headers: Vec::new(),
            body: Some(bytes::Bytes::from_static(b"{}")),
            timeout: HOOK_POST_TIMEOUT,
        };
        let started = std::time::Instant::now();
        let result = send_blocking(&request);
        let ours = started.elapsed();
        eprintln!("refused loopback connect: the OS alone {os:?}, the relay client {ours:?}");
        assert!(raw.is_err());
        assert!(matches!(result, Err(RelayError::Transport)), "{result:?}");
        assert!(ours < Duration::from_secs(1), "{ours:?}");
    }

    /// The child half of [`loopback_requests_never_go_through_a_proxy`]: requests to a relay on this
    /// machine, made with the proxy variables the parent set.
    fn proxied_child() {
        let (pid, secret) = auth_parts();
        for host in ["127.0.0.1", "localhost"] {
            let (url, server) = fake_relay(204, "", Duration::ZERO);
            let url = url.replace("127.0.0.1", host);
            let request = event_request(
                &url,
                Auth {
                    pairing_id: &pid,
                    pc_secret: &secret,
                },
                &v("2.5.4"),
                Approvals::On,
                Role::Hook,
                "{}".into(),
            );
            assert_eq!(
                send_blocking(&request).map(|r| r.status).ok(),
                Some(204),
                "{url}"
            );
            server.join().unwrap();
        }
        // The relay itself still goes through the proxy (the parent counts the connection).
        let mut remote = event_request(
            "http://relay.invalid",
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            "{}".into(),
        );
        remote.timeout = Duration::from_millis(300);
        assert!(send_blocking(&remote).is_err());
    }

    /// NOM-254: with `http_proxy` or a socks-only `ALL_PROXY` in the agent's shell, a request to this
    /// machine (the hold's LAN `answer-poll`) still goes straight to it, never to the proxy. reqwest reads
    /// the variables when a client is built and has no loopback bypass of its own; the environment belongs
    /// to the process, so each case runs in a child copy of this test binary.
    #[test]
    fn loopback_requests_never_go_through_a_proxy() {
        const CHILD: &str = "NOMO_TEST_PROXIED_CHILD";
        if crate::base::paths::process_env(CHILD).is_some() {
            return proxied_child();
        }
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let at = proxy.local_addr().unwrap();
        // The third field: does the remote request reach this proxy? reqwest is built without socks
        // support, so a socks proxy is never dialled (unchanged here: only loopback is kept off proxies).
        for (name, value, remote_dials) in [
            ("http_proxy", format!("http://{at}"), true),
            ("HTTP_PROXY", format!("http://{at}"), true),
            ("ALL_PROXY", format!("socks5://{at}"), false),
        ] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "wire::relay::tests::loopback_requests_never_go_through_a_proxy",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .env(name, &value)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{name}={value}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            // The remote request's connection, and none of the loopback ones.
            assert_eq!(
                proxy.accept().is_ok(),
                remote_dials,
                "{name}={value}: the relay's request and the proxy"
            );
            assert!(
                proxy.accept().is_err(),
                "{name}={value}: a loopback request went to the proxy"
            );
        }
    }

    /// A name server that never answers, as the system resolver meets it: reqwest's own resolver runs
    /// `getaddrinfo` on tokio's blocking pool, so this one parks a blocking-pool thread the same way, for
    /// longer than any hook budget.
    struct BlackHoledDns;

    const BLACK_HOLE: Duration = Duration::from_secs(10);

    impl reqwest::dns::Resolve for BlackHoledDns {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            Box::pin(async {
                let _ = tokio::task::spawn_blocking(|| std::thread::sleep(BLACK_HOLE)).await;
                Err("black-holed".into())
            })
        }
    }

    /// NOM-252: a hook's direct upload ends at its budget even while the name lookup is still stuck, as the
    /// TypeScript hook did (it ended with `process.exit` and never waited for the lookup).
    #[test]
    fn a_black_holed_name_lookup_never_holds_a_hook_past_its_budget() {
        let (pid, secret) = auth_parts();
        let mut request = event_request(
            "http://relay.invalid",
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            "{}".into(),
        );
        request.timeout = Duration::from_millis(200);
        let started = std::time::Instant::now();
        let result = send_blocking_with(
            || {
                // Through `builder()`: a bare reqwest builder has no TLS provider and panics.
                let client = builder()
                    .dns_resolver(Arc::new(BlackHoledDns))
                    .build()
                    .map_err(|_| RelayError::Setup)?;
                Ok(RelayClient {
                    client,
                    direct: Arc::default(),
                })
            },
            &request,
        );
        let took = started.elapsed();
        assert!(matches!(result, Err(RelayError::Timeout)), "{result:?}");
        assert!(
            took < Duration::from_secs(2),
            "the hook waited {took:?} for a lookup it had already given up on"
        );
    }

    #[test]
    fn timeouts_and_redirects_are_failures_not_hangs() {
        let (pid, secret) = auth_parts();
        let (url, server) = fake_relay(200, "{}", Duration::from_millis(600));
        let mut request = event_request(
            &url,
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            "{}".into(),
        );
        request.timeout = Duration::from_millis(150);
        assert!(matches!(send_blocking(&request), Err(RelayError::Timeout)));
        let _ = server.join();
        let (url, server) = fake_relay(302, "", Duration::ZERO);
        let request = event_request(
            &url,
            Auth {
                pairing_id: &pid,
                pc_secret: &secret,
            },
            &v("2.5.4"),
            Approvals::On,
            Role::Hook,
            "{}".into(),
        );
        assert_eq!(
            send_blocking(&request).map(|r| r.status).ok(),
            Some(302),
            "a redirect is answered, not followed"
        );
        let _ = server.join();
    }
}
