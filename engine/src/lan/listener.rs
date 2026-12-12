//! The helper's LAN listener: `POST /v1/lan` (`core/lan-listener.ts` `createLanListener`; TR-67..76, 87),
//! the Mac side of the hybrid LAN transport (NOM-44).
//!
//! WHAT IT IS: a tiny HTTP/1.1 server inside the helper so a phone on the SAME network can hand this
//! computer a command or an approval answer directly, and long-poll the status feed, instead of waiting on
//! the Cloudflare worker (~5-12 s → <200 ms). STRICTLY ADDITIVE: the worker path keeps running unchanged
//! and stays canonical; every LAN failure collapses into "the phone's parallel worker leg wins".
//!
//! THE WIRE (frozen; the iOS `CCLanClient` implements the mirror image):
//!
//! ```text
//! POST http://<host>:<port>/v1/lan          (plain HTTP; the seal below is the security boundary)
//! request  body: {"p":"<base64 of iv(12)||ct||tag(16), AES-256-GCM under `K_lan`>"}
//! response body: {"p":"<same envelope format>"}   on success, 200
//!                {}                                on ANY rejection, 400 — no detail is ever leaked
//! `K_lan` = HKDF-SHA256(ikm = e2eKey, salt = <empty>, info = "nomo-lan-v1|" + pairingId)
//! sealed request  plaintext: {"v":1,"op":"<op>","ts":<epoch ms>,"nonce":"<b64url 16B>","payload":{…}}
//! sealed response plaintext: {"v":1,"reqNonce":"<echo>","ts":<epoch ms>,"payload":{…}}
//! ```
//!
//! WHY the outer seal: the pairing's blobs are already E2E-sealed, but their METADATA (op, requestIds,
//! sizes, that a pairing exists here at all) would otherwise be readable by anyone on the Wi-Fi, and a
//! separate key makes cross-channel replay structurally impossible (a worker-path ciphertext will not open
//! under `K_lan`). WHY one opaque 400 for every rejection: the endpoint is reachable by anything on the LAN;
//! a prober must not tell "wrong key" from "stale" from "no pairing here". The reason goes to the trace
//! only. The ops themselves are in [`super::ops`].
//!
//! RUNTIME SHAPE: [`LanListener::start`] spawns one task that binds and accepts; each connection is its
//! own task serving hyper's HTTP/1 state machine (hyper does the parsing: a hand-written HTTP parser
//! facing the network is exactly what RUST-STYLE 6 rules out). The frame store is its own task
//! ([`super::frames`]). The bound address is published on a `watch` channel ([`AddressWatch`]) that the
//! sealed host hint reads ([`super::hint`]).
//!
//! HOW THE RUN LOOP DRIVES IT: `start` once, after the single-instance claim (never fatal: a listener that
//! cannot bind is a degraded feature); [`LanListener::sync`] every sweep with the LAN-gated config (`None`
//! while unpaired or under any free-mode marker); [`LanListener::stop`] at every teardown (idempotent).
//! On Windows the socket opens in the first `sync` that gets a config instead of in `start`
//! ([`ListenerOptions::bind_when_keyed`]): that bind is what shows Windows Defender Firewall's dialog.
//! Commands arrive on the `mpsc::Receiver<LanCommand>` the loop created (capacity 32).

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};

use crate::base::clock::Clock;
use crate::base::config::{Config, PcSecret};
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{LenientStr, from_json_text, from_object_text, to_js_json};
use crate::base::paths::StatePaths;
use crate::base::seams::{Seams, scaled};
use crate::base::trace::TraceFile;
use crate::base::version::PluginVersion;
use crate::crypto::{SymmetricKey, b64, blob, kdf, random_bytes};
use crate::lan::answers::{AnswerStore, PutOutcome};
use crate::wire::relay::RelayClient;

use super::frames::{FrameStore, FrameStoreOptions, pairing_fingerprint};
use super::guard::{
    Admission, Limits, Loudness, Noise, PeerClass, Refusal, RejectLog, ReplayError, SeenNonces,
    SharedAdmission, Slot, Suppressed, TRACE_WINDOW_MS, attached_subnets, classify_peer,
};
use super::ops::{self, EchoAuth, LAN_ANSWER_ECHO_DELAY_MS, LanCommand, OpsContext, Reject};
use super::wire::{
    EnvelopeError, LAN_BODY_MAX_BYTES, LAN_ENVELOPE_VERSION, LAN_PATH, LAN_STATE_READ_LIMIT,
    LanStateFile, envelope_is_fresh, is_loopback_address, parse_envelope, parse_lan_state,
};

/// One timer bounds both the idle keep-alive gap and the wait for a request's head (see D41).
pub const LAN_KEEPALIVE: Duration = Duration::from_millis(5_000);
/// Whole-request receive ceiling (slowloris): the body read is bounded by it.
pub const LAN_REQUEST_TIMEOUT: Duration = Duration::from_millis(10_000);

/// The listener's current address, once bound: the port and this LISTENER INSTANCE's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAddress {
    pub port: u16,
    pub lid: String,
}

/// The bound address, `None` while unbound or after stop. The sealed host hint reads it synchronously.
pub type AddressWatch = watch::Receiver<Option<LanAddress>>;

/// The `session-trace.log` writer for the LAN service (`{ts,pid,event:"lan",…}`). Cheap to clone (a path
/// and a clock).
#[derive(Debug, Clone)]
pub struct LanTrace {
    file: TraceFile,
    clock: Clock,
}

impl LanTrace {
    pub fn new(path: PathBuf, clock: Clock) -> Self {
        LanTrace {
            file: TraceFile::new(path),
            clock,
        }
    }

