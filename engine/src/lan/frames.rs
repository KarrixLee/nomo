//! The Mac→phone status feed behind the LAN listener's `frames` and `state` ops (`core/lan-frames.ts`,
//! TR-93..102), plus the `read` op's fresh disk read.
//!
//! WHAT IT IS: an in-memory, per-pairing map of "the latest state of every live session", stamped with a
//! monotonic counter, plus the long-poll waiters the phone parks on. While the app is foregrounded with a
//! live LAN link it holds a `{op:"frames"|"state", sinceSeq, waitMs}` request open here, so a session
//! change reaches the UI in ~100 ms instead of on the next 3 s worker poll. The worker path is untouched
//! and stays canonical.
//!
//! A STATE-SYNC MODEL, NOT AN EVENT LOG. Each change OVERWRITES its session's entry and takes the next
//! counter value; a response carries at most one frame per session (its latest). A burst of three tool
//! events inside a debounce window costs the phone one frame, and nothing is ever queued or replayed.
//!
//! THE COUNTER AND THE MAP ARE IN-MEMORY, deliberately: rebuilt from the session store whenever the helper
//! starts, so a restart restarts the counter at 0, which is why a phone holding a stale HIGH `sinceSeq` is
//! answered with the FULL current map, and why every response carries the listener instance id (`lid`).
//!
//! THE DATA FEED: a directory watcher (base/watch.rs: kqueue on macOS, inotify elsewhere) on `<CC_DIR>/sessions` and on CC's own
//! `$HOME/.claude/sessions`, debounced 100 ms, with the helper's ~5 s sweep calling
//! [`FrameStore::sync`] (which reconciles) as the safety net: the watcher is lossy and treated as an
//! optimisation. The hook processes that author these records are SEPARATE, short-lived processes with no
//! IPC to the helper, so the on-disk store is the only shared surface. Passes are serialised; a watcher
//! that is missing (a directory that did not exist yet) is re-armed after every pass.
//!
//! PRIVACY: a v1 frame's `blob` is copied VERBATIM out of the record (sealed under the pairing e2eKey,
//! never opened here). LAN STATUS v2 (`state`) serves the Mac's COMPUTED DISPLAY STATE
//! ([`crate::session::state`]) as complete snapshots; it holds the pairing e2eKey only to SEAL the
//! plaintexts the MAC ITSELF AUTHORS (a `done` record CC says is still busy, a `working` record CC says
//! finished). This daemon is one of the two ENDPOINTS and has held that key since pairing; nothing here
//! crosses the worker. The two feeds share one directory read, one liveness probe per pid, one debounce
//! and one reconcile, and keep SEPARATE maps, cursors and waiter lists: v1 must stay byte-identical for
//! as long as an old app build can be pointed at a fresh plugin.
//!
//! `read` is the one deliberate exception to "only ciphertext": the unabridged plan / permission copy the
//! hook teed onto the 0600 record is served PLAINTEXT inside the listener's `K_lan` outer seal (E2E between
//! this Mac and the phone; there is no blind relay in the middle). It is a fresh disk read, never cached.
//!
//! RUNTIME SHAPE: one actor task owns the [`Store`]; the IO half of a pass ([`gather`]) runs on
//! `spawn_blocking` and returns plain facts; the pure half ([`Store::apply`]) folds them in. Request
//! handlers talk to the actor through a [`FrameClient`] (a bounded query channel); a long-poll's reply
//! sender is parked in the actor's waiter list.
//!
//! How the listener drives it: [`FrameStore::spawn`] at start (arms the watchers), [`FrameStore::sync`]
//! every sweep (re-points the pairing and reconciles; never blocks), [`FrameStore::stop`] first at
//! teardown (answers every held poll).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde::Serialize;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::agents::Agent;
use crate::base::clock::{Clock, UnixMillis};
use crate::base::config::PairingId;
use crate::base::fsx;
use crate::base::json::{JsonObject, parse_object, set_key, to_js_json};
use crate::base::procs::{self, Pid};
use crate::base::seams::scaled;
use crate::crypto::{SymmetricKey, blob, kdf};
use crate::session::SessionId;
use crate::session::marker::{
    DECISION_HOLD_SUFFIX, HoldMarker, parse_hold, read_decision_hold_text,
};
use crate::session::record::Record;
use crate::session::state::{
    AgentWire, CC_SESSION_FILE_READ_LIMIT, CcSessionFile, Correctives, SessionStateInput,
    StateBlob, Why, compute_session_state, parse_cc_session_file,
};
use crate::wire::blob::record_full_text_is_complete;
use crate::wire::envelope::{AttentionKind, Op, Prio};

use super::wire::{ReadWhat, is_wire_id};

/// How long a RETIRED session (record deleted, pid dead, aged out) keeps serving its final terminal frame
/// before it drops out of the served map (`LAN_FRAME_RETIRE_GRACE_MS`, scaled by `NOMO_TIME_SCALE`): a
/// phone that reconnects a moment later still learns the session ended instead of seeing it vanish.
pub const LAN_FRAME_RETIRE_GRACE_MS: f64 = 60_000.0;
/// Debounce on the watch feed: a hook's write burst collapses into ONE reload, far under a second.
pub const LAN_FRAMES_WATCH_DEBOUNCE: Duration = Duration::from_millis(100);
/// Concurrent long-poll waiters per op. One foregrounded phone holds exactly one; the OLDEST is answered
/// (with whatever it would get now) rather than refused, so a phone that leaked a socket re-arms cleanly.
pub const LAN_FRAMES_WAITERS_MAX: usize = 4;
/// The 24 h abandonment cap, the helper's `SESSION_STALE_MS`.
pub const LAN_FRAME_SESSION_STALE_MS: i64 = 86_400_000;
/// The hard ceiling on a hold marker (the worker's `DECPOLL_TTL_SECONDS`). The SECOND of two independent
/// releases; the holder-pid liveness probe is the fast one.
pub const LAN_HOLD_MAX_AGE_MS: i64 = 600_000;
/// Per-response ceiling on `state`'s `sessions`, the worker's own per-pairing session cap. The MOST
/// RECENTLY ACTIVE 20 are served; the overflow stays worker-driven on the phone.
pub const LAN_STATE_SESSIONS_MAX: usize = 20;
/// THE CAPABILITY LATCH: no tracked session's CC file carrying a usable `status` for this many CONSECUTIVE
/// passes stops reading the directory (one readdir instead of one read per session per sweep forever);
/// re-armed the moment a pid never seen before shows up.
pub const CC_CAPABILITY_LATCH_SWEEPS: u32 = 5;
/// Queued queries before a request handler waits for the actor; a long-poll parks its reply sender in the
/// actor, so this bounds only requests in flight between the two.
const QUERY_QUEUE: usize = 64;

// --- wire shapes ------------------------------------------------------------------------------------

/// A v1 frame's content (everything but the counter stamp and the session id), in `JSON.stringify` order:
/// `op, prio, ts, blob, agent?, attentionKind?`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FrameContent {
    #[serde(serialize_with = "ser_op")]
    pub op: Op,
    pub prio: u8,
    pub ts: i64,
    pub blob: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(rename = "attentionKind", skip_serializing_if = "Option::is_none")]
    pub attention_kind: Option<&'static str>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's serialize_with hands the field by reference"
)]
fn ser_op<S: serde::Serializer>(op: &Op, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(op.as_str())
}

/// One session's latest state as the phone receives it (`LanFrame`): `seq, sessionId, op, prio, ts,
/// blob, agent?, attentionKind?`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanFrame {
    pub seq: u64,
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(flatten)]
    pub content: FrameContent,
}

/// A `frames` response body: the phone's next cursor, and everything that changed past its old one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FramesSlice {
    pub seq: u64,
    pub frames: Vec<LanFrame>,
}

/// One session's computed DISPLAY STATE as `state` serves it: `sessionId, ts, terminal, blob, agent?,
/// startedAt?, attentionKind?, why`. A whole statement about NOW, not an event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanSessionState {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    pub ts: i64,
    pub terminal: bool,
    pub blob: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(rename = "attentionKind", skip_serializing_if = "Option::is_none")]
    pub attention_kind: Option<&'static str>,
    pub why: &'static str,
}

/// A `state` response body. `complete` says "this is the WHOLE current map for this pairing", the ONLY
/// thing that may seed the phone's per-row LAN-ownership set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateSlice {
    pub seq: u64,
    /// The Mac's snapshot instant, epoch ms.
    pub at: i64,
    pub complete: bool,
    pub sessions: Vec<LanSessionState>,
}