    pub fn write<E: Serialize + ?Sized>(&self, event: &E) {
        self.file.write(self.clock.now(), event);
    }
}

#[derive(Serialize)]
struct TraceReject {
    event: &'static str,
    result: &'static str,
    why: &'static str,
}

/// The one line for a window's silenced rejections and drops (see [`super::guard::RejectLog`]).
#[derive(Serialize)]
struct TraceSummary {
    event: &'static str,
    result: &'static str,
    rejected: u64,
    dropped: u64,
}

#[derive(Serialize)]
struct TraceOk<'a> {
    event: &'static str,
    result: &'static str,
    op: &'a str,
}

#[derive(Serialize)]
struct TraceBound<'a> {
    event: &'static str,
    result: &'static str,
    port: u16,
    lid: &'a str,
    reused: bool,
}

#[derive(Serialize)]
struct TraceResult {
    event: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
}

/// Where the helper's listener binds: `0.0.0.0`, every IPv4 interface. That is the entire point of LAN; the
/// phone learns which addresses to try from the sealed host hint ([`super::hint`]).
const PRODUCTION_HOST: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

/// Windows opens the socket only once the pairing is keyed (NOM-347, LAN on Windows in 2.5.8). Listening on a
/// non-loopback address makes Windows Defender Firewall ask the user, once per program path, whether to allow
/// `nomo.exe`; whatever the answer (Cancel, or any answer from a standard user, leaves block rules), Windows
/// never asks again. So the dialog must come when the user expects it: a few seconds after the QR is scanned,
/// while the pairing page says what it is and to tick Private networks only, or right after a Free→Pro
/// upgrade. Never while unpaired, mid-pairing or free (LAN is Pro), and never at a random later time: one bind
/// attempt per helper, never retried. Until then nothing listens on Windows at all, and nothing needs to: a
/// hold's `answer-poll` reads only from a keyed listener. macOS and Linux bind at start, as they always have.
const PRODUCTION_BIND_WHEN_KEYED: bool = cfg!(windows);

/// The `bind-failed` reason when a Windows helper is not the installed engine ([`refuse_bind`]); `nomo status`
/// says what it means.
pub const LAN_NOT_INSTALLED: &str = "not-installed";

/// Windows: why this helper must never open the LAN socket, or `None`. Only the installed engine
/// (`%LOCALAPPDATA%\Programs\Nomo Desktop\nomo.exe`) binds: its path never changes, so Windows asks about one
/// program once. A helper started from the plugin's own versioned file (no Nomo Desktop, an older installed
/// copy, an update marked bad: `helper::ownership::helper_program`) would make Windows ask again in the middle of
/// a session, after every plugin update; it stays unbound and the phone uses the cloud, until Nomo Desktop replaces
/// it with the installed engine's ([`lan_moves_to`]).
/// `NOMO_TEST_LAN_ANY_EXE=1` (test seam): the spec suite's helpers run from the checkout.
#[cfg(windows)]
fn refuse_bind(seams: &Seams) -> Option<&'static str> {
    if seams.lan_any_exe {
        return None;
    }
    let me = std::env::current_exe().ok();
    let installed = crate::desktop::install::installed(&crate::base::paths::process_env)
        .map(|installed| installed.engine);
    (!runs_installed(me.as_deref(), installed.as_deref())).then_some(LAN_NOT_INSTALLED)
}

/// macOS and Linux bind wherever the helper runs.
#[cfg(not(windows))]
fn refuse_bind(_seams: &Seams) -> Option<&'static str> {
    None
}

/// Is `me` the installed engine? Also compared as canonical paths, so a short `KARRIX~1` folder name or a case
/// difference reads as the same file.
#[cfg(any(windows, test))]
fn runs_installed(me: Option<&std::path::Path>, installed: Option<&std::path::Path>) -> bool {
    let (Some(me), Some(installed)) = (me, installed) else {
        return false;
    };
    me == installed
        || std::fs::canonicalize(me)
            .is_ok_and(|me| std::fs::canonicalize(installed).is_ok_and(|installed| me == installed))
}

/// Windows: should a helper running from `holder` (its program file) give way to one from `engine` (NOM-347
/// L2)? Yes when `engine` is the installed engine and `holder` is not: only the installed engine opens the LAN
/// socket ([`refuse_bind`]), once per helper, so a helper started from the plugin's own file before Nomo Desktop
/// was installed would keep LAN off until it ended. Nomo Desktop asks it as it starts a helper
/// (`desktop::keeper`).
#[cfg(any(windows, test))]
pub(crate) fn lan_moves_to(
    holder: &std::path::Path,
    engine: &std::path::Path,
    installed: Option<&std::path::Path>,
) -> bool {
    runs_installed(Some(engine), installed) && !runs_installed(Some(holder), installed)
}

/// How the listener is set up. [`ListenerOptions::production`] is what the helper uses.
#[derive(Debug, Clone)]
pub struct ListenerOptions {
    /// The production address ([`PRODUCTION_HOST`]): every IPv4 interface; tests bind `127.0.0.1`.
    pub host: Ipv4Addr,
    /// Bind in the first [`LanListener::sync`] that gets a config, not in [`LanListener::start`]
    /// ([`PRODUCTION_BIND_WHEN_KEYED`]: Windows only).
    pub bind_when_keyed: bool,
    /// Why that deferred bind must not happen at all ([`refuse_bind`]): the first keyed `sync` traces it as
    /// `bind-failed` instead of binding.
    pub refuse_bind: Option<&'static str>,
    /// `<CC_DIR>/lan.json`.
    pub state_path: PathBuf,
    pub trace: LanTrace,
    pub clock: Clock,
    /// The answer echo's delay (5000 ms × `NOMO_TIME_SCALE`).
    pub echo_delay: Duration,
    pub keepalive: Duration,
    pub request_timeout: Duration,
    pub frames: FrameStoreOptions,
    /// Connection ceilings ([`Limits::PRODUCTION`]).
    pub limits: Limits,
}

impl ListenerOptions {
    /// The helper's listener: every interface, the state dir's `lan.json` and `sessions/`, CC's own
    /// `cc_sessions_dir` (`$HOME/.claude/sessions`; `None` when HOME is unknown), the seams' clock and
    /// time scale.
    pub fn production(paths: &StatePaths, seams: &Seams, cc_sessions_dir: Option<PathBuf>) -> Self {
        let echo_ms = scaled(LAN_ANSWER_ECHO_DELAY_MS, seams.time_scale);
        ListenerOptions {
            host: PRODUCTION_HOST,
            bind_when_keyed: PRODUCTION_BIND_WHEN_KEYED,
            refuse_bind: refuse_bind(seams),
            state_path: paths.lan_json(),
            trace: LanTrace::new(paths.session_trace(), seams.clock),
            clock: seams.clock,
            echo_delay: Duration::from_secs_f64(echo_ms / 1000.0),
            keepalive: LAN_KEEPALIVE,
            request_timeout: LAN_REQUEST_TIMEOUT,
            limits: Limits::PRODUCTION,
            frames: FrameStoreOptions {
                gate: seams.lan_gates.clone(),
                ..FrameStoreOptions::new(
                    paths.sessions_dir(),
                    cc_sessions_dir,
                    seams.time_scale,
                    seams.clock,
                )
            },
        }
    }
}

/// `$HOME/.claude/sessions`, CC's own per-process session files (undocumented, unversioned).
pub fn cc_sessions_dir(home: Option<&str>) -> Option<PathBuf> {
    home.filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".claude/sessions"))
}

/// The live sinks and handles the listener is wired to.
#[derive(Debug)]
pub struct ListenerDeps {
    /// The helper's one answer store (shared with the in-process Codex relay).
    pub answers: AnswerStore,
    /// The run loop's command channel (capacity 32): `try_send`, dropped when full.
    pub commands: mpsc::Sender<LanCommand>,
    /// The helper's HTTP client, for the answer echo.
    pub relay: RelayClient,
}

/// The key every request of one pairing opens under, and the outer nonces seen under it. A rotation
/// publishes a NEW epoch, which is how the seen-set is cleared on key rotation (the old nonces were
/// sealed under a key that no longer opens anything, and keeping them would only shrink the live window).
/// The SAME key coming back (unpaired or free mode for a sweep, then paired again) gets its own set back
/// (NOM-265): a fresh one re-admitted, for the rest of its freshness window, every request captured
/// before.
struct Epoch {
    key: SymmetricKey,
    /// The pairing this key belongs to, as the frame store numbers it: every store read a request makes
    /// is scoped to it (TR-74, TR-101).
    scope: ops::RequestScope,
    /// The outer nonces seen under this key. Contended by nothing: the helper runtime is one thread, and
    /// the lock is held for a lookup+insert, never across an `.await`; it exists only because request tasks
    /// are spawned (`Send`). Shared only with [`LanListener::seen_for`], which keeps it for the key's return.
    seen: Arc<Mutex<SeenNonces>>,
}

/// Everything a request task reads.
struct Ctx {
    epoch: watch::Receiver<Option<Arc<Epoch>>>,
    ops: OpsContext,
    request_timeout: Duration,
    /// The trace budget for rejections and dropped connections. Contended by nothing (one thread, held for
    /// a counter update); a `Mutex` only because request tasks are spawned.
    log: Mutex<RejectLog>,
    /// A random key no request is sealed under: while unpaired, a body is opened under it anyway, so the
    /// `unpaired` rejection costs the same AES-GCM work as a `decrypt` one and its timing tells a prober
    /// nothing a `decrypt` would not (review I4). `None` only if the OS random source failed, when no
    /// pairing could work either.
    decoy: Option<SymmetricKey>,
}

impl Ctx {
    /// Account for one rejection or drop: the previous window's summary first when one is due, then this
    /// event's own `line` while the window's budget lasts.
    fn trace_noise<E: Serialize>(&self, noise: Noise, line: &E) {
        let now = self.ops.clock.now().0;
        let Loudness {
            line: loud,
            summary,
        } = self
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note(noise, now);
        if let Some(summary) = summary {
            self.trace_summary(summary);
        }
        if loud {
            self.ops.trace.write(line);
        }
    }

    fn trace_summary(&self, s: Suppressed) {
        self.ops.trace.write(&TraceSummary {
            event: "lan",
            result: "reject-summary",
            rejected: s.rejected,
            dropped: s.dropped,
        });
    }
}

/// The handle the run loop holds.
#[derive(Debug)]
pub struct LanListener {
    frames: FrameStore,
    answers: AnswerStore,
    epoch: watch::Sender<Option<Arc<Epoch>>>,
    epoch_memo: Option<[u8; 32]>,
    /// The last key's fingerprint and its replay set, kept while the key is away (`sync(None)`). BOUND:
    /// one set, replaced when another key arrives.
    seen_for: Option<([u8; 32], Arc<Mutex<SeenNonces>>)>,
    auth: watch::Sender<Option<Arc<EchoAuth>>>,
    address: watch::Sender<Option<LanAddress>>,
    /// True once the bind attempt has settled (bound or failed).
    settled: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
    /// The bind still to come ([`ListenerOptions::bind_when_keyed`]), taken by the first keyed `sync`.
    unbound: Option<Unbound>,
}

/// What a deferred bind needs: the options and the request context, kept until the pairing is keyed.
struct Unbound {
    options: ListenerOptions,
    ctx: Arc<Ctx>,
}