/// One unabridged field, as `read` serves it. `complete` is false only when the 256 K record-side cap
/// clipped the stored copy. `request_id` (NOM-239) names the hold a permission copy belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullRead {
    pub content: String,
    pub complete: bool,
    pub request_id: Option<String>,
}

// --- the pure v1 rules ------------------------------------------------------------------------------

/// What a `.hold` marker says, owned (the fields the overlay reads).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HoldFacts {
    pub blob: Option<String>,
    pub at: Option<f64>,
    pub pid: Option<f64>,
}

impl HoldFacts {
    fn of(marker: &HoldMarker<'_>) -> Self {
        HoldFacts {
            blob: marker.blob.get().map(str::to_owned),
            at: marker.at.0,
            pid: marker.pid.0,
        }
    }
}

fn probe(pid: Option<f64>, alive: &mut impl FnMut(Pid) -> bool) -> bool {
    pid.filter(|p| p.is_finite())
        .and_then(Pid::from_f64)
        .is_some_and(alive)
}

/// `lanFrameSessionLive`: is this session one the HELPER considers alive? Mirrors classifySession's
/// keep/end/stale decision (un-ageable, 24 h-abandoned or dead pid → not live), so the feed and the sweep
/// never disagree about who is running.
pub fn frame_session_live(
    record: &Record,
    now: UnixMillis,
    alive: &mut impl FnMut(Pid) -> bool,
) -> bool {
    if record.retired_at().is_some() {
        return false;
    }
    let Some(ts) = record.ts() else { return false };
    if record.pid_number().is_none() {
        return false;
    }
    if now.0 - ts.0 > LAN_FRAME_SESSION_STALE_MS {
        return false;
    }
    probe(record.pid_number(), alive)
}

/// `lanHoldLive`: should this session's frame be the HOLD's card rather than the record's own state?
/// The release rules mirror the worker's decision-pending guard: only a plain prio:1 `update` is
/// outranked; a prio:0 frame written AFTER the hold began is genuine forward progress (Claude runs tools
/// in PARALLEL) and a done/end ends the row. Plus the two releases the worker does not need, because its
/// record has a TTL while this one is a file a killed hook leaves behind: the holder must be alive and the
/// marker younger than [`LAN_HOLD_MAX_AGE_MS`].
pub fn hold_live(
    hold: Option<&HoldFacts>,
    record: &Record,
    now: UnixMillis,
    alive: &mut impl FnMut(Pid) -> bool,
) -> bool {
    let Some(hold) = hold else { return false };
    if hold.blob.as_deref().is_none_or(str::is_empty) {
        return false;
    }
    let Some(at) = hold.at.filter(|a| a.is_finite()) else {
        return false;
    };
    #[expect(clippy::cast_precision_loss, reason = "epoch ms are exact in a double")]
    let now_f = now.0 as f64;
    #[expect(clippy::cast_precision_loss, reason = "a small constant")]
    if now_f - at > LAN_HOLD_MAX_AGE_MS as f64 {
        return false;
    }
    if !probe(hold.pid, alive) {
        return false;
    }
    let suppressible =
        record.op().unwrap_or(Op::Update) == Op::Update && record.prio() == Some(Prio::High);
    record.ts_number().is_some_and(|ts| ts <= at) || suppressible
}

/// The record's agent literal when it is not Claude (`record.agent && record.agent !== "claude"`).
fn non_claude_agent(record: &Record) -> Option<String> {
    record
        .agent_literal()
        .filter(|a| !a.is_empty() && *a != "claude")
        .map(str::to_owned)
}

/// `lanFrameContent`: the renderable content of a session record, or `None` when there is nothing honest
/// to send: retired, no blob (nothing for the phone to render), a blob sealed under another (or an unknown)
/// pairing (the "Encrypted session forever" bug), or no `ts` (a frame without one cannot be ordered).
///
/// op/prio mirror the heartbeat envelope's defaults (`op ?? "update"`, `prio === 1`). `attentionKind`
/// rides ONLY a prio-1 frame: a net that rewrites a record by spreading `...record` would otherwise carry
/// a previous episode's marker forward. A LIVE hold overlays the CARD, stamped at max(record.ts, hold.at)
/// so it is strictly newer than whatever the phone last accepted on either channel.
pub fn frame_content(
    record: &Record,
    pairing_id: Option<&str>,
    hold: Option<&HoldFacts>,
    now: UnixMillis,
    alive: &mut impl FnMut(Pid) -> bool,
) -> Option<FrameContent> {
    if record.retired_at().is_some() {
        return None;
    }
    let record_blob = record.blob().filter(|b| !b.is_empty())?;
    match pairing_id {
        Some(p) if record.pairing_id() == Some(p) => {}
        _ => return None,
    }
    let ts = record.ts()?;
    let asking = record.attention_kind().map(AttentionKind::as_str);
    if hold_live(hold, record, now, alive) {
        let hold_at = hold
            .and_then(|h| h.at)
            .and_then(UnixMillis::from_js)
            .map_or(ts.0, |a| a.0);
        return Some(FrameContent {
            op: Op::Update,
            prio: 1,
            ts: ts.0.max(hold_at),
            blob: hold.and_then(|h| h.blob.clone()).unwrap_or_default(),
            agent: non_claude_agent(record),
            attention_kind: asking,
        });
    }
    let prio = u8::from(record.prio() == Some(Prio::High));
    Some(FrameContent {
        op: record.op().unwrap_or(Op::Update),
        prio,
        ts: ts.0,
        blob: record_blob.to_owned(),
        agent: non_claude_agent(record),
        attention_kind: asking.filter(|_| prio == 1),
    })
}

/// Equal apart from the (possibly bumped) served `ts`.
fn same_but_ts(a: &FrameContent, b: &FrameContent) -> bool {
    a.op == b.op
        && a.prio == b.prio
        && a.blob == b.blob
        && a.agent == b.agent
        && a.attention_kind == b.attention_kind
}

/// The final frame for a session that has gone away: its last known blob, re-labelled `op:"end"` at
/// prio 0 (on LAN the blob rides along because there is no worker holding a copy to reuse).
fn terminal_content(c: &FrameContent, at: UnixMillis) -> FrameContent {
    FrameContent {
        op: Op::End,
        prio: 0,
        ts: at.0,
        blob: c.blob.clone(),
        agent: c.agent.clone(),
        attention_kind: None,
    }
}

// --- v2: the computed state, owned ------------------------------------------------------------------

/// Where a computed state's ciphertext comes from (an owned [`StateBlob`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedBlob {
    Sealed(String),
    Plain { text: String, carry: Option<String> },
    Last,
}

/// A [`crate::session::state::SessionState`] with everything the store keeps owned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedState {
    pub terminal: bool,
    pub ts: i64,
    pub why: Why,
    pub blob: OwnedBlob,
    /// `None` for Claude (`computed.agent === "claude" ? undefined : …`).
    pub agent: Option<String>,
    pub started_at: Option<i64>,
    pub attention_kind: Option<AttentionKind>,
}

impl ComputedState {
    fn of(s: &crate::session::state::SessionState<'_>) -> Self {
        ComputedState {
            terminal: s.terminal,
            ts: s.ts.0,
            why: s.why,
            blob: match &s.blob {
                StateBlob::Sealed(v) => OwnedBlob::Sealed((*v).to_owned()),
                StateBlob::Plain { text, carry } => OwnedBlob::Plain {
                    text: text.clone(),
                    carry: carry.map(str::to_owned),
                },
                StateBlob::Last => OwnedBlob::Last,
            },
            agent: (s.agent != AgentWire::Known(Agent::Claude))
                .then(|| s.agent.as_str().to_owned()),
            started_at: s.started_at.map(|t| t.0),
            attention_kind: s.attention_kind,
        }
    }

    /// The state machine's answer for a record that vanished: ended / reap, re-serving the last blob.
    fn gone(at: UnixMillis) -> Self {
        ComputedState {
            terminal: true,
            ts: at.0,
            why: Why::Reap,
            blob: OwnedBlob::Last,
            agent: None,
            started_at: None,
            attention_kind: None,
        }
    }
}