impl std::fmt::Debug for Unbound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unbound")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Epoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Epoch(<redacted>)")
    }
}

impl LanListener {
    /// Create the listener and bind it (on the caller's stack, see [`bind`]; nothing in the sweep ever waits
    /// on a socket), or, with [`ListenerOptions::bind_when_keyed`], leave the bind to the first keyed
    /// [`LanListener::sync`]. The frame store's watchers are armed now either way, so the phone's very first
    /// request is answered from a warm map. Must be called inside the helper's runtime.
    pub fn start(options: ListenerOptions, deps: ListenerDeps) -> LanListener {
        let frames = FrameStore::spawn(options.frames.clone());
        let (epoch_tx, epoch_rx) = watch::channel(None);
        let (auth_tx, auth_rx) = watch::channel(None);
        let (address_tx, address_rx) = watch::channel(None);
        let ctx = Arc::new(Ctx {
            epoch: epoch_rx,
            ops: OpsContext {
                answers: deps.answers.share(),
                commands: deps.commands,
                frames: frames.client(),
                address: address_rx,
                auth: auth_rx,
                relay: deps.relay,
                version: PluginVersion::current(),
                echo_delay: options.echo_delay,
                clock: options.clock,
                trace: options.trace.clone(),
            },
            request_timeout: options.request_timeout,
            log: Mutex::new(RejectLog::default()),
            decoy: random_bytes::<{ SymmetricKey::LEN }>()
                .ok()
                .and_then(|b| SymmetricKey::from_slice(&b).ok()),
        });
        let mut listener = LanListener {
            frames,
            answers: deps.answers,
            epoch: epoch_tx,
            epoch_memo: None,
            seen_for: None,
            auth: auth_tx,
            address: address_tx,
            settled: watch::Sender::new(false),
            task: None,
            unbound: None,
        };
        let unbound = Unbound { options, ctx };
        if unbound.options.bind_when_keyed {
            listener.unbound = Some(unbound);
        } else {
            listener.open(unbound);
        }
        listener
    }

    /// Bind, publish the address and start accepting. Called once per listener.
    fn open(&mut self, Unbound { options, ctx }: Unbound) {
        let bound = bind(&options);
        self.settled.send_replace(true);
        self.task = bound.map(|(socket, addr)| {
            self.address.send_replace(Some(addr));
            tokio::spawn(accept_loop(options, ctx, socket))
        });
    }

    /// Every sweep, with the LAN-gated config (`None` = unpaired or any free-mode marker → every request
    /// is the opaque 400 `unpaired`). Re-points the frame store and reconciles it (not awaited); derives
    /// `K_lan` only when `pairingId | key` changed (HKDF is microseconds, so the new key is in place before
    /// this returns and no request can race it). Never blocks, never fails.
    pub fn sync(&mut self, config: Option<&Config>) {
        // ORDER (TR-74, TR-101): the store is re-pointed FIRST, under a new generation, and only then does
        // the new key go live, stamped with that generation. The store catches up with a pending re-point
        // before it answers any query, and answers a query only for its own generation, so nothing is
        // served under the new key from the old pairing's map (nor the reverse).
        let generation = self
            .frames
            .sync(config.map(|c| (&c.pairing_id, &c.e2e_key)));
        let memo = config.map(|c| pairing_fingerprint(&c.pairing_id, &c.e2e_key));
        if memo != self.epoch_memo {
            self.epoch_memo = memo;
            let epoch = config.zip(memo).and_then(|(c, fingerprint)| {
                let key = kdf::derive_lan_key(&c.e2e_key, c.pairing_id.as_str()).ok()?;
                let seen = match &self.seen_for {
                    Some((known, seen)) if *known == fingerprint => Arc::clone(seen),
                    _ => {
                        let seen = Arc::new(Mutex::new(SeenNonces::new()));
                        self.seen_for = Some((fingerprint, Arc::clone(&seen)));
                        seen
                    }
                };
                Some(Arc::new(Epoch {
                    key,
                    scope: ops::RequestScope {
                        generation,
                        pairing_id: c.pairing_id.clone(),
                    },
                    seen,
                }))
            });
            self.epoch.send_replace(epoch);
        }
        // Compared field by field against the credentials already published, so the PC secret is never
        // copied into a scratch `String` (review I2: the old memo hashed `url|pairing|secret` built with
        // `format!`, leaving the secret in a freed heap buffer every sweep). Both sides are local copies,
        // but a secret is compared in constant time all the same (RUST-STYLE 6).
        let unchanged = match (self.auth.borrow().as_deref(), config) {
            (None, None) => true,
            (Some(a), Some(c)) => {
                a.url == c.url
                    && a.pairing_id == c.pairing_id
                    && bool::from(
                        a.pc_secret
                            .expose()
                            .as_bytes()
                            .ct_eq(c.pc_secret.expose().as_bytes()),
                    )
            }
            _ => false,
        };
        if !unchanged {
            self.auth.send_replace(config.map(|c| {
                Arc::new(EchoAuth {
                    url: c.url.clone(),
                    pairing_id: c.pairing_id.clone(),
                    pc_secret: PcSecret::new(c.pc_secret.expose()),
                })
            }));
        }
        // Last, so the key is already live when the socket opens; no request can slip in between, since the
        // helper's runtime is one thread and nothing here awaits. Bound on the caller's stack, so this
        // sweep's POSTs already carry the host hint (BS-TR-44).
        if config.is_some()
            && let Some(unbound) = self.unbound.take()
        {
            match unbound.options.refuse_bind {
                Some(why) => {
                    unbound.options.trace.write(&TraceResult {
                        event: "lan",
                        result: "bind-failed",
                        why: Some(why),
                    });
                    self.settled.send_replace(true);
                }
                None => self.open(unbound),
            }
        }
    }