/// `pickCarriedKeys`: the append-last keys an Antigravity/OpenCode record blob carries onto a Mac-authored
/// state of `status` (`controls`, `replies` always; `phase`/`retryAt`/`retryReason` while both say working;
/// `outcome`/`outcomeReason`/`bgAgents` while both say done). Without them a LAN phone painted a failed or
/// interrupted turn as a plain Done, flipping against the worker's frame.
fn pick_carried_keys(
    carried: &JsonObject,
    status: Option<&serde_json::Value>,
) -> Vec<(String, serde_json::Value)> {
    let same = carried.get("status") == status;
    let status = status.and_then(serde_json::Value::as_str);
    let working = same && status == Some("working");
    let done = same && status == Some("done");
    let mut out = Vec::new();
    for (key, when) in [
        ("controls", true),
        ("phase", working),
        ("retryAt", working),
        ("retryReason", working),
        ("outcome", done),
        ("outcomeReason", done),
        ("bgAgents", done),
        ("replies", true),
    ] {
        if when && let Some(v) = carried.get(key) {
            out.push((key.to_owned(), v.clone()));
        }
    }
    out
}

/// Seal a Mac-authored plaintext, first copying the carry blob's `surface` and carried keys onto it (an
/// unreadable carry blob: served without receipts). `None` when there is no key or the seal fails.
fn seal_authored(text: &str, carry: Option<&str>, key: &SymmetricKey) -> Option<String> {
    let Some(carry) = carry else {
        return blob::seal(key, text.as_bytes()).ok();
    };
    let mut value = parse_object(text)?;
    if let Ok(plain) = blob::open(key, carry)
        && let Some(c) = parse_object(&String::from_utf8_lossy(&plain))
    {
        if let Some(surface) = c.get("surface") {
            set_key(&mut value, "surface", surface.clone());
        }
        for (k, v) in pick_carried_keys(&c, value.get("status")) {
            set_key(&mut value, &k, v);
        }
    }
    blob::seal(key, to_js_json(&value).ok()?.as_bytes()).ok()
}

// --- the store (pure state transitions) --------------------------------------------------------------

#[derive(Debug, Clone)]
struct StoreEntry {
    frame: LanFrame,
    /// The content's `ts` AS GIVEN (the signature's; the served one may have been bumped).
    given_ts: i64,
    retired_at: Option<i64>,
}

/// The v2 change signature, taken BEFORE any sealing: an unchanged state costs zero AES.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StateSig {
    terminal: bool,
    ts: i64,
    why: Why,
    agent: Option<String>,
    started_at: Option<i64>,
    asking: Option<AttentionKind>,
    blob: SigBlob,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SigBlob {
    Sealed(String),
    Plain(String, Option<String>),
    Last(String),
}

#[derive(Debug, Clone)]
struct StateEntry {
    seq: u64,
    state: LanSessionState,
    sig: StateSig,
    retired_at: Option<i64>,
}

/// The current pairing as the store holds it.
pub struct PairingKey {
    pub id: PairingId,
    pub key: SymmetricKey,
}

/// Which pairing the store and a request belong to: bumped by [`FrameStore::sync`] every time the pairing
/// (id or key) changes, and carried by the listener's key epoch, so every query names the pairing it was
/// authenticated under. The store answers a query only for its own generation (TR-74, TR-101, NOM-235):
/// nothing is ever served across a re-pair, in either direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PairingGen(pub u64);

/// What crosses to the store's task on a re-point: the generation and the pairing (`None` = unpaired).
#[derive(Debug, Clone, Default)]
struct Repoint {
    generation: PairingGen,
    pairing: Option<Arc<PairingKey>>,
}

impl std::fmt::Debug for PairingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A one-way fingerprint of a pairing (id + key), so a rotation is noticed without keeping a second copy
/// of the key's text around (TypeScript compared `pairingId|b64url(key)`).
pub fn pairing_fingerprint(id: &PairingId, key: &SymmetricKey) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(id.as_str().len() + 1 + SymmetricKey::LEN);
    bytes.extend_from_slice(id.as_str().as_bytes());
    bytes.push(b'|');
    bytes.extend_from_slice(key.expose());
    let digest = kdf::sha256(&bytes);
    zeroize::Zeroize::zeroize(&mut bytes);
    digest
}

/// Everything one reconcile pass learned from disk ([`gather`]'s output, [`Store::apply`]'s input).
#[derive(Debug, Default)]
pub struct PassInput {
    pub at: i64,
    pub files: Vec<FileFacts>,
    /// Process-start probes taken this pass for pids the cache did not know.
    pub new_probes: Vec<(u32, Option<i64>)>,
}

/// One `<id>.json` in the sessions directory.
#[derive(Debug)]
pub enum FileFacts {
    /// Present but unreadable/corrupt: leave whatever we serve; the next pass re-reads it.
    Unreadable(String),
    /// A Codex retirement marker: on disk, but absent from BOTH feeds (treated like a deleted record).
    RetiredCodex(String),
    Record(Box<RecordFacts>),
}

/// The per-session conclusions of one pass, computed where the record text lives.
#[derive(Debug)]
pub struct RecordFacts {
    pub id: String,
    pub v1_live: bool,
    pub v1_content: Option<FrameContent>,
    pub v2: Option<ComputedState>,
    /// `record.pid` (for pruning the per-pid caches to the pids still on disk).
    pub pid: Option<u32>,
    /// The CC join pid, when this session is one CC is asked about (claude, non-provisional, CC dir set).
    pub cc_pid: Option<u32>,
    /// CC's file was consulted (the latch was up).
    pub cc_consulted: bool,
    /// CC's file answered with a usable `busy`/`idle` status.
    pub cc_answered: bool,
}

/// The pure feed state: both maps, both counters, the rotation point, the CC latch and the per-pid caches.
///
/// BOUNDS: both maps hold one entry per `<id>.json` in the sessions directory plus the retired sessions
/// inside their grace (a retired entry whose dead file is still on disk is kept as a hidden tombstone; one
/// whose file is gone is dropped after the grace); the proc-start cache and the CC pid set are pruned every
/// pass to the pids still named by a record on disk.
#[derive(Debug)]
pub struct Store {
    entries: IndexMap<String, StoreEntry>,
    state_entries: IndexMap<String, StateEntry>,
    counter: u64,
    state_counter: u64,
    complete_from_seq: u64,
    pairing: Option<Arc<PairingKey>>,
    fingerprint: Option<[u8; 32]>,
    retire_grace_ms: i64,
    proc_start_cache: HashMap<u32, Option<i64>>,
    cc_seen_pids: HashSet<u32>,
    cc_miss_streak: u32,
    cc_latched_off: bool,
}

impl Store {
    pub fn new(retire_grace_ms: i64) -> Self {
        Store {
            entries: IndexMap::new(),
            state_entries: IndexMap::new(),
            counter: 0,
            state_counter: 0,
            complete_from_seq: 0,
            pairing: None,
            fingerprint: None,
            retire_grace_ms,
            proc_start_cache: HashMap::new(),
            cc_seen_pids: HashSet::new(),
            cc_miss_streak: 0,
            cc_latched_off: false,
        }
    }

    pub fn seq(&self) -> u64 {
        self.counter
    }

    pub fn pairing_id(&self) -> Option<&str> {
        self.pairing.as_ref().map(|p| p.id.as_str())
    }

    /// `setPairing`: point the feed at the current pairing AND its key. A rotation (a different id, or the
    /// same id with a different key) voids every cached frame and state (sealed under the old key): both
    /// maps are cleared, every cursor at or below the current v2 counter becomes `complete`, and the caller
    /// reconciles. The counters keep climbing, so the rebuild reaches the phone as ordinary new frames.
    /// Returns whether it rotated.
    ///
    /// THE v2 COUNTER STEPS ONCE PAST THE ROTATION (NOM-265): the complete answer then hands the phone a
    /// cursor ABOVE `complete_from_seq`, so its next poll is an ordinary one that is held. Without the step,
    /// a rotation to a pairing with no sessions left the counter AT the rotation point: every poll at the
    /// phone's own cursor read as "from before the rotation", was answered complete at once (a complete
    /// answer is never held), and the phone re-polled about twice a second until a session appeared. A
    /// counter still at 0 has handed out no cursor yet, and its empty map is already held (`state_seq > 0`).
    pub fn set_pairing(&mut self, next: Option<Arc<PairingKey>>) -> bool {
        let fingerprint = next.as_deref().map(|p| pairing_fingerprint(&p.id, &p.key));
        let rotated = next.as_ref().map(|p| &p.id) != self.pairing.as_ref().map(|p| &p.id)
            || (self.fingerprint.is_some()
                && fingerprint.is_some()
                && fingerprint != self.fingerprint);
        self.pairing = next;
        self.fingerprint = fingerprint;
        if rotated {
            self.entries.clear();
            self.state_entries.clear();
            self.complete_from_seq = self.state_counter;
            if self.state_counter > 0 {
                self.state_counter += 1;
            }
        }
        rotated
    }