    /// The bound address, `None` while unbound, after a failed bind, or after stop.
    pub fn address(&self) -> Option<LanAddress> {
        self.address.borrow().clone()
    }

    /// A receiver of the bound address, for the sealed host hint.
    pub fn address_watch(&self) -> AddressWatch {
        self.address.subscribe()
    }

    /// Resolves once the bind attempt has SETTLED (bound or failed); a deferred bind settles in the first
    /// keyed `sync`. Tests and diagnostics only: the run loop never waits on it.
    pub async fn ready(&self) -> Option<LanAddress> {
        let mut settled = self.settled.subscribe();
        let _ = settled.wait_for(|s| *s).await;
        self.address()
    }

    /// `lanAnswerStore.put`: true only when this answer was newly stored (first writer wins). For the
    /// run loop's TUI-picker release, which fires its own immediate resolve.
    pub fn store_answer(&self, request_id: &str, answer_blob: &str, now_ms: i64) -> bool {
        self.answers.put(
            request_id,
            answer_blob,
            crate::base::clock::UnixMillis(now_ms),
        ) == PutOutcome::Stored
    }

    /// Tear down: the frame store FIRST (it answers every held long-poll, so no response is still parked
    /// on a socket about to go), then every connection and the listening socket (the accept task owns
    /// both; aborting it drops them). A bind still to come never happens. Idempotent.
    pub fn stop(&mut self) {
        self.unbound = None;
        self.frames.stop();
        self.address.send_replace(None);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for LanListener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A listener-instance id: a random UUID v4 (`crypto.randomUUID()`), opaque to everyone.
fn new_lid() -> Option<String> {
    let mut b = random_bytes::<16>().ok()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = crate::crypto::hex(&b);
    Some(format!(
        "{}-{}-{}-{}-{}",
        h.get(0..8)?,
        h.get(8..12)?,
        h.get(12..16)?,
        h.get(16..20)?,
        h.get(20..32)?
    ))
}

/// Bind, preferring the persisted port so a phone's cached endpoint survives a helper restart; a failed
/// re-bind falls back to an ephemeral port. Never fatal.
///
/// THE PORT IS REUSED; THE LID NEVER IS. The port is the ENDPOINT; the `lid` is the LISTENER INSTANCE, and
/// its contract is "a changed lid tells the phone everything you cached about this endpoint is void". After
/// a restart everything it cached IS void (both counters and both maps start again at zero); re-serving the
/// old lid made a phone keep a DEAD instance's v2 cursor, so it never got the complete map that alone may
/// seed LAN ownership (2026-08-03). A new process is a new lid, and the rotation is persisted.
/// Bind on the caller's stack, as node's `server.listen` does (its bind is synchronous; only the callback
/// waits a tick): the helper's first watchdog POST must already see the bound address, or the host hint
/// misses the first POST after bind (BS-TR-44). A bind is a couple of syscalls plus `lan.json`'s atomic
/// write, never a wait on the network.
fn bind(options: &ListenerOptions) -> Option<(TcpListener, LanAddress)> {
    let trace = &options.trace;
    let persisted = fsx::read_limited(&options.state_path, LAN_STATE_READ_LIMIT)
        .ok()
        .and_then(|t| parse_lan_state(&t));
    let mut reused = false;
    let mut socket = None;
    if let Some(state) = persisted
        && let Some(s) = bind_std((options.host, state.port))
    {
        reused = true;
        socket = Some(s);
    }
    if socket.is_none() {
        socket = bind_std((options.host, 0));
    }
    let Some(socket) = socket else {
        trace.write(&TraceResult {
            event: "lan",
            result: "bind-failed",
            why: None,
        });
        return None;
    };
    let port = socket.local_addr().map_or(0, |a| a.port());
    if port == 0 {
        trace.write(&TraceResult {
            event: "lan",
            result: "bind-failed",
            why: Some("no-port"),
        });
        return None;
    }
    let Some(lid) = new_lid() else {
        trace.write(&TraceResult {
            event: "lan",
            result: "bind-failed",
            why: None,
        });
        return None;
    };
    let state = LanStateFile {
        port,
        lid: &lid,
        created_at: options.clock.now().0,
    };
    let written = to_js_json(&state).is_ok_and(|text| {
        fsx::atomic_write(&options.state_path, text.as_bytes(), Some(MODE_OWNER_ONLY)).is_ok()
    });
    if !written {
        // The port and lid still hold for THIS run; only their persistence is lost.
        trace.write(&TraceResult {
            event: "lan",
            result: "state-write-failed",
            why: None,
        });
    }
    trace.write(&TraceBound {
        event: "lan",
        result: "bound",
        port,
        lid: &lid,
        reused,
    });
    Some((socket, LanAddress { port, lid }))
}

/// A std bind turned into a tokio listener (needs the runtime, which `start` runs inside).
fn bind_std(addr: (Ipv4Addr, u16)) -> Option<TcpListener> {
    let socket = std::net::TcpListener::bind(addr).ok()?;
    socket.set_nonblocking(true).ok()?;
    TcpListener::from_std(socket).ok()
}

#[derive(Serialize)]
struct TraceDrop {
    event: &'static str,
    result: &'static str,
    why: &'static str,
}

/// Admit a fresh connection (with the task of the connection it evicted, if any), or say why it is
/// dropped unread: a peer that is not on a local network (`peer`, plan D81), or a full connection budget
/// (`full`: its address, or a class full of authenticated connections).
fn admit(
    admission: &SharedAdmission,
    peer: IpAddr,
) -> Result<(PeerClass, Slot, Option<AbortHandle>), &'static str> {
    let class = classify_peer(peer, attached_subnets).ok_or("peer")?;
    let (slot, evicted) = Slot::take(admission, peer, class).map_err(|r| match r {
        Refusal::PerPeer | Refusal::Full => "full",
    })?;
    Ok((class, slot, evicted))
}

async fn accept_loop(options: ListenerOptions, ctx: Arc<Ctx>, socket: TcpListener) {
    // Every connection is a task in this set: aborting this task drops the set, which aborts them all.
    let mut connections: JoinSet<()> = JoinSet::new();
    let admission: SharedAdmission = Arc::new(Mutex::new(Admission::new(options.limits)));
    // Reports the last window of a flood even when nothing follows it.
    let mut minute = tokio::time::interval(Duration::from_millis(TRACE_WINDOW_MS.unsigned_abs()));
    minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        while connections.try_join_next().is_some() {}
        let accepted = tokio::select! {
            accepted = socket.accept() => accepted,
            _ = minute.tick() => {
                let due = ctx.log.lock().unwrap_or_else(PoisonError::into_inner).flush(ctx.ops.clock.now().0);
                if let Some(summary) = due {
                    ctx.trace_summary(summary);
                }
                continue;
            }
        };
        let Ok((stream, peer)) = accepted else {
            // Out of descriptors or a transient accept error: back off instead of spinning.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        // Refused BEFORE a byte is read or a task is spawned: dropping the stream closes it.
        let (class, slot, evicted) = match admit(&admission, peer.ip()) {
            Ok(admitted) => admitted,
            Err(why) => {
                drop(stream);
                ctx.trace_noise(
                    Noise::Dropped,
                    &TraceDrop {
                        event: "lan",
                        result: "drop",
                        why,
                    },
                );
                continue;
            }
        };
        if let Some(evicted) = evicted {
            // An unauthenticated connection gave its place to this one (guard.rs, NOM-264).
            evicted.abort();
            ctx.trace_noise(
                Noise::Dropped,
                &TraceDrop {
                    event: "lan",
                    result: "drop",
                    why: "evicted",
                },
            );
        }
        let ctx = Arc::clone(&ctx);
        let keepalive = options.keepalive;
        // Shared by the connection task (its life) and each request (which marks it authenticated); the
        // place is given back when the last of them drops, however the task ends.
        let slot = Arc::new(slot);
        let served = Arc::clone(&slot);
        let task = connections.spawn(async move {
            let service = hyper::service::service_fn(move |req| {
                let ctx = Arc::clone(&ctx);
                let slot = Arc::clone(&served);
                async move { Ok::<_, Infallible>(handle(&ctx, peer, class, &slot, req).await) }
            });
            let mut http = hyper::server::conn::http1::Builder::new();
            // The read buffer is capped before any key check (NOM-266): hyper's default lets a stranger
            // park about 417 KB per connection in a header block; a phone's request head is a few hundred
            // bytes, and its body is streamed under its own cap.
            http.timer(TokioTimer::new())
                .keep_alive(true)
                .header_read_timeout(keepalive)
                .max_buf_size(16 * 1024);
            // A connection error (reset, header timeout, malformed request) ends that connection only.
            let _ = http.serve_connection(TokioIo::new(stream), service).await;
        });
        slot.serve_with(task);
    }
}

fn respond(status: StatusCode, body: String) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    headers.insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

/// One request. Every rejection is the same `400 {}` and CLOSES the connection (a keep-alive connection
/// cannot be used to send junk forever, review F1); the reason goes to the trace only, within the trace
/// budget.
async fn handle(
    ctx: &Ctx,
    peer: SocketAddr,
    class: PeerClass,
    slot: &Slot,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    match serve(ctx, peer, class, slot, req).await {
        Ok((sealed, op)) => {
            ctx.ops.trace.write(&TraceOk {
                event: "lan",
                result: "ok",
                op: &op,
            });
            respond(StatusCode::OK, sealed)
        }
        Err(why) => {
            if let Some(why) = why {
                ctx.trace_noise(
                    Noise::Rejected,
                    &TraceReject {
                        event: "lan",
                        result: "reject",
                        why: why.as_str(),
                    },
                );
            }
            let mut response = respond(StatusCode::BAD_REQUEST, String::from("{}"));
            response.headers_mut().insert(
                hyper::header::CONNECTION,
                hyper::header::HeaderValue::from_static("close"),
            );
            response
        }
    }
}

#[derive(Deserialize)]
struct Outer<'a> {
    #[serde(borrow, default)]
    p: LenientStr<'a>,
}