    /// Stamp a session's new v1 state unless it is identical to what the map holds (then: no counter bump,
    /// which keeps the 5 s reconcile from waking every long-poll for nothing).
    ///
    /// PER-SESSION MONOTONIC `ts`: the phone's ordering guard drops a non-terminal frame whose stamp is not
    /// STRICTLY above the row it would replace, and the hold overlay sits on both edges of a collision (the
    /// card is stamped max(record.ts, hold.at), so whenever hold.at ≤ record.ts the card AND the record's
    /// own frame carry the same number). Content that genuinely CHANGED but did not advance is served one
    /// millisecond past the last stamp we sent; unchanged content still returns false.
    fn stamp(&mut self, id: &str, content: FrameContent, retired_at: Option<i64>) -> bool {
        let prev = self.entries.get(id);
        if let Some(prev) = prev
            && prev.given_ts == content.ts
            && prev.retired_at.is_some() == retired_at.is_some()
            && same_but_ts(&prev.frame.content, &content)
        {
            return false;
        }
        self.counter += 1;
        let given_ts = content.ts;
        let ts = match prev {
            Some(prev) if content.ts <= prev.frame.content.ts => prev.frame.content.ts + 1,
            _ => content.ts,
        };
        self.entries.insert(
            id.to_owned(),
            StoreEntry {
                frame: LanFrame {
                    seq: self.counter,
                    session_id: id.to_owned(),
                    content: FrameContent { ts, ..content },
                },
                given_ts,
                retired_at,
            },
        );
        true
    }

    /// Commit one computed v2 state unless its pre-seal signature is unchanged. A seal that fails (or a
    /// Mac-authored plaintext with no key) leaves the session out of the v2 map: absence is never evidence.
    fn commit_state(&mut self, id: &str, computed: ComputedState, at: i64) -> bool {
        let prev = self.state_entries.get(id);
        let blob_sig = match (&computed.blob, prev) {
            (OwnedBlob::Last, None) => return false, // nothing to say when we never served one
            (OwnedBlob::Last, Some(p)) => SigBlob::Last(p.state.blob.clone()),
            (OwnedBlob::Sealed(v), _) => SigBlob::Sealed(v.clone()),
            (OwnedBlob::Plain { text, carry }, _) => SigBlob::Plain(text.clone(), carry.clone()),
        };
        let last = matches!(computed.blob, OwnedBlob::Last);
        let (agent, started_at) = match prev {
            Some(p) if last => (p.state.agent.clone(), p.state.started_at),
            _ => (computed.agent, computed.started_at),
        };
        // Never inherited through a `last` (a terminal row is nobody's open question).
        let asking = if last { None } else { computed.attention_kind };
        let sig = StateSig {
            terminal: computed.terminal,
            ts: computed.ts,
            why: computed.why,
            agent,
            started_at,
            asking,
            blob: blob_sig,
        };
        if prev.is_some_and(|p| p.sig == sig) {
            return false;
        }
        let sealed = match (&computed.blob, prev) {
            (OwnedBlob::Sealed(v), _) => v.clone(),
            (OwnedBlob::Last, Some(p)) => p.state.blob.clone(),
            (OwnedBlob::Last, None) => return false,
            // The ONE thing the store opens its key for: a plaintext the MAC authored. Without a key there
            // is nothing honest to serve.
            (OwnedBlob::Plain { text, carry }, _) => {
                let Some(pairing) = self.pairing.as_deref() else {
                    return false;
                };
                let Some(sealed) = seal_authored(text, carry.as_deref(), &pairing.key) else {
                    return false;
                };
                sealed
            }
        };
        self.state_counter += 1;
        let state = LanSessionState {
            session_id: id.to_owned(),
            ts: computed.ts,
            terminal: computed.terminal,
            blob: sealed,
            agent: sig.agent.clone(),
            started_at: sig.started_at,
            attention_kind: sig.asking.map(AttentionKind::as_str),
            why: computed.why.as_str(),
        };
        self.state_entries.insert(
            id.to_owned(),
            StateEntry {
                seq: self.state_counter,
                state,
                sig,
                retired_at: computed.terminal.then_some(at),
            },
        );
        true
    }

    /// What the next pass's IO half needs to know about the store.
    fn plan_facts(&self) -> (Option<String>, bool, HashMap<u32, Option<i64>>) {
        (
            self.pairing_id().map(str::to_owned),
            self.cc_latched_off,
            self.proc_start_cache.clone(),
        )
    }

    /// Fold one pass into both maps (`reconcileOnce`'s state half). Returns (v1 changed, v2 changed); the
    /// caller wakes each feed's waiters ONCE per pass.
    pub fn apply(&mut self, pass: PassInput) -> (bool, bool) {
        let at = pass.at;
        let mut changed = false;
        let mut state_changed = false;
        let mut seen: HashSet<String> = HashSet::new();
        let mut live_pids: HashSet<u32> = HashSet::new();
        let (mut consulted, mut answered, mut fresh_pid) = (false, false, false);
        for (pid, start) in pass.new_probes {
            self.proc_start_cache.insert(pid, start);
        }
        for file in pass.files {
            let facts = match file {
                FileFacts::Unreadable(id) => {
                    seen.insert(id);
                    continue;
                }
                FileFacts::RetiredCodex(_) => continue,
                FileFacts::Record(facts) => facts,
            };
            let RecordFacts {
                id,
                v1_live,
                v1_content,
                v2,
                pid,
                cc_pid,
                cc_consulted,
                cc_answered,
            } = *facts;
            if let Some(pid) = pid {
                live_pids.insert(pid);
            }
            if let Some(cc_pid) = cc_pid
                && self.cc_seen_pids.insert(cc_pid)
            {
                fresh_pid = true;
            }
            consulted |= cc_consulted;
            answered |= cc_answered;

            // v1: a terminal entry is frozen for the retire grace; NOT a tombstone, though: a newer hook can
            // rewrite the still-present record, so it re-opens on positive current liveness only (otherwise
            // recomputing terminal content would move retiredAt every sweep and make the grace immortal).
            let v1_retired = self
                .entries
                .get(&id)
                .is_some_and(|e| e.retired_at.is_some());
            if (!v1_retired || v1_live)
                && let Some(content) = v1_content
            {
                changed |= if v1_live {
                    self.stamp(&id, content, None)
                } else {
                    let end = terminal_content(&content, UnixMillis(at));
                    self.stamp(&id, end, Some(at))
                };
            }

            // v2: recompute every existing record so a newer non-terminal state revives at once; leave an
            // unchanged terminal frozen so its retire clock can actually expire.
            let v2_retired = self
                .state_entries
                .get(&id)
                .is_some_and(|e| e.retired_at.is_some());
            if let Some(computed) = v2
                && (!v2_retired || !computed.terminal)
            {
                state_changed |= self.commit_state(&id, computed, at);
            }
            seen.insert(id);
        }

        let (gone, vanished) = self.retire_unseen(&seen, at);
        changed |= gone;
        state_changed |= vanished;
        self.settle_latch(fresh_pid, consulted, answered);
        self.proc_start_cache
            .retain(|pid, _| live_pids.contains(pid));
        self.cc_seen_pids.retain(|pid| live_pids.contains(pid));
        (changed, state_changed)
    }

    /// Sessions whose record is gone: one terminal frame / state each, then, past the grace, out of the
    /// served maps. Returns (v1 changed, v2 changed).
    fn retire_unseen(&mut self, seen: &HashSet<String>, at: i64) -> (bool, bool) {
        let mut changed = false;
        let mut state_changed = false;
        let gone: Vec<(String, FrameContent)> = self
            .entries
            .iter()
            .filter(|(id, e)| e.retired_at.is_none() && !seen.contains(*id))
            .map(|(id, e)| {
                (
                    id.clone(),
                    terminal_content(&e.frame.content, UnixMillis(at)),
                )
            })
            .collect();
        for (id, end) in gone {
            // The record was deleted (a clean op:end, a reap, a retire): one final frame, then the grace.
            changed |= self.stamp(&id, end, Some(at));
        }
        let grace = self.retire_grace_ms;
        // Past the grace a terminal session leaves the served map; while its dead record still exists it
        // stays as a hidden tombstone, or the next sweep would ingest that same dead file as a brand-new
        // terminal row (disappear → reappear every 60 seconds).
        self.entries
            .retain(|id, e| e.retired_at.is_none_or(|r| at - r <= grace) || seen.contains(id));
        let vanished: Vec<String> = self
            .state_entries
            .iter()
            .filter(|(id, e)| e.retired_at.is_none() && !seen.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in vanished {
            state_changed |= self.commit_state(&id, ComputedState::gone(UnixMillis(at)), at);
        }
        self.state_entries
            .retain(|id, e| e.retired_at.is_none_or(|r| at - r <= grace) || seen.contains(id));

        (changed, state_changed)
    }

    /// The capability latch and its re-arm: a pass that consulted CC and got no usable status anywhere
    /// counts against the streak; one that got one, or saw a pid never probed before, clears it.
    fn settle_latch(&mut self, fresh_pid: bool, consulted: bool, answered: bool) {
        if fresh_pid {
            self.cc_miss_streak = 0;
            self.cc_latched_off = false;
        } else if consulted {
            self.cc_miss_streak = if answered { 0 } else { self.cc_miss_streak + 1 };
            if self.cc_miss_streak >= CC_CAPABILITY_LATCH_SWEEPS {
                self.cc_latched_off = true;
            }
        }
    }

    /// `since`: everything stamped after `since_seq`, newest state per session, seq ascending. A cursor
    /// ABOVE the counter can only come from a previous listener instance: it yields the FULL map.
    pub fn since(&self, since_seq: u64, at: UnixMillis) -> FramesSlice {
        let from = if since_seq > self.counter {
            0
        } else {
            since_seq
        };
        let mut frames: Vec<LanFrame> = self
            .entries
            .values()
            .filter(|e| {
                e.retired_at
                    .is_none_or(|r| at.0 - r <= self.retire_grace_ms)
            })
            .filter(|e| e.frame.seq > from)
            .map(|e| e.frame.clone())
            .collect();
        frames.sort_by_key(|f| f.seq);
        FramesSlice {
            seq: self.counter,
            frames,
        }
    }

    /// `states`: the v2 slice. `complete` whenever the answer IS the whole map (cursor 0, a stale-high
    /// cursor, or any cursor at or before the last rotation). More than 20 → the 20 most recently active.
    pub fn states(&self, since_seq: u64, at: UnixMillis) -> StateSlice {
        let from = if since_seq > self.state_counter {
            0
        } else {
            since_seq
        };
        let complete = from == 0 || from <= self.complete_from_seq;
        let mut picked: Vec<&StateEntry> = self
            .state_entries
            .values()
            .filter(|e| {
                e.retired_at
                    .is_none_or(|r| at.0 - r <= self.retire_grace_ms)
            })
            .filter(|e| complete || e.seq > from)
            .collect();
        picked.sort_by_key(|e| e.seq);
        if picked.len() > LAN_STATE_SESSIONS_MAX {
            // Stable, like Array.prototype.sort: equal stamps keep their seq order.
            picked.sort_by_key(|e| std::cmp::Reverse(e.state.ts));
            picked.truncate(LAN_STATE_SESSIONS_MAX);
            picked.sort_by_key(|e| e.seq);
        }
        StateSlice {
            seq: self.state_counter,
            at: at.0,
            complete,
            sessions: picked.into_iter().map(|e| e.state.clone()).collect(),
        }
    }

    pub fn state_seq(&self) -> u64 {
        self.state_counter
    }

    /// Visible v1 session count (`size()`).
    pub fn size(&self, at: UnixMillis) -> usize {
        self.entries
            .values()
            .filter(|e| {
                e.retired_at
                    .is_none_or(|r| at.0 - r <= self.retire_grace_ms)
            })
            .count()
    }
}

// --- the IO half of a pass ---------------------------------------------------------------------------

/// The process probes a pass takes (injected so tests need no real processes).
#[derive(Clone)]
pub struct Probes {
    /// `kill(pid, 0)` semantics.
    pub alive: Arc<dyn Fn(Pid) -> bool + Send + Sync>,
    /// A pid's process start, epoch ms (from the kernel; whole seconds, like `ps -o lstart=`).
    pub proc_started_at: Arc<dyn Fn(Pid) -> Option<i64> + Send + Sync>,
}

impl std::fmt::Debug for Probes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Probes")
    }
}

impl Probes {
    /// The kernel's answers (`base::procs`): no `ps` child per pid.
    pub fn system() -> Self {
        Probes {
            alive: Arc::new(procs::alive),
            proc_started_at: Arc::new(|pid| {
                procs::process(pid)
                    .and_then(|p| p.started_at)
                    .map(|s| s.0.saturating_mul(1000))
            }),
        }
    }
}

/// Everything [`gather`] needs: the directories, the current pairing, the pass instant, and the store's
/// latch flag and proc-start cache (a pass takes a process-start probe at most ONCE per pid).
#[derive(Debug)]
pub struct PassPlan {
    pub sessions_dir: PathBuf,
    pub cc_sessions_dir: Option<PathBuf>,
    pub pairing_id: Option<String>,
    pub at: UnixMillis,
    pub cc_latched: bool,
    pub proc_cache: HashMap<u32, Option<i64>>,
    pub probes: Probes,
    /// `NOMO_TEST_LAN_GATES=<dir>` (test seam): the pass pauses after listing the store while `<dir>/pass`
    /// exists (at most 10 s), with `<dir>/pass.waiting` on disk meanwhile.
    pub gate: Option<PathBuf>,
}

fn pid_u32(n: Option<f64>) -> Option<u32> {
    n.and_then(Pid::from_f64).map(|p| p.0)
}

/// One directory pass (blocking IO; run on `spawn_blocking`): list the store, read each record (and its
/// `.hold` marker only when the listing shows one: the common no-hold case costs zero extra reads), CC's
/// file for a Claude session, and ONE liveness probe per pid, then compute both feeds' per-session
/// conclusions. Every read is NOM-235-hardened (`fsx::read_limited`: no symlink, regular files only,
/// size-capped), and every file name is parsed as a [`SessionId`] before a path is built from it.
/// `NOMO_TEST_LAN_GATES` `pass` (test seam), blocking (a pass runs on the blocking pool): while
/// `<dir>/pass` exists, wait (at most 10 s) with `<dir>/pass.waiting` on disk; the marker goes when the
/// returned guard drops, at the end of the pass. Lets a case hold a pass in flight across a re-pair.
fn pass_gate(dir: Option<&Path>) -> Option<GateMarker> {
    let dir = dir?;
    let gate = dir.join("pass");
    if !gate.exists() {
        return None;
    }
    let marker = dir.join("pass.waiting");
    std::fs::write(&marker, "").ok()?;
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while gate.exists() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(GateMarker(marker))
}

/// The pass gate's `.waiting` marker, removed when the pass is over (test seam).
#[derive(Debug)]
struct GateMarker(PathBuf);