#[derive(Serialize)]
struct SealedReply<'a> {
    v: u8,
    #[serde(rename = "reqNonce")]
    req_nonce: &'a str,
    ts: i64,
    payload: &'a RawValue,
}

#[derive(Serialize)]
struct Wrapped<'a> {
    p: &'a str,
}

/// The outer body (TR-69): a JSON object with a non-empty string `p` (`json` when it is not JSON at all,
/// `shape` otherwise). Pure; also what the `lan_request` fuzz target drives.
///
/// # Errors
///
/// [`Reject::Json`] or [`Reject::Shape`].
pub fn read_outer(raw: &str) -> Result<String, Reject> {
    let mut scratch = None;
    let Some(outer) = from_object_text::<Outer<'_>>(raw, &mut scratch) else {
        let mut probe = None;
        return Err(
            if from_json_text::<serde::de::IgnoredAny>(raw, &mut probe).is_some() {
                Reject::Shape
            } else {
                Reject::Json
            },
        );
    };
    outer.p.non_empty().map(str::to_owned).ok_or(Reject::Shape)
}

/// Open `p` under `K_lan`: the plaintext, decoded as `TextDecoder` does. Pure.
///
/// # Errors
///
/// [`Reject::Decrypt`] for anything the GCM tag refuses.
pub fn open_inner(key: &SymmetricKey, p: &str) -> Result<String, Reject> {
    let plain = blob::open(key, p).map_err(|_| Reject::Decrypt)?;
    Ok(String::from_utf8_lossy(&plain).into_owned())
}