impl Drop for GateMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn gather(plan: &PassPlan) -> PassInput {
    let at = plan.at;
    // No store yet: every known session reads as gone, the honest answer.
    let names: Vec<String> = std::fs::read_dir(&plan.sessions_dir).map_or_else(
        |_| Vec::new(),
        |rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        },
    );
    let _paused = pass_gate(plan.gate.as_deref());
    let held: HashSet<&str> = names
        .iter()
        .filter_map(|n| n.strip_suffix(DECISION_HOLD_SUFFIX))
        .collect();
    let mut alive_cache: HashMap<u32, bool> = HashMap::new();
    let probes = &plan.probes;
    let mut alive = |pid: Pid| {
        *alive_cache
            .entry(pid.0)
            .or_insert_with(|| (probes.alive)(pid))
    };
    let mut new_probes: Vec<(u32, Option<i64>)> = Vec::new();
    let mut files = Vec::new();
    for name in &names {
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        let Some(sid) = SessionId::parse(id) else {
            continue;
        };
        let Some(record) = Record::read(&plan.sessions_dir, &sid) else {
            files.push(FileFacts::Unreadable(id.to_owned()));
            continue;
        };
        // A Codex retirement marker stays on disk (discovery reserves its tuiPid) but is absent from BOTH
        // feeds: an already-served row gets one terminal frame + grace, a fresh listener never sees it.
        if record.agent_literal() == Some("codex") && record.retired_at().is_some() {
            files.push(FileFacts::RetiredCodex(id.to_owned()));
            continue;
        }
        let hold_text = held
            .contains(id)
            .then(|| read_decision_hold_text(&plan.sessions_dir, &sid))
            .flatten();
        let mut scratch = None;
        let marker = hold_text
            .as_deref()
            .and_then(|t| parse_hold(t, &mut scratch));
        let hold_facts = marker.as_ref().map(HoldFacts::of);
        let pairing = plan.pairing_id.as_deref();

        let v1_live = frame_session_live(&record, at, &mut alive);
        let v1_content = frame_content(&record, pairing, hold_facts.as_ref(), at, &mut alive);

        // CC is consulted for CLAUDE, non-provisional sessions only (absent `agent` MEANS claude).
        let ask_cc = record.agent() == Some(Agent::Claude) && !record.provisional();
        let record_pid = pid_u32(record.pid_number());
        let cc_pid = if ask_cc && plan.cc_sessions_dir.is_some() {
            record_pid
        } else {
            None
        };
        let consulted = ask_cc && !plan.cc_latched && plan.cc_sessions_dir.is_some();
        let (cc, cc_proc_started_at) = if consulted {
            consult_cc(plan, record_pid, &mut new_probes)
        } else {
            (None, None)
        };
        let answered = cc
            .as_ref()
            .is_some_and(|c| matches!(c.status.as_deref(), Some("busy" | "idle")));
        let v2 = compute_v2(
            id,
            &record,
            pairing,
            marker.as_ref(),
            (cc.as_ref(), cc_proc_started_at),
            at,
            &mut alive,
        );
        files.push(FileFacts::Record(Box::new(RecordFacts {
            id: id.to_owned(),
            v1_live,
            v1_content,
            v2,
            pid: record_pid,
            cc_pid,
            cc_consulted: consulted,
            cc_answered: answered,
        })));
    }
    PassInput {
        at: at.0,
        files,
        new_probes,
    }
}

/// The v2 display state of one record (`computeSessionState`), owned.
fn compute_v2(
    id: &str,
    record: &Record,
    pairing: Option<&str>,
    marker: Option<&HoldMarker<'_>>,
    (cc, cc_proc_started_at): (Option<&CcSessionFile>, Option<i64>),
    at: UnixMillis,
    alive: &mut impl FnMut(Pid) -> bool,
) -> Option<ComputedState> {
    // A daemon-fronted Codex row's record pid can be an immortal app-server; once the helper has
    // correlated the real TUI, that `tuiPid` is the only process whose death says the session ended.
    let state_pid = if record.agent_literal() == Some("codex") && record.tui_pid().is_some() {
        record.tui_pid()
    } else {
        record.pid_number()
    };
    let pid_alive = probe(state_pid, alive);
    let hold_pid_alive = marker.is_some_and(|m| probe(m.pid.0, alive));
    #[expect(clippy::cast_precision_loss, reason = "epoch ms are exact in a double")]
    let input = SessionStateInput {
        session_id: id,
        record: Some(record),
        pairing_id: pairing,
        hold: marker,
        pid_alive,
        hold_pid_alive,
        cc,
        cc_proc_started_at: cc_proc_started_at.map(|ms| ms as f64),
        correctives: Correctives::default(),
        now: at,
    };
    compute_session_state(&input)
        .ok()
        .flatten()
        .map(|s| ComputedState::of(&s))
}

/// CC's file for a Claude session's pid and that pid's process start (probed at most ONCE per pid: the
/// store's cache, else this pass's earlier probe, else a new one recorded in `new_probes`).
fn consult_cc(
    plan: &PassPlan,
    record_pid: Option<u32>,
    new_probes: &mut Vec<(u32, Option<i64>)>,
) -> (Option<CcSessionFile>, Option<i64>) {
    let Some(pid) = record_pid else {
        return (None, None);
    };
    let cc = plan
        .cc_sessions_dir
        .as_deref()
        .and_then(|dir| read_cc_file(dir, pid));
    let start = if let Some(cached) = plan.proc_cache.get(&pid) {
        *cached
    } else if let Some((_, taken)) = new_probes.iter().find(|(p, _)| *p == pid) {
        *taken
    } else {
        let start = (plan.probes.proc_started_at)(Pid(pid));
        new_probes.push((pid, start));
        start
    };
    (cc, start)
}

/// CC's own file for a pid (`<ccdir>/<pid>.json`), or `None`.
fn read_cc_file(dir: &Path, pid: u32) -> Option<CcSessionFile> {
    let text =
        fsx::read_limited(&dir.join(format!("{pid}.json")), CC_SESSION_FILE_READ_LIMIT).ok()?;
    parse_cc_session_file(&text)
}

/// `readFull`: the UNABRIDGED plan / permission copy for ONE session, a FRESH disk read (a read is a rare,
/// explicit user action; caching up to 256 K per session would grow the helper's heap for content most
/// sessions never ask for). `None` (the listener's `not-found`) for: an id outside the charset gate, an
/// absent/corrupt record, ANOTHER pairing's record, a non-finite `ts`, a record past the 24 h cap, or no
/// such field (the common case: nothing was truncated). NOM-239: a permission copy belongs to ONE hold and
/// is served only with `permissionFullRequestId` (echoed as `requestId`); an older plugin's tee with no
/// hold on record is not served (no lenient branch). Liveness is NOT required. Blocking IO.
pub fn read_full(
    sessions_dir: &Path,
    pairing_id: Option<&str>,
    session_id: &str,
    what: ReadWhat,
    now: UnixMillis,
) -> Option<FullRead> {
    if !is_wire_id(session_id) {
        return None; // charset gate == path-traversal gate
    }
    let record = Record::read(sessions_dir, &SessionId::parse(session_id)?)?;
    match pairing_id {
        Some(p) if record.pairing_id() == Some(p) => {}
        _ => return None,
    }
    let ts = record.ts_number().filter(|t| t.is_finite())?;
    #[expect(clippy::cast_precision_loss, reason = "epoch ms are exact in a double")]
    if now.0 as f64 - ts > LAN_FRAME_SESSION_STALE_MS as f64 {
        return None;
    }
    let content = match what {
        ReadWhat::Plan => record.plan_full(),
        ReadWhat::PermissionDetail => record.permission_detail_full(),
        ReadWhat::PermissionQuestions => record.permission_questions_full(),
    }
    .filter(|c| !c.is_empty())?;
    let complete = record_full_text_is_complete(content);
    if what == ReadWhat::Plan {
        return Some(FullRead {
            content: content.to_owned(),
            complete,
            request_id: None,
        });
    }
    let request_id = record
        .permission_full_request_id()
        .filter(|r| !r.is_empty())?;
    Some(FullRead {
        content: content.to_owned(),
        complete,
        request_id: Some(request_id.to_owned()),
    })
}

// --- the actor ---------------------------------------------------------------------------------------

/// How the frame store is configured.
#[derive(Debug, Clone)]
pub struct FrameStoreOptions {
    /// The session store to mirror (`<CC_DIR>/sessions`). `None` → an inert store.
    pub sessions_dir: Option<PathBuf>,
    /// CC's own sessions directory (`$HOME/.claude/sessions`). `None` → the CC input is absent and every
    /// rule that consumes it degrades to the record-only behaviour.
    pub cc_sessions_dir: Option<PathBuf>,
    pub retire_grace_ms: i64,
    pub debounce: Duration,
    pub max_waiters: usize,
    /// Arm the directory watchers (tests that drive passes by hand turn this off).
    pub watch: bool,
    pub probes: Probes,
    pub clock: Clock,
    /// `NOMO_TEST_LAN_GATES` (test seam; `None` in production).
    pub gate: Option<PathBuf>,
}

impl FrameStoreOptions {
    /// Production settings for `sessions_dir` and CC's `cc_sessions_dir`, with the retire grace scaled by
    /// `NOMO_TIME_SCALE`.
    pub fn new(
        sessions_dir: PathBuf,
        cc_sessions_dir: Option<PathBuf>,
        time_scale: f64,
        clock: Clock,
    ) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a scaled 60000 ms is small"
        )]
        let retire_grace_ms = scaled(LAN_FRAME_RETIRE_GRACE_MS, time_scale) as i64;
        FrameStoreOptions {
            sessions_dir: Some(sessions_dir),
            cc_sessions_dir,
            retire_grace_ms,
            debounce: LAN_FRAMES_WATCH_DEBOUNCE,
            max_waiters: LAN_FRAMES_WAITERS_MAX,
            watch: true,
            probes: Probes::system(),
            clock,
            gate: None,
        }
    }
}

enum Query {
    Frames {
        generation: PairingGen,
        since: u64,
        wait: bool,
        reply: oneshot::Sender<FramesSlice>,
    },
    States {
        generation: PairingGen,
        since: u64,
        wait: bool,
        reply: oneshot::Sender<StateSlice>,
    },
    #[cfg(test)]
    Size(oneshot::Sender<usize>),
}

/// The owner's handle (held by the listener): re-point, reconcile, stop.
#[derive(Debug)]
pub struct FrameStore {
    pairing: watch::Sender<Repoint>,
    fingerprint: Option<[u8; 32]>,
    generation: PairingGen,
    reconcile: Arc<Notify>,
    stop: Arc<Notify>,
    client: FrameClient,
    task: Option<JoinHandle<()>>,
}

/// A request handler's handle: queries and the `read` op. Cheap to clone (channel handles).
#[derive(Debug, Clone)]
pub struct FrameClient {
    queries: mpsc::Sender<Query>,
    sessions_dir: Option<PathBuf>,
    clock: Clock,
}

impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Query")
    }
}

impl FrameStore {
    /// Start the store's task (and arm its watchers, so the phone's very first request is answered from a
    /// map that is already warm). Must be called inside the helper's runtime.
    pub fn spawn(options: FrameStoreOptions) -> FrameStore {
        let (pairing_tx, pairing_rx) = watch::channel(Repoint::default());
        let (query_tx, query_rx) = mpsc::channel(QUERY_QUEUE);
        let reconcile = Arc::new(Notify::new());
        let stop = Arc::new(Notify::new());
        let client = FrameClient {
            queries: query_tx,
            sessions_dir: options.sessions_dir.clone(),
            clock: options.clock,
        };
        let actor = Actor {
            store: Store::new(options.retire_grace_ms),
            generation: PairingGen::default(),
            waiters: VecDeque::new(),
            state_waiters: VecDeque::new(),
            stopped: false,
            options,
        };
        let task = tokio::spawn(actor.run(
            query_rx,
            pairing_rx,
            Arc::clone(&reconcile),
            Arc::clone(&stop),
        ));
        FrameStore {
            pairing: pairing_tx,
            fingerprint: None,
            generation: PairingGen::default(),
            reconcile,
            stop,
            client,
            task: Some(task),
        }
    }

    pub fn client(&self) -> FrameClient {
        self.client.clone()
    }

    /// Every sweep: point the feed at the current pairing (`None` = unpaired/free) and reconcile. A copy
    /// of the key crosses to the store's task only when the pairing actually changed, under a new
    /// [`PairingGen`]. Returns the generation the listener must stamp on the key epoch it serves with:
    /// the store answers a query only for its own generation, and catches up with a pending re-point
    /// before it answers anything, so nothing is served under a new key until the store belongs to the
    /// new pairing (TR-74, TR-101). Never blocks.
    pub fn sync(&mut self, pairing: Option<(&PairingId, &SymmetricKey)>) -> PairingGen {
        let fingerprint = pairing.map(|(id, key)| pairing_fingerprint(id, key));
        if fingerprint != self.fingerprint {
            self.fingerprint = fingerprint;
            self.generation = PairingGen(self.generation.0 + 1);
            let next = pairing.and_then(|(id, key)| {
                Some(Arc::new(PairingKey {
                    id: id.clone(),
                    key: SymmetricKey::from_slice(key.expose()).ok()?,
                }))
            });
            self.pairing.send_replace(Repoint {
                generation: self.generation,
                pairing: next,
            });
        }
        self.reconcile.notify_one();
        self.generation
    }

    /// Tear down the watchers and answer EVERY held poll (a held response must never outlive the listener
    /// that owns its socket). Idempotent.
    pub fn stop(&mut self) {
        if self.task.take().is_some() {
            self.stop.notify_one();
        }
    }
}

impl Drop for FrameStore {
    fn drop(&mut self) {
        self.stop();
    }
}

impl FrameClient {
    /// `wait`: `since`, but holding up to `wait_ms` when there is nothing new (resolves early on any change
    /// and on stop; on timeout answers whatever is there now, usually nothing).
    pub async fn frames(&self, generation: PairingGen, since: u64, wait_ms: u64) -> FramesSlice {
        let ask = |wait| {
            let (reply, rx) = oneshot::channel();
            (
                Query::Frames {
                    generation,
                    since,
                    wait,
                    reply,
                },
                rx,
            )
        };
        self.ask(ask, wait_ms).await
    }

    /// `waitStates`: the v2 twin. A `complete` answer is never held once the map has had content.
    pub async fn states(&self, generation: PairingGen, since: u64, wait_ms: u64) -> StateSlice {
        let ask = |wait| {
            let (reply, rx) = oneshot::channel();
            (
                Query::States {
                    generation,
                    since,
                    wait,
                    reply,
                },
                rx,
            )
        };
        self.ask(ask, wait_ms).await
    }

    async fn ask<T: Default>(
        &self,
        make: impl Fn(bool) -> (Query, oneshot::Receiver<T>),
        wait_ms: u64,
    ) -> T {
        let (query, rx) = make(wait_ms > 0);
        if self.queries.send(query).await.is_err() {
            return T::default(); // the store is gone: only during teardown
        }
        if let Ok(Ok(slice)) = tokio::time::timeout(Duration::from_millis(wait_ms), rx).await {
            return slice;
        }
        // Timed out (or dropped): answer whatever is there NOW.
        let (query, rx) = make(false);
        if self.queries.send(query).await.is_err() {
            return T::default();
        }
        rx.await.unwrap_or_default()
    }

    /// The `read` op: a fresh disk read, off the runtime thread, under the pairing the REQUEST was
    /// authenticated with (not whatever the store points at by then: a re-pair landing between the two
    /// must never hand the new pairing's text to the old key, nor the reverse).
    pub async fn read_full(
        &self,
        pairing: &PairingId,
        session_id: String,
        what: ReadWhat,
    ) -> Option<FullRead> {
        let dir = self.sessions_dir.clone()?;
        let pairing = Some(pairing.as_str().to_owned());
        let now = self.clock.now();
        tokio::task::spawn_blocking(move || {
            read_full(&dir, pairing.as_deref(), &session_id, what, now)
        })
        .await
        .ok()
        .flatten()
    }

    #[cfg(test)]
    pub async fn size(&self) -> usize {
        let (tx, rx) = oneshot::channel();
        if self.queries.send(Query::Size(tx)).await.is_err() {
            return 0;
        }
        rx.await.unwrap_or(0)
    }
}

struct Actor {
    store: Store,
    /// The pairing generation the store belongs to (the last re-point applied).
    generation: PairingGen,
    waiters: VecDeque<(u64, oneshot::Sender<FramesSlice>)>,
    state_waiters: VecDeque<(u64, oneshot::Sender<StateSlice>)>,
    stopped: bool,
    options: FrameStoreOptions,
}

/// A directory watch feeding the debounce (base/watch.rs): its thread only pokes a one-slot channel (a full
/// slot means a wake is already pending).
fn watch_dir(
    dir: &Path,
    files: crate::base::watch::Files,
    poke: &mpsc::Sender<()>,
) -> Option<crate::base::watch::FolderWatch> {
    let poke = poke.clone();
    crate::base::watch::FolderWatch::new(dir, files, move || {
        let _ = poke.try_send(());
    })
}

/// The files a pass reads from our `sessions/`: records and decision holds.
fn store_file(name: &str) -> bool {
    let ext = Path::new(name).extension();
    ext.is_some_and(|e| e == "json") || name.ends_with(DECISION_HOLD_SUFFIX)
}

/// CC rewrites its own `<pid>.json` session files IN PLACE (the inode stays; measured 30 Nov), so a status
/// flip is a write to a file, not a folder change: those files are watched one by one.
fn cc_session_file(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| e == "json")
}

/// A pass in flight, and the pairing generation it was planned under.
type InFlight = (PairingGen, JoinHandle<PassInput>);

async fn join_pass(pass: &mut Option<InFlight>) -> Option<(PairingGen, PassInput)> {
    match pass {
        Some((generation, handle)) => handle.await.ok().map(|input| (*generation, input)),
        None => std::future::pending().await,
    }
}