/// The request path: the `{"p":…}` response body and the op name, or the reject reason (`None` for an
/// unexpected failure, answered like every other rejection and not traced, as TypeScript's catch-all).
async fn serve(
    ctx: &Ctx,
    peer: SocketAddr,
    class: PeerClass,
    slot: &Slot,
    req: Request<Incoming>,
) -> Result<(String, String), Option<Reject>> {
    if !req.method().as_str().eq_ignore_ascii_case("POST") {
        return Err(Some(Reject::Method));
    }
    let uri = req.uri();
    if uri.scheme().is_some() || uri.authority().is_some() || uri.path() != LAN_PATH {
        return Err(Some(Reject::Path));
    }
    let body = req.into_body();
    // Content-Length first: refused before a single byte is buffered.
    if body
        .size_hint()
        .exact()
        .is_some_and(|n| n > LAN_BODY_MAX_BYTES as u64)
    {
        return Err(Some(Reject::BodySize));
    }
    let collected = tokio::time::timeout(
        ctx.request_timeout,
        Limited::new(body, LAN_BODY_MAX_BYTES).collect(),
    )
    .await;
    let bytes = match collected {
        Ok(Ok(c)) => c.to_bytes(),
        // Over the cap, a transport error, or a body slower than the request ceiling.
        _ => return Err(Some(Reject::BodySize)),
    };
    let raw = String::from_utf8_lossy(&bytes);

    let p = read_outer(&raw).map_err(Some)?;
    let Some(epoch) = ctx.epoch.borrow().clone() else {
        if let Some(decoy) = &ctx.decoy {
            let _ = open_inner(decoy, &p);
        }
        return Err(Some(Reject::Unpaired));
    };
    let plain = open_inner(&epoch.key, &p).map_err(Some)?;
    let mut scratch = None;
    let envelope = parse_envelope(&plain, &mut scratch).map_err(|e| {
        Some(match e {
            EnvelopeError::NotJson => Reject::Decrypt,
            EnvelopeError::Shape => Reject::Envelope,
        })
    })?;
    let now = ctx.ops.clock.now();
    if !envelope_is_fresh(envelope.op, envelope.ts, now) {
        return Err(Some(Reject::Stale));
    }
    // Remembered BEFORE dispatch: a later payload rejection still consumes the nonce.
    epoch
        .seen
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remember(class, envelope.op, &envelope.nonce, envelope.ts, now.0)
        .map_err(|e| {
            Some(match e {
                ReplayError::Seen => Reject::Replay,
                ReplayError::Full => Reject::ReplayFull,
            })
        })?;

    // Authenticated from here on: everything below answers SEALED, and the connection keeps its place.
    slot.authenticated();
    let peer_is_loopback = is_loopback_address(&peer.ip().to_string());
    let payload = ops::dispatch(&ctx.ops, &envelope, peer_is_loopback, &epoch.scope)
        .await
        .map_err(Some)?;
    let payload = RawValue::from_string(payload).map_err(|_| None)?;
    let reply = to_js_json(&SealedReply {
        v: LAN_ENVELOPE_VERSION,
        req_nonce: &envelope.nonce,
        ts: ctx.ops.clock.now().0,
        payload: &payload,
    })
    .map_err(|_| None)?;
    // Sealed under the key captured before any wait, so a re-pair landing mid-hold cannot seal the answer
    // under a key this caller doesn't have.
    let sealed = blob::seal(&epoch.key, reply.as_bytes()).map_err(|_| None)?;
    let body = to_js_json(&Wrapped { p: &sealed }).map_err(|_| None)?;
    Ok((body, envelope.op_name.into_owned()))
}

/// Seal a request envelope the way the iOS `CCLanClient` does (tests, fuzzing and the loopback poller's
/// shape). Exposed for the integration tests and fuzz targets only.
#[doc(hidden)]
pub fn seal_request_for_tests(key: &SymmetricKey, inner_json: &str) -> Option<String> {
    let sealed = blob::seal(key, inner_json.as_bytes()).ok()?;
    to_js_json(&Wrapped { p: &sealed }).ok()
}

/// A fresh 16-byte nonce as the phone draws it (b64url).
#[doc(hidden)]
pub fn nonce_for_tests() -> String {
    random_bytes::<16>().map_or_else(|_| String::new(), |b| b64::encode_url(&b))
}

#[cfg(test)]
// Unix only for now: the listener's tests assert Unix file modes.
#[cfg(unix)]
mod tests;

#[cfg(test)]
mod production_tests {
    use super::*;
    use crate::base::config::parse_config;
    use crate::base::fsx::testdir::TestDir;

    /// The helper listens on every IPv4 interface everywhere; only Windows waits for a keyed pairing to
    /// open the socket (the firewall dialog, NOM-347).
    #[test]
    fn the_production_listener_binds_every_interface_and_waits_for_a_key_on_windows_only() {
        let dir = TestDir::new("lan-production-host");
        let paths = StatePaths::at(dir.path());
        let seams = Seams::from_env(&|_: &str| None);
        let options = ListenerOptions::production(&paths, &seams, None);
        assert_eq!(options.host, Ipv4Addr::UNSPECIFIED);
        assert_eq!(options.bind_when_keyed, cfg!(windows));
        // A test binary is never the installed engine.
        let refused = if cfg!(windows) {
            Some(LAN_NOT_INSTALLED)
        } else {
            None
        };
        assert_eq!(options.refuse_bind, refused);
    }