async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

impl Actor {
    async fn run(
        mut self,
        mut queries: mpsc::Receiver<Query>,
        mut pairing: watch::Receiver<Repoint>,
        reconcile: Arc<Notify>,
        stop: Arc<Notify>,
    ) {
        let (poke_tx, mut poke_rx) = mpsc::channel::<()>(1);
        let mut watchers: (
            Option<crate::base::watch::FolderWatch>,
            Option<crate::base::watch::FolderWatch>,
        ) = (None, None);
        self.arm(&mut watchers, &poke_tx);
        let mut pass: Option<InFlight> = None;
        let mut again = false;
        let mut debounce: Option<Instant> = None;
        loop {
            let mut want_pass = false;
            tokio::select! {
                () = stop.notified() => break,
                res = pairing.changed() => {
                    if res.is_err() { break; }
                    want_pass = self.repoint(&mut pairing);
                }
                () = reconcile.notified() => want_pass = true,
                Some(()) = poke_rx.recv() => {
                    debounce = Some(Instant::now() + self.options.debounce);
                }
                () = until(debounce) => {
                    debounce = None;
                    want_pass = true;
                }
                done = join_pass(&mut pass) => {
                    pass = None;
                    match done {
                        // Planned under the pairing the store still belongs to: fold it in.
                        Some((generation, input)) if generation == self.generation => {
                            let (changed, state_changed) = self.store.apply(input);
                            if changed { self.wake_frames(); }
                            if state_changed { self.wake_states(); }
                        }
                        // Planned under a pairing that was re-pointed away mid-pass: its records were
                        // judged against the OLD pairing, and folding them in would put an old-pairing
                        // blob back into a store that now answers the new key (BS-TR-35). Dropped; a
                        // pass under the current pairing follows.
                        Some(_) => again = true,
                        None => {}
                    }
                    // Belt and braces: a watcher that errored out (or a directory that did not exist at
                    // start) gets another chance after every pass.
                    self.arm(&mut watchers, &poke_tx);
                    want_pass = std::mem::take(&mut again);
                }
                query = queries.recv() => {
                    let Some(query) = query else { break };
                    // A re-point is published BEFORE the listener swaps to the key it belongs to, so a query
                    // authenticated under a new key may be read here before the re-point arm ran: catch up
                    // first, so nothing is answered from a store that still holds the old pairing.
                    if pairing.has_changed().unwrap_or(false) {
                        want_pass = self.repoint(&mut pairing);
                    }
                    self.answer(query);
                }
            }
            if want_pass {
                if pass.is_some() {
                    again = true;
                } else {
                    pass = self.start_pass().map(|handle| (self.generation, handle));
                }
            }
        }
        // Stopped: no held response may outlive the listener.
        self.stopped = true;
        #[cfg_attr(
            windows,
            expect(
                clippy::drop_non_drop,
                reason = "Windows has no folder watch to stop yet (not built there)"
            )
        )]
        drop(watchers);
        self.wake_frames();
        self.wake_states();
    }

    fn arm(
        &self,
        watchers: &mut (
            Option<crate::base::watch::FolderWatch>,
            Option<crate::base::watch::FolderWatch>,
        ),
        poke: &mpsc::Sender<()>,
    ) {
        if !self.options.watch {
            return;
        }
        // A watch whose folder went away (deleted, re-made) is dropped and set up again.
        let dead =
            |w: &Option<crate::base::watch::FolderWatch>| w.as_ref().is_none_or(|w| !w.is_alive());
        if dead(&watchers.0)
            && let Some(dir) = &self.options.sessions_dir
        {
            // Our writers rename a finished file into place, but a record or hold rewritten in place (an
            // older writer, a hand edit, the behaviour suite's fixtures) must still wake the feed, as
            // `fs.watch` did: the files this store reads are watched one by one too.
            watchers.0 = watch_dir(
                dir,
                crate::base::watch::Files::AlsoWritesTo(store_file),
                poke,
            );
        }
        // CC's directory gets its OWN watcher on the SAME debounce: a `status` flip is a state change even
        // though nothing in our store moved.
        if dead(&watchers.1)
            && let Some(dir) = &self.options.cc_sessions_dir
        {
            watchers.1 = watch_dir(
                dir,
                crate::base::watch::Files::AlsoWritesTo(cc_session_file),
                poke,
            );
        }
    }

    /// Apply the pending re-point: the store takes the new pairing (clearing both maps on a rotation) and
    /// generation in one step, and every held long-poll, all authenticated under the previous
    /// generation, is answered empty at once rather than later with the new pairing's map. Returns whether
    /// a pass is wanted (a rotation).
    fn repoint(&mut self, pairing: &mut watch::Receiver<Repoint>) -> bool {
        let next = pairing.borrow_and_update().clone();
        let rotated = self.store.set_pairing(next.pairing);
        self.generation = next.generation;
        for (_, tx) in self.waiters.drain(..) {
            let _ = tx.send(FramesSlice::default());
        }
        for (_, tx) in self.state_waiters.drain(..) {
            let _ = tx.send(StateSlice::default());
        }
        rotated
    }

    fn start_pass(&self) -> Option<JoinHandle<PassInput>> {
        let sessions_dir = self.options.sessions_dir.clone()?;
        let (pairing_id, cc_latched, proc_cache) = self.store.plan_facts();
        let plan = PassPlan {
            sessions_dir,
            cc_sessions_dir: self.options.cc_sessions_dir.clone(),
            pairing_id,
            at: self.options.clock.now(),
            cc_latched,
            proc_cache,
            probes: self.options.probes.clone(),
            gate: self.options.gate.clone(),
        };
        Some(tokio::task::spawn_blocking(move || gather(&plan)))
    }

    fn answer(&mut self, query: Query) {
        let now = self.options.clock.now();
        match query {
            // A query authenticated under another pairing generation gets nothing from this store.
            Query::Frames {
                generation, reply, ..
            } if generation != self.generation => {
                let _ = reply.send(FramesSlice::default());
            }
            Query::States {
                generation, reply, ..
            } if generation != self.generation => {
                let _ = reply.send(StateSlice::default());
            }
            Query::Frames {
                since, wait, reply, ..
            } => {
                let slice = self.store.since(since, now);
                if self.stopped || !wait || !slice.frames.is_empty() {
                    let _ = reply.send(slice);
                    return;
                }
                self.waiters.retain(|(_, tx)| !tx.is_closed());
                self.waiters.push_back((since, reply));
                while self.waiters.len() > self.options.max_waiters {
                    // The OLDEST hold is answered (with what it would get now), never refused.
                    if let Some((s, tx)) = self.waiters.pop_front() {
                        let _ = tx.send(self.store.since(s, now));
                    }
                }
            }
            Query::States {
                since, wait, reply, ..
            } => {
                let slice = self.store.states(since, now);
                // A `complete` answer is never held once the map has ever carried anything: the phone's
                // link-up handoff waits on exactly that response. `state_seq() > 0` keeps it from becoming
                // a busy loop on a Mac with no sessions at all.
                if self.stopped
                    || !wait
                    || !slice.sessions.is_empty()
                    || (slice.complete && self.store.state_seq() > 0)
                {
                    let _ = reply.send(slice);
                    return;
                }
                self.state_waiters.retain(|(_, tx)| !tx.is_closed());
                self.state_waiters.push_back((since, reply));
                while self.state_waiters.len() > self.options.max_waiters {
                    if let Some((s, tx)) = self.state_waiters.pop_front() {
                        let _ = tx.send(self.store.states(s, now));
                    }
                }
            }
            #[cfg(test)]
            Query::Size(tx) => {
                let _ = tx.send(self.store.size(now));
            }
        }
    }

    /// Wake EVERY waiter on a feed: each gets the slice for its own cursor. One set PER OP: a v2-only
    /// change must not wake a v1 long-poll (an old phone would be re-polled for nothing).
    fn wake_frames(&mut self) {
        let now = self.options.clock.now();
        for (since, tx) in self.waiters.drain(..) {
            let _ = tx.send(self.store.since(since, now));
        }
    }

    fn wake_states(&mut self) {
        let now = self.options.clock.now();
        for (since, tx) in self.state_waiters.drain(..) {
            let _ = tx.send(self.store.states(since, now));
        }
    }
}

#[cfg(test)]
// Unix only for now: LAN frames read owner-checked state files and process facts, not built on Windows yet.
#[cfg(unix)]
mod tests;