    /// Only the installed engine's own path binds on Windows; anything else (the plugin's versioned file, an
    /// unknown path, no install) stays unbound.
    #[test]
    fn only_the_installed_engine_opens_the_socket() {
        let dir = TestDir::new("lan-installed-engine");
        let installed = dir.path().join("Nomo Desktop").join("nomo.exe");
        let plugin = dir.path().join("plugin").join("bin").join("nomo-hook.exe");
        for file in [&installed, &plugin] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"engine").unwrap();
        }
        let roundabout = dir
            .path()
            .join("plugin")
            .join("..")
            .join("Nomo Desktop")
            .join("nomo.exe");
        assert!(runs_installed(Some(&installed), Some(&installed)));
        assert!(
            runs_installed(Some(&roundabout), Some(&installed)),
            "the same file by another spelling"
        );
        assert!(!runs_installed(Some(&plugin), Some(&installed)));
        assert!(
            !runs_installed(Some(&plugin), None),
            "no Nomo Desktop installed"
        );
        assert!(!runs_installed(None, Some(&installed)));
        // Nomo Desktop replaces the plugin's helper with the installed engine's (L2), and never the reverse.
        assert!(lan_moves_to(&plugin, &installed, Some(&installed)));
        assert!(!lan_moves_to(&roundabout, &installed, Some(&installed)));
        assert!(!lan_moves_to(&installed, &plugin, Some(&installed)));
        assert!(
            !lan_moves_to(&plugin, &installed, None),
            "no Nomo Desktop installed"
        );
    }

    fn deferred(dir: &TestDir) -> ListenerOptions {
        let paths = StatePaths::at(dir.path());
        let clock = Clock::real();
        let mut frames = FrameStoreOptions::new(paths.sessions_dir(), None, 1.0, clock);
        frames.watch = false;
        ListenerOptions {
            // Loopback in a test: the deferral is what is under test, not the address.
            host: Ipv4Addr::LOCALHOST,
            bind_when_keyed: true,
            refuse_bind: None,
            state_path: paths.lan_json(),
            trace: LanTrace::new(paths.session_trace(), clock),
            clock,
            echo_delay: Duration::from_millis(20),
            keepalive: LAN_KEEPALIVE,
            request_timeout: LAN_REQUEST_TIMEOUT,
            frames,
            limits: Limits::PRODUCTION,
        }
    }

    fn start(options: ListenerOptions) -> LanListener {
        LanListener::start(
            options,
            ListenerDeps {
                answers: AnswerStore::default(),
                commands: mpsc::channel(32).0,
                relay: RelayClient::new().unwrap(),
            },
        )
    }

    fn config() -> Config {
        parse_config(&format!(
            r#"{{"url":"http://127.0.0.1:9","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"secret","e2eKeyB64":"{}"}}"#,
            b64::encode_url(&[7; 32])
        ))
        .unwrap()
    }

    /// A deferred listener holds no socket and writes no lan.json until a sweep brings a key; then it binds
    /// once and keeps the socket when the key goes away (unpaired again: the opaque 400s, as on the Mac).
    #[tokio::test(flavor = "current_thread")]
    async fn a_deferred_listener_binds_on_the_first_keyed_sync_and_only_then() {
        let dir = TestDir::new("lan-deferred");
        let lan_json = StatePaths::at(dir.path()).lan_json();
        let mut listener = start(deferred(&dir));
        listener.sync(None);
        assert_eq!(listener.address(), None);
        assert!(!lan_json.exists());

        let cfg = config();
        listener.sync(Some(&cfg));
        let bound = listener.address().unwrap();
        assert_eq!(listener.ready().await, Some(bound.clone()));
        assert!(lan_json.exists());
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", bound.port))
                .await
                .is_ok()
        );

        // Unpaired, then keyed again: the same socket, never a second bind.
        listener.sync(None);
        listener.sync(Some(&cfg));
        assert_eq!(listener.address(), Some(bound));
        let trace = std::fs::read_to_string(StatePaths::at(dir.path()).session_trace()).unwrap();
        assert_eq!(trace.matches(r#""result":"bound""#).count(), 1, "{trace}");
        listener.stop();
        assert_eq!(listener.address(), None);
    }

    /// Not the installed engine: the first keyed sync traces why, once, and never binds.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_deferred_listener_never_binds_and_says_why_once() {
        let dir = TestDir::new("lan-deferred-refused");
        let mut listener = start(ListenerOptions {
            refuse_bind: Some(LAN_NOT_INSTALLED),
            ..deferred(&dir)
        });
        let cfg = config();
        listener.sync(Some(&cfg));
        listener.sync(None);
        listener.sync(Some(&cfg));
        assert_eq!(listener.ready().await, None);
        assert!(!StatePaths::at(dir.path()).lan_json().exists());
        let trace = std::fs::read_to_string(StatePaths::at(dir.path()).session_trace()).unwrap();
        assert_eq!(
            trace.matches(r#""why":"not-installed""#).count(),
            1,
            "{trace}"
        );
        assert!(!trace.contains(r#""result":"bound""#), "{trace}");
        listener.stop();
    }

    /// Stopped before any key arrived (a teardown while free or unpaired): it never binds afterwards.
    #[tokio::test(flavor = "current_thread")]
    async fn a_stopped_deferred_listener_never_binds() {
        let dir = TestDir::new("lan-deferred-stop");
        let mut listener = start(deferred(&dir));
        listener.stop();
        listener.sync(Some(&config()));
        assert_eq!(listener.address(), None);
        assert!(!StatePaths::at(dir.path()).lan_json().exists());
    }
}
