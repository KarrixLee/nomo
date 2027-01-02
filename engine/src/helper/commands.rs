//! Phone commands: intake from the worker's responses and the LAN, validation, execution
//! (`cc-watchdog.ts:1175-1780`: `extractCommands`, `parseCommandPayload`, `commandIsFresh`,
//! `bufferCommands`, `drainCommands`, `interruptSession`, `releaseFocusedTuiUserInputHold`,
//! `publishReplyReceipts`, `acceptLanCommand`).
//!
//! The relay is BLIND: it carries an opaque id and a sealed blob, so the allow-list, freshness and
//! de-duplication all live here, and nothing is acted on before the blob authenticates.
//!
//! LAN commands are the SECOND delivery channel for the exact same sealed commands. The phone dispatches
//! both legs in parallel with the SAME ciphertext, so whichever arrives first wins and the loser is dropped
//! by the inner-nonce replay check (step 6). Every drain (the loop's once-per-cycle one and the LAN
//! command's immediate one) runs on the helper's one loop with `&mut` access to [`CommandState`], so two
//! drains can never interleave (TypeScript needed a promise chain for that).
//!
//! The connection-test `ping` (NOM-293) rides the same channels and gates but names no session and acts on
//! nothing: it is answered with a sealed pong on `POST /v1/cc/pong`, so the phone can time the real
//! phone → worker → computer delivery.

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::agents::antigravity::inbox::{
    self, ReplyDeps, ReplyFields, ReplyKind, ReplyResult, reply_message_id,
};
use crate::agents::locate::{self, LocateReason};
use crate::agents::muse::control::Act;
use crate::agents::phone_interrupt::{PhoneInterrupt, phone_interrupt};
use crate::agents::{Agent, app_gate};
use crate::base::bounded::BoundedSet;
use crate::base::clock::UnixMillis;
use crate::base::json::{
    JsonObject, LenientNumber, LenientStr, from_json_text, from_object_text, js_number_text,
    set_key, to_js_json,
};
use crate::base::version::PluginVersion;
use crate::crypto::blob;
use crate::session::marker::{
    Receipt, parse_hold, read_decision_hold_text, read_receipt, reply_text, write_interrupt_flag,
    write_receipt,
};
use crate::session::record::Record;
use crate::session::{ConversationId, SessionId};
use crate::wire::relay;

use super::command_nonces::{CommandNonces, NonceRefusal};
use super::envelope::record_agent;
use super::muse_work::MuseJob;
use super::nets::hold_prune::decision_hold_is_live;
use super::replies::{self, open_object, seal_object};
use super::run::Cycle;
use super::services::{FocusRequest, FocusResult, InterruptResult, LanCommand};

/// The most commands taken from one response (`COMMANDS_PER_RESPONSE_MAX`). A compromised or buggy worker
/// must not be able to hand the helper an unbounded work list; 8 is far above the real ceiling (a user
/// taps one row).
pub const COMMANDS_PER_RESPONSE_MAX: usize = 8;
/// The buffer's bound (`COMMAND_BUFFER_MAX`): a command past it is dropped.
pub const COMMAND_BUFFER_MAX: usize = 32;
/// Command ids remembered against a re-delivery (`EXECUTED_COMMAND_IDS_MAX`), so a duplicate DELIVERY
/// can't re-focus a window under the user's hands.
pub const EXECUTED_COMMAND_IDS_MAX: usize = 64;
/// Prefix of a LAN-delivered command's id (`LAN_COMMAND_ID_PREFIX`), so the trace line says which channel
/// delivered it. The id is only ever used for the delivered-twice check; the REPLAY bound is the sealed
/// inner nonce, identical on both legs, which is what makes racing the two channels a no-op instead of a
/// double focus.
pub const LAN_COMMAND_ID_PREFIX: &str = "lan:";
/// How old a SEALED ts may be before the command is refused (`COMMAND_TTL_MS`, the worker's queue TTL). A
/// command the user tapped two minutes ago is stale intent: they have moved on, and executing it would yank
/// a window unexpectedly. This is also what bounds replay together with the nonce set.
pub const COMMAND_TTL_MS: f64 = 120_000.0;
/// How far into the future a SEALED ts may sit before it is refused (`COMMAND_FUTURE_SKEW_MS`). Phone,
/// worker and Mac clocks drift independently (NTP skew, a laptop waking from sleep with a stale clock), and
/// 30 s is comfortably above real-world skew while staying well inside the 120 s TTL, so the accept window
/// is never wider than the TTL it is meant to enforce.
pub const COMMAND_FUTURE_SKEW_MS: f64 = 30_000.0;
/// The relay resolve that cleans up after Open on Mac released a TUI picker hold (`resolveOnRelay`'s
/// `POST_TIMEOUT_MS` in `codex-remote-input.ts`).
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(15);
/// The connection-test command's kind (NOM-293, plugin 2.5.5).
pub const PING_KIND: &str = "ping";
/// The longest ping nonce answered. The phone sends 22 characters; the cap keeps the sealed pong far under
/// the worker's 1024-character `/v1/cc/pong` limit.
pub const PING_NONCE_MAX: usize = 64;
/// Pings answered per [`PING_WINDOW_MS`] at most. The phone pings about once a minute while the connection
/// page is open; a buggy or compromised phone or worker must not keep the helper busy, nor fill the nonce
/// set the real commands share (a refused ping never reaches it).
pub const PINGS_PER_WINDOW_MAX: usize = 10;
/// The ping budget's sliding window.
pub const PING_WINDOW_MS: i64 = 60_000;
/// The phone's pull-to-refresh for usage read on this computer (NOM-309, plugin 2.5.8).
pub const USAGE_REFRESH_KIND: &str = "usage-refresh";
/// At most one usage refresh per this window: each one runs the provider's tool (`agy usage`, about 5 s and
/// 0.4 s of CPU), so a buggy or compromised phone or worker must not keep it running.
pub const USAGE_REFRESH_GAP_MS: i64 = 60_000;
/// The phone's app names the agents it can draw (`agents/app_gate.rs`), and how many it may name.
pub const APP_AGENTS_KIND: &str = "app-agents";
pub const APP_AGENTS_MAX: usize = 32;
/// The phone's "scan and upload the activity summary now".
pub const ACTIVITY_REFRESH_KIND: &str = "activity-refresh";
/// At most one activity refresh per this window: each one scans the agents' history.
pub const ACTIVITY_REFRESH_GAP_MS: i64 = 60_000;
/// And this many per [`ACTIVITY_REFRESH_WINDOW_MS`]: the relay takes 12 activity uploads an hour, and the
/// rest are left to the hourly loop, a stopping helper and `reset`.
pub const ACTIVITY_REFRESHES_PER_WINDOW_MAX: usize = 8;
pub const ACTIVITY_REFRESH_WINDOW_MS: i64 = 3_600_000;
/// The pong POST's budget (fire-and-forget: it never holds up the batch).
const PONG_TIMEOUT: Duration = Duration::from_secs(5);

/// One command as it arrives: an opaque id and the sealed payload. Nothing is trustworthy until the blob
/// decrypts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedCommand {
    pub id: String,
    pub blob: String,
}

/// The buffer and the two dedupe sets. Every collection is bounded: the buffer at
/// [`COMMAND_BUFFER_MAX`], the ids FIFO at [`EXECUTED_COMMAND_IDS_MAX`], the sealed nonces at
/// `COMMAND_NONCES_MAX` live entries.
///
/// The NONCE is the real replay bound (ids are worker-chosen and therefore forgeable), and it only works if
/// a nonce cannot be forgotten while its blob is still fresh enough to re-execute: not by a flood (a full
/// set refuses instead of evicting) and not by a helper restart (the set is kept on disk, plan D85).
#[derive(Debug)]
pub struct CommandState {
    pub buffer: Vec<SealedCommand>,
    pub executed_ids: BoundedSet,
    pub seen_nonces: CommandNonces,
    pub pings: PingBudget,
    /// When the last usage refresh was accepted (the [`USAGE_REFRESH_GAP_MS`] budget). BOUND: one value.
    pub usage_refreshed_at: Option<UnixMillis>,
    pub activity_refreshes: ActivityRefreshBudget,
}

/// When the last answered pings were, newest last. BOUND: [`PINGS_PER_WINDOW_MAX`] entries.
#[derive(Debug, Default)]
pub struct PingBudget {
    answered: VecDeque<UnixMillis>,
}

/// When the last activity refreshes were accepted, newest last. BOUND:
/// [`ACTIVITY_REFRESHES_PER_WINDOW_MAX`] entries.
#[derive(Debug, Default)]
pub struct ActivityRefreshBudget {
    accepted: VecDeque<UnixMillis>,
}

impl ActivityRefreshBudget {
    /// Room for one more refresh now. As [`PingBudget::has_room`], a clock that stepped back frees it.
    fn has_room(&mut self, now: UnixMillis) -> bool {
        self.accepted
            .retain(|at| at.0 <= now.0 && now.0 - at.0 < ACTIVITY_REFRESH_WINDOW_MS);
        self.accepted.len() < ACTIVITY_REFRESHES_PER_WINDOW_MAX
            && self
                .accepted
                .back()
                .is_none_or(|at| now.0 - at.0 >= ACTIVITY_REFRESH_GAP_MS)
    }

    fn spend(&mut self, now: UnixMillis) {
        self.accepted.push_back(now);
    }
}

impl PingBudget {
    /// Room for one more ping now. Entries leave the window after [`PING_WINDOW_MS`], or at once when the
    /// clock stepped back past them (a wake from sleep must not block pings for hours).
    fn has_room(&mut self, now: UnixMillis) -> bool {
        self.answered
            .retain(|at| at.0 <= now.0 && now.0 - at.0 < PING_WINDOW_MS);
        self.answered.len() < PINGS_PER_WINDOW_MAX
    }

    fn spend(&mut self, now: UnixMillis) {
        self.answered.push_back(now);
    }
}

impl CommandState {
    /// A state whose nonce set is never saved (the drain's tests). The helper replaces it with
    /// [`CommandNonces::load`] at start.
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            executed_ids: BoundedSet::new(EXECUTED_COMMAND_IDS_MAX),
            seen_nonces: CommandNonces::in_memory(),
            pings: PingBudget::default(),
            usage_refreshed_at: None,
            activity_refreshes: ActivityRefreshBudget::default(),
        }
    }

    /// `bufferCommands`: append until the bound, drop the rest.
    pub fn buffer(&mut self, commands: Vec<SealedCommand>) {
        for command in commands {
            if self.buffer.len() >= COMMAND_BUFFER_MAX {
                break;
            }
            self.buffer.push(command);
        }
    }

    /// `acceptLanCommand`'s buffering half: `lan:<nonce>`, dropped when the buffer is full.
    pub fn accept_lan(&mut self, command: LanCommand) {
        if self.buffer.len() < COMMAND_BUFFER_MAX {
            self.buffer.push(SealedCommand {
                id: format!("{LAN_COMMAND_ID_PREFIX}{}", command.nonce),
                blob: command.blob,
            });
        }
    }
}

impl Default for CommandState {
    fn default() -> Self {
        Self::new()
    }
}

/// `extractCommands(body)`: the `commands` array of a 2xx body, at most [`COMMANDS_PER_RESPONSE_MAX`],
/// keeping only entries whose `id` and `blob` are non-empty strings. Anything else (not JSON, no array)
/// is no commands. A stranger can reach this (the relay's reply), so it is fuzzed.
pub fn extract_commands(body: &str) -> Vec<SealedCommand> {
    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        commands: Option<serde_json::Value>,
    }
    let mut scratch = None;
    let Some(Body {
        commands: Some(serde_json::Value::Array(list)),
    }) = from_object_text::<Body>(body, &mut scratch)
    else {
        return Vec::new();
    };
    sealed_commands(&list)
}

/// The command socket's `{"t":"cmds","commands":[…]}` push (NOM-294): the SAME `commands` array, read by
/// the same rules and cap as a piggybacked one. Any other frame (the keepalive's pong) is no commands.
pub fn commands_in_frame(frame: &serde_json::Value) -> Vec<SealedCommand> {
    match frame.get("commands") {
        Some(serde_json::Value::Array(list)) => sealed_commands(list),
        _ => Vec::new(),
    }
}

/// The entries whose `id` and `blob` are non-empty strings, at most [`COMMANDS_PER_RESPONSE_MAX`].
fn sealed_commands(list: &[serde_json::Value]) -> Vec<SealedCommand> {
    list.iter()
        .filter_map(|item| {
            let id = item.get("id")?.as_str().filter(|s| !s.is_empty())?;
            let blob = item.get("blob")?.as_str().filter(|s| !s.is_empty())?;
            Some(SealedCommand {
                id: id.to_owned(),
                blob: blob.to_owned(),
            })
        })
        .take(COMMANDS_PER_RESPONSE_MAX)
        .collect()
}

/// The kinds this plugin will act on. The allow-list lives HERE, not on the worker, because the plugin is
/// the ONLY party that can read the blob: a blind relay cannot filter what it can't see. Anything else
/// decrypts fine and is then rejected as bad-kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Focus,
    Interrupt,
    /// Phone replies to an Antigravity or OpenCode 2.x session: `mid` + `text` ride sealed too.
    Reply(ReplyKind),
}

impl Kind {
    fn parse(kind: &str) -> Option<Kind> {
        Some(match kind {
            "focus-terminal" => Kind::Focus,
            "interrupt-session" => Kind::Interrupt,
            "send-message" => Kind::Reply(ReplyKind::Send),
            "cancel-message" => Kind::Reply(ReplyKind::Cancel),
            _ => return None,
        })
    }
}

/// The authenticated command, after decryption (`CommandPayload`). Every field is phone-authored and
/// tag-protected. `mid` and `text` stay open values (any JSON, or absent): only the reply handler gives
/// them a meaning, and the trace echoes `mid` verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandPayload {
    pub kind: String,
    pub session_id: String,
    /// Epoch-ms the PHONE sealed it: authenticated, unlike any server-supplied time.
    pub ts: f64,
    /// Per-command random string, the replay bound (a compromised worker can re-deliver an old blob under
    /// a fresh id, so the id set alone cannot stop replay).
    pub nonce: String,
    pub mid: Option<Value>,
    pub text: Option<Value>,
}

/// What a decrypted plaintext turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Opened {
    /// Not JSON at all. TypeScript's `decryptBlob` parses inside the same `try` as the decryption, so this
    /// is a `decrypt-failed`.
    NotJson,
    /// JSON, but not a command (`parseCommandPayload` → undefined): only a phone bug can produce it.
    Malformed,
    Command(Box<CommandPayload>),
    /// A connection-test ping: exactly `{"kind":"ping","ts":<epoch ms>,"nonce":"<1-64 chars>"}`.
    Ping(Ping),
    /// The usage pull-to-refresh: exactly `{"kind":"usage-refresh","ts":<epoch ms>,"nonce":"<1-64 chars>"}`,
    /// the ping's strict shape.
    UsageRefresh(Ping),
    /// The activity refresh: exactly `{"kind":"activity-refresh","ts":<epoch ms>,"nonce":"<1-64 chars>"}`,
    /// the ping's strict shape.
    ActivityRefresh(Ping),
    /// Which agents the phone's app can draw: exactly
    /// `{"kind":"app-agents","ts":<epoch ms>,"nonce":"<1-64 chars>","agents":["muse",…]}`.
    AppAgents(AppAgents),
}

/// The authenticated list of agents the app can draw, with the ping's `ts` and `nonce`.
#[derive(Debug, Clone, PartialEq)]
pub struct AppAgents {
    pub ping: Ping,
    pub agents: Vec<String>,
}

/// The authenticated ping (or usage or activity refresh). `ts` is the phone's send time (epoch ms); nothing else is
/// accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct Ping {
    pub ts: f64,
    pub nonce: String,
}

/// `"key" in obj` for an open value: `null` is kept as `Some(Null)` (`p.mid !== undefined`), absence is
/// `None` (through `#[serde(default)]`).
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// `JSON.parse` + `parseCommandPayload(plain)`: requires a non-empty string `kind`, a non-empty string
/// `sessionId`, a finite number `ts` and a non-empty string `nonce`; copies `mid` / `text` only if present.
/// The plaintext is phone-authored but still parsed as hostile input (fuzzed: `helper_commands`).
pub fn parse_command_payload(plain: &str) -> Opened {
    #[derive(Deserialize)]
    struct Raw<'a> {
        #[serde(borrow, default)]
        kind: LenientStr<'a>,
        #[serde(rename = "sessionId", borrow, default)]
        session_id: LenientStr<'a>,
        #[serde(default)]
        ts: LenientNumber,
        #[serde(borrow, default)]
        nonce: LenientStr<'a>,
        #[serde(default, deserialize_with = "present")]
        mid: Option<Value>,
        #[serde(default, deserialize_with = "present")]
        text: Option<Value>,
    }
    let mut scratch = None;
    if from_json_text::<serde::de::IgnoredAny>(plain, &mut scratch).is_none() {
        return Opened::NotJson;
    }
    let mut scratch = None;
    let Some(raw) = from_object_text::<Raw<'_>>(plain, &mut scratch) else {
        return Opened::Malformed;
    };
    match raw.kind.get() {
        Some(PING_KIND) => return parse_ping(plain).map_or(Opened::Malformed, Opened::Ping),
        Some(USAGE_REFRESH_KIND) => {
            return parse_ping(plain).map_or(Opened::Malformed, Opened::UsageRefresh);
        }
        Some(ACTIVITY_REFRESH_KIND) => {
            return parse_ping(plain).map_or(Opened::Malformed, Opened::ActivityRefresh);
        }
        Some(APP_AGENTS_KIND) => {
            return parse_app_agents(plain).map_or(Opened::Malformed, Opened::AppAgents);
        }
        _ => {}
    }
    let (Some(kind), Some(session_id), Some(ts), Some(nonce)) = (
        raw.kind.non_empty(),
        raw.session_id.non_empty(),
        raw.ts.0.filter(|t| t.is_finite()),
        raw.nonce.non_empty(),
    ) else {
        return Opened::Malformed;
    };
    Opened::Command(Box::new(CommandPayload {
        kind: kind.to_owned(),
        session_id: session_id.to_owned(),
        ts,
        nonce: nonce.to_owned(),
        mid: raw.mid,
        text: raw.text,
    }))
}

/// An `app-agents` plaintext, as strict as a ping: those four keys, at most [`APP_AGENTS_MAX`] short ids.
fn parse_app_agents(plain: &str) -> Option<AppAgents> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        #[serde(rename = "kind")]
        _kind: serde::de::IgnoredAny,
        ts: f64,
        nonce: String,
        agents: Vec<String>,
    }
    let mut scratch = None;
    let raw: Raw = from_object_text(plain, &mut scratch)?;
    let good = raw.ts.is_finite()
        && !raw.nonce.is_empty()
        && raw.nonce.len() <= 64
        && raw.agents.len() <= APP_AGENTS_MAX
        && raw.agents.iter().all(|a| !a.is_empty() && a.len() <= 32);
    good.then_some(AppAgents {
        ping: Ping {
            ts: raw.ts,
            nonce: raw.nonce,
        },
        agents: raw.agents,
    })
}

/// A ping's (or usage or activity refresh's) plaintext, STRICTLY: `kind`, `ts` and `nonce` and no other key (not even
/// `sessionId`), so it can never carry anything for the helper to act on. A finite `ts`, a 1-64 character
/// `nonce`.
fn parse_ping(plain: &str) -> Option<Ping> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw<'a> {
        #[serde(rename = "kind")]
        _kind: serde::de::IgnoredAny,
        ts: f64,
        #[serde(borrow)]
        nonce: Cow<'a, str>,
    }
    let mut scratch = None;
    match from_object_text::<Raw<'_>>(plain, &mut scratch) {
        Some(raw)
            if raw.ts.is_finite()
                && !raw.nonce.is_empty()
                && raw.nonce.chars().count() <= PING_NONCE_MAX =>
        {
            Some(Ping {
                ts: raw.ts,
                nonce: raw.nonce.into_owned(),
            })
        }
        _ => None,
    }
}

/// `commandIsFresh(ts, now)`: false when the tap is older than the queue TTL (stale intent) or sits
/// implausibly far in the future (clock skew beyond the margin). Keyed on the SEALED ts only. Epoch
/// MILLISECONDS: a seconds value reads ~56 years stale.
pub fn command_is_fresh(ts: f64, now: UnixMillis) -> bool {
    let now = js_f64(now.0);
    if ts > now + COMMAND_FUTURE_SKEW_MS {
        return false;
    }
    now - ts <= COMMAND_TTL_MS
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range, as in JavaScript"
)]
fn js_f64(n: i64) -> f64 {
    n as f64
}

/// A JavaScript number as JSON (integers without `.0`).
fn js_number(n: f64) -> Value {
    serde_json::from_str(&js_number_text(n)).unwrap_or(Value::Null)
}

/// `String(v)` for an open value (`undefined` when absent): the batch target key of a reply command.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.as_f64().map_or_else(String::new, js_number_text),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| match i {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

/// What a command ended up doing (`FocusTraceResult`): the ONLY debugging channel a user has for this
/// feature, so every command produces exactly one line whatever happens. The first seven are REJECTIONS
/// before anything is executed (the drain's validation order); the rest describe the action itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The blob did not decrypt/authenticate under this pairing's key.
    DecryptFailed,
    /// It decrypted, but the sealed JSON isn't a command (a phone bug).
    Malformed,
    /// Authentic, but not a kind this plugin acts on.
    BadKind,
    /// The sealed tap is older than the queue TTL, or implausibly future-dated.
    Stale,
    /// This sealed nonce has already been seen by this helper.
    Replay,
    /// Repeated command id, or a second tap for the same target in one batch.
    Duplicate,
    /// The sealed sessionId names no session on this machine.
    UnknownSession,
    /// A window (or at least the owning app) came forward.
    Focused,
    /// No live TUI process could be identified for it.
    NoCandidate,
    /// Several equally-plausible TUIs: deliberately no guess.
    Ambiguous,
    /// `AppleScript` refused (TCC denial / timeout / app error).
    OsascriptFailed,
    /// Not macOS, unknown terminal app, or an agent with no locate / interrupt / reply seam.
    Unsupported,
    /// interrupt-session: the record already reads done; there is no turn to stop.
    NotRunning,
    /// interrupt-session: the hook flag was stamped (the agent stops at its next tool call).
    InterruptFlagged,
    /// interrupt-session: the Codex app-server confirmed the turn aborted.
    InterruptSent,
    /// interrupt-session: the app-server refused (stale turn id) or timed out; after a timeout the
    /// interrupt may still land. Also what a thread NOT hosted by the shared daemon returns.
    InterruptFailed,
    /// interrupt-session: no ready Codex bridge (daemon down, bridge parked or stopping).
    BridgeUnavailable,
    /// interrupt-session: the Codex record carries no active turn id.
    NoTurn,
    /// send-message / cancel-message.
    Reply(ReplyResult),
    /// ping: refused, more than [`PINGS_PER_WINDOW_MAX`] in the last minute.
    RateLimited,
    /// ping: answered (the pong POST runs on its own; its status is a `pong` line).
    Pong,
    /// app-agents: the list is kept.
    AppAgents,
    /// usage-refresh: handed to the usage collector (its read and upload are a `usage-read` line).
    UsageRefresh,
    /// activity-refresh: handed to the activity loop, which scans and uploads.
    ActivityRefresh,
}

impl Outcome {
    const fn as_str(self) -> &'static str {
        match self {
            Outcome::DecryptFailed => "decrypt-failed",
            Outcome::Malformed => "malformed",
            Outcome::BadKind => "bad-kind",
            Outcome::Stale => "stale",
            Outcome::Replay => "replay",
            Outcome::Duplicate => "duplicate",
            Outcome::UnknownSession => "unknown-session",
            Outcome::Focused => "focused",
            Outcome::NoCandidate => "no-candidate",
            Outcome::Ambiguous => "ambiguous",
            Outcome::OsascriptFailed => "osascript-failed",
            Outcome::Unsupported => "unsupported",
            Outcome::NotRunning => "not-running",
            Outcome::InterruptFlagged => "interrupt-flagged",
            Outcome::InterruptSent => "interrupt-sent",
            Outcome::InterruptFailed => "interrupt-failed",
            Outcome::BridgeUnavailable => "bridge-unavailable",
            Outcome::NoTurn => "no-turn",
            Outcome::Reply(r) => r.as_str(),
            Outcome::RateLimited => "rate-limited",
            Outcome::Pong => "pong",
            Outcome::UsageRefresh => "usage-refresh",
            Outcome::AppAgents => "app-agents",
            Outcome::ActivityRefresh => "activity-refresh",
        }
    }
}

/// The fields a command's trace line adds after the base `{event, id, sessionId?, kind?}`, in TypeScript's
/// spread order. `None` values are dropped, as `JSON.stringify` drops `undefined`.
#[derive(Debug, Default)]
struct Line {
    fields: Vec<(&'static str, Option<Value>)>,
    focused: bool,
    /// Work that goes on in the background and writes this line when it is done (Muse Code).
    later: Option<MuseJob>,
}

impl Line {
    fn of(outcome: Outcome) -> Self {
        Line::default().with("result", Some(outcome.as_str().into()))
    }

    fn with(mut self, key: &'static str, value: Option<Value>) -> Self {
        self.fields.push((key, value));
        self
    }

    /// `{...base, agent, result}`, the head of every line after the session is known.
    fn agent(agent: &str, outcome: Outcome) -> Self {
        Line::default()
            .with("agent", Some(agent.into()))
            .with("result", Some(outcome.as_str().into()))
    }
}

/// `drainCommands`: decrypt, VALIDATE, then execute every buffered command; returns how many actually
/// focused something. Nothing is acted on until the blob authenticates, because the relay is blind and a
/// compromised worker must not be able to author a control message this helper obeys.
///
/// Validation order (cheapest / most-decisive first, and NOTHING runs before the tag check):
///   1. repeated command id            -> duplicate       (free; a re-delivery of the same envelope)
///   2. decrypt under the e2e key      -> decrypt-failed  (GCM's tag catches forgery AND tampering)
///   3. sealed JSON shape              -> malformed       (only a phone bug can reach this)
///   4. kind in the plugin allow-list  -> bad-kind
///   5. freshness of the SEALED ts     -> stale           (authenticated time; never the server's)
///   6. nonce not seen before          -> replay          (then recorded, so the next copy is caught)
///   7. sessionId is tracked locally   -> unknown-session
///   8. first (kind, sessionId) in this batch -> duplicate (two rapid taps raise the window once)
///
/// and only then the action: the agent's interrupt, the reply handler, or locate + focus. A `ping` leaves
/// after step 3 for its own gates (freshness, a budget, the nonce) and its only action, the pong
/// ([`answer_ping`]).
///
/// The id set alone cannot stop replay (ids are worker-chosen, so an old blob can be re-delivered under a
/// fresh one); the sealed nonce plus the 120 s freshness window bound it together. Batch collapsing lives
/// here for the same reason the allow-list does: a blind relay cannot dedupe what it cannot read. Every
/// outcome is traced.
pub async fn drain(cx: &mut Cycle<'_>) -> usize {
    for session in cx.state.muse.take_finished() {
        let dir = cx.env.paths.sessions_dir();
        replies::publish_reply_receipts(cx, &session, &dir).await;
    }
    let pending = std::mem::take(&mut cx.state.commands.buffer);
    if pending.is_empty() {
        return 0;
    }
    let dir = cx.env.paths.sessions_dir();
    let now = cx.env.now();
    let mut focused = 0;
    // (kind, sessionId[, mid]) targets already acted on IN THIS BATCH: the worker can no longer collapse
    // two rapid taps for us, because it cannot see what they target. BOUND: the batch (≤ 32 commands).
    let mut batch_targets = HashSet::new();
    for command in &pending {
        let mut base = JsonObject::new();
        base.insert("event".to_owned(), "focus-terminal".into());
        base.insert("id".to_owned(), command.id.as_str().into());
        let line = execute(cx, &dir, command, now, &mut batch_targets, &mut base).await;
        focused += usize::from(line.focused);
        for (key, value) in line.fields {
            if let Some(value) = value {
                set_key(&mut base, key, value);
            }
        }
        if let Some(job) = line.later {
            cx.state.muse.start(cx.env, base, job);
        } else {
            cx.env.trace(&base);
        }
    }
    focused
}

/// One command through the eight gates and its action. `base` gains `sessionId` and `kind` once the
/// payload is authentic.
async fn execute(
    cx: &mut Cycle<'_>,
    dir: &Path,
    command: &SealedCommand,
    now: UnixMillis,
    batch_targets: &mut HashSet<String>,
    base: &mut JsonObject,
) -> Line {
    let commands = &mut cx.state.commands;
    // 1. Same envelope delivered twice.
    if commands.executed_ids.contains(&command.id) {
        return Line::of(Outcome::Duplicate).with("why", Some("id".into()));
    }
    // BEFORE the work: a failure mid-action must not re-run this command on the next cycle.
    commands.executed_ids.remember(&command.id);

    // 2. The tag check. A worker that forges or edits a blob cannot produce a valid one.
    let Ok(plain) = blob::open(&cx.config.e2e_key, &command.blob) else {
        return Line::of(Outcome::DecryptFailed);
    };
    // 3. Authentic, but is it a command?
    let payload = match parse_command_payload(&String::from_utf8_lossy(&plain)) {
        Opened::NotJson => return Line::of(Outcome::DecryptFailed),
        Opened::Malformed => return Line::of(Outcome::Malformed),
        Opened::Ping(ping) => return answer_ping(cx, command, &ping, now, base),
        Opened::UsageRefresh(request) => return refresh_usage(cx, &request, now, base),
        Opened::AppAgents(told) => return app_agents(cx, &told, now, base),
        Opened::ActivityRefresh(request) => return refresh_activity(cx, &request, now, base),
        Opened::Command(payload) => *payload,
    };
    base.insert("sessionId".to_owned(), payload.session_id.as_str().into());
    base.insert("kind".to_owned(), payload.kind.as_str().into());
    // 4. The plugin-side allow-list (the blind relay cannot filter what it cannot read).
    let Some(kind) = Kind::parse(&payload.kind) else {
        return Line::of(Outcome::BadKind);
    };
    // 5. Stale intent, on the AUTHENTICATED clock.
    if !command_is_fresh(payload.ts, now) {
        return Line::of(Outcome::Stale).with("age", Some(js_number(js_f64(now.0) - payload.ts)));
    }
    // 6. Replay of an older sealed command under a fresh id (check and remember in one step). Saved to
    // disk BEFORE anything acts (D85): a crash or restart from here on can never forget this nonce. A set
    // that cannot be saved refuses the command (`why:"unsaved"`): running it would reopen the restart gap.
    if let Some(refused) = remember_nonce(commands, &payload.nonce, payload.ts, now) {
        return refused;
    }
    // 7. A command may only ever name a session THIS machine tracks. The phone seals
    // CCSessionBrief.sessionId verbatim, and BOTH halves of the id-form question check out (verified
    // 2026-07-31, belt and braces):
    //   (a) a PROVISIONAL Codex discovery row is persisted under the very sentinel id the phone received
    //       (`codex-pid-<n>`), so a command naming the sentinel resolves here, it does not fall through to
    //       unknown-session;
    //   (b) for focus-terminal (offered on waiting states), a provisional row can never be in the state the
    //       phone's button is offered for anyway: a provisional record only ever reads sessionStart/done,
    //       and no net can flip one to needsAttention.
    //       An interrupt-session (offered on working) naming a provisional row is refused later as
    //       `no-turn` (it has no turn id), and the phone does not offer the button for `codex-pid-` rows.
    // So the sentinel is accepted if it ever arrives, and it realistically never will.
    let Some((id, record)) = SessionId::parse(&payload.session_id)
        .and_then(|id| Record::read(dir, &id).map(|record| (id, record)))
    else {
        return Line::of(Outcome::UnknownSession);
    };
    // 8. Two taps for the same target in one batch raise the window once. (Two different MESSAGES to one
    // session are two targets.)
    let target = match kind {
        Kind::Reply(_) => format!(
            "{}|{}|{}",
            payload.kind,
            payload.session_id,
            js_string(payload.mid.as_ref())
        ),
        Kind::Focus | Kind::Interrupt => format!("{}|{}", payload.kind, payload.session_id),
    };
    if !batch_targets.insert(target) {
        return Line::of(Outcome::Duplicate).with("why", Some("batch".into()));
    }

    let agent = record_agent(&record);
    match kind {
        Kind::Interrupt => interrupt_session(cx, dir, agent, &id, &record, payload.ts, now).await,
        Kind::Reply(reply) => {
            reply_command(cx, dir, agent, &id, &record, reply, &payload, now).await
        }
        Kind::Focus => focus_terminal(cx, dir, agent, &id, &record, now).await,
    }
}

/// Gate 6: check and remember a sealed nonce in one step; `Some(line)` when it is refused.
fn remember_nonce(
    commands: &mut CommandState,
    nonce: &str,
    ts: f64,
    now: UnixMillis,
) -> Option<Line> {
    match commands.seen_nonces.remember(nonce, ts, now) {
        Ok(()) => None,
        Err(NonceRefusal::Seen) => Some(Line::of(Outcome::Replay)),
        Err(NonceRefusal::Full) => Some(Line::of(Outcome::Replay).with("why", Some("full".into()))),
        Err(NonceRefusal::Unsaved) => {
            Some(Line::of(Outcome::Replay).with("why", Some("unsaved".into())))
        }
    }
}

/// The connection-test ping (NOM-293), after the tag check: fresh on its sealed `ts`, inside the budget, its
/// nonce never seen (the LAN and worker copies of one ping share it, so only the first is answered). Then a
/// sealed pong `{nonce, recvAt, via}` goes to `POST /v1/cc/pong`. NOTHING ELSE: no session is read, no
/// focus, no file or process is touched; the trace line carries no `sessionId`.
fn answer_ping(
    cx: &mut Cycle<'_>,
    command: &SealedCommand,
    ping: &Ping,
    now: UnixMillis,
    base: &mut JsonObject,
) -> Line {
    base.insert("kind".to_owned(), PING_KIND.into());
    if !command_is_fresh(ping.ts, now) {
        return Line::of(Outcome::Stale).with("age", Some(js_number(js_f64(now.0) - ping.ts)));
    }
    let commands = &mut cx.state.commands;
    // Before the nonce is remembered: a refused flood never fills the set the real commands share.
    if !commands.pings.has_room(now) {
        return Line::of(Outcome::RateLimited);
    }
    if let Some(refused) = remember_nonce(commands, &ping.nonce, ping.ts, now) {
        return refused;
    }
    commands.pings.spend(now);
    let via = if command.id.starts_with(LAN_COMMAND_ID_PREFIX) {
        "lan"
    } else {
        "relay"
    };
    let line = Line::of(Outcome::Pong).with("via", Some(via.into()));
    let Some(blob) = pong_blob(&cx.config.e2e_key, &ping.nonce, now, via) else {
        return line.with("why", Some("seal-failed".into()));
    };
    // NOM-294: on the open command socket when the relay takes it (no HTTP request, no worker rate-limit
    // write: ~0.65 s faster on the staging e2e); otherwise the POST, as before.
    if cx.services.cmd_socket_pong(&blob) {
        trace_pong(cx, &command.id, None, "socket");
    } else if let Some(body) = pong_post_body(&blob) {
        post_pong(cx, &command.id, body);
    }
    line
}

/// The usage pull-to-refresh (NOM-309), after the tag check: fresh on its sealed `ts`, at most one per
/// [`USAGE_REFRESH_GAP_MS`], its nonce never seen. Then the usage collector reads now and uploads even an
/// unchanged reading. NOTHING ELSE: no session, no file, no reply; the trace line carries no `sessionId`.
/// `unsupported` when the collector is off.
fn refresh_usage(
    cx: &mut Cycle<'_>,
    request: &Ping,
    now: UnixMillis,
    base: &mut JsonObject,
) -> Line {
    base.insert("kind".to_owned(), USAGE_REFRESH_KIND.into());
    if !command_is_fresh(request.ts, now) {
        return Line::of(Outcome::Stale).with("age", Some(js_number(js_f64(now.0) - request.ts)));
    }
    let commands = &mut cx.state.commands;
    // Before the nonce is remembered, as the ping's budget: a refused flood never fills the shared set. A
    // clock that stepped back behind the last refresh does not block refreshes.
    if commands
        .usage_refreshed_at
        .is_some_and(|at| at.0 <= now.0 && now.0 - at.0 < USAGE_REFRESH_GAP_MS)
    {
        return Line::of(Outcome::RateLimited);
    }
    if let Some(refused) = remember_nonce(commands, &request.nonce, request.ts, now) {
        return refused;
    }
    commands.usage_refreshed_at = Some(now);
    if cx.services.usage_refresh() {
        Line::of(Outcome::UsageRefresh)
    } else {
        Line::of(Outcome::Unsupported)
    }
}

/// The phone's app says which agents it can draw (`agents/app_gate.rs`), after the tag check: fresh on its
/// sealed `ts`, its nonce never seen. The list is kept for this pairing. NOTHING ELSE: no session, no reply;
/// the trace line carries no `sessionId`.
fn app_agents(
    cx: &mut Cycle<'_>,
    told: &AppAgents,
    now: UnixMillis,
    base: &mut JsonObject,
) -> Line {
    base.insert("kind".to_owned(), APP_AGENTS_KIND.into());
    if !command_is_fresh(told.ping.ts, now) {
        return Line::of(Outcome::Stale).with("age", Some(js_number(js_f64(now.0) - told.ping.ts)));
    }
    if let Some(refused) =
        remember_nonce(&mut cx.state.commands, &told.ping.nonce, told.ping.ts, now)
    {
        return refused;
    }
    match app_gate::remember(&cx.env.paths, &cx.config.pairing_id, &told.agents) {
        Ok(()) => Line::of(Outcome::AppAgents),
        Err(_) => Line::of(Outcome::AppAgents).with("why", Some("unsaved".into())),
    }
}

/// The phone's activity refresh, after the tag check: the usage refresh's gates, with a budget of its own
/// ([`ActivityRefreshBudget`]). Then the activity loop scans now and uploads even unchanged rows. NOTHING
/// ELSE: no session, no reply; the trace line carries no `sessionId`. `unsupported` when the loop is off.
fn refresh_activity(
    cx: &mut Cycle<'_>,
    request: &Ping,
    now: UnixMillis,
    base: &mut JsonObject,
) -> Line {
    base.insert("kind".to_owned(), ACTIVITY_REFRESH_KIND.into());
    if !command_is_fresh(request.ts, now) {
        return Line::of(Outcome::Stale).with("age", Some(js_number(js_f64(now.0) - request.ts)));
    }
    let commands = &mut cx.state.commands;
    // Before the nonce is remembered: a refused flood never fills the shared set.
    if !commands.activity_refreshes.has_room(now) {
        return Line::of(Outcome::RateLimited);
    }
    if let Some(refused) = remember_nonce(commands, &request.nonce, request.ts, now) {
        return refused;
    }
    commands.activity_refreshes.spend(now);
    if cx.services.activity_refresh() {
        Line::of(Outcome::ActivityRefresh)
    } else {
        Line::of(Outcome::Unsupported)
    }
}

/// The sealed pong `seal({nonce, recvAt, via})`, for the socket frame or the POST body.
fn pong_blob(
    key: &crate::crypto::SymmetricKey,
    nonce: &str,
    now: UnixMillis,
    via: &str,
) -> Option<String> {
    #[derive(Serialize)]
    struct Pong<'a> {
        nonce: &'a str,
        #[serde(rename = "recvAt")]
        recv_at: i64,
        via: &'a str,
    }
    let plain = to_js_json(&Pong {
        nonce,
        recv_at: now.0,
        via,
    })
    .ok()?;
    blob::seal(key, plain.as_bytes()).ok()
}

/// `{"blob": <sealed>}`.
fn pong_post_body(blob: &str) -> Option<String> {
    #[derive(Serialize)]
    struct Body<'a> {
        blob: &'a str,
    }
    to_js_json(&Body { blob }).ok()
}

/// One `{event:"pong", id, status?, via?}` line: `status` is the POST's answer (absent when none came),
/// `via:"socket"` a pong written on the command socket.
fn trace_pong(cx: &Cycle<'_>, id: &str, status: Option<u16>, via: &str) {
    cx.env.trace.write(
        cx.env.seams.clock.now(),
        &PongLine {
            event: "pong",
            id,
            status,
            via: Some(via),
        },
    );
}

#[derive(Serialize)]
struct PongLine<'a> {
    event: &'static str,
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    via: Option<&'a str>,
}

/// The `POST /v1/cc/pong` body: `{"blob": seal({nonce, recvAt, via})}`. `recvAt` is the helper's clock (epoch
/// ms) when the drain took the ping; never subtract it from a phone time (two clocks).
pub fn pong_body(
    key: &crate::crypto::SymmetricKey,
    nonce: &str,
    now: UnixMillis,
    via: &str,
) -> Option<String> {
    pong_post_body(&pong_blob(key, nonce, now, via)?)
}

/// Fire-and-forget, like [`resolve_on_relay`]: a slow worker must not hold up the batch or the loop. The
/// answer is one `{event:"pong", id, status}` line (`status` absent when no response came).
fn post_pong(cx: &Cycle<'_>, id: &str, body: String) {
    let auth = relay::Auth {
        pairing_id: &cx.config.pairing_id,
        pc_secret: &cx.config.pc_secret,
    };
    let request = relay::pong_request(
        &cx.config.url,
        auth,
        &PluginVersion::current(),
        body,
        PONG_TIMEOUT,
    );
    // Cloned on purpose: the send outlives this drain on its own local task (the client is a shared handle
    // to one connection pool, the trace a path, the clock a copy).
    let client = cx.env.relay.clone();
    let trace = cx.env.trace.clone();
    let clock = cx.env.seams.clock;
    let id = id.to_owned();
    drop(tokio::task::spawn_local(async move {
        let status = client.send(&request).await.ok().map(|r| r.status);
        trace.write(
            clock.now(),
            &PongLine {
                event: "pong",
                id: &id,
                status,
                via: None,
            },
        );
    }));
}

/// `isDoneState(record)`.
fn is_done_state(record: &Record) -> bool {
    record.text_field("op") == Some("done") || record.last_event() == Some("done")
}

/// `interruptSession`: execute a validated interrupt-session. The agent says HOW its turn is stopped; an
/// agent without the seam is a deliberate no-op.
async fn interrupt_session(
    cx: &mut Cycle<'_>,
    dir: &Path,
    agent: &str,
    id: &SessionId,
    record: &Record,
    sent: f64,
    now: UnixMillis,
) -> Line {
    // The turn is already over: a flag stamped now would sit until the NEXT turn and stop that instead.
    if is_done_state(record) {
        return Line::agent(agent, Outcome::NotRunning);
    }
    match phone_interrupt(agent) {
        PhoneInterrupt::Flag(flag) => match write_interrupt_flag(dir, id, now, flag) {
            Ok(()) => Line::agent(agent, Outcome::InterruptFlagged),
            // TypeScript's write throws into the per-command catch: `no-candidate`, why `error`.
            Err(_) => Line::of(Outcome::NoCandidate).with("why", Some("error".into())),
        },
        PhoneInterrupt::AppServer => {
            // The Nomo session id IS the Codex thread id, and the hook stamps the active turn id on the
            // record.
            let turn_id = record.text_field("turnId").unwrap_or("");
            if turn_id.is_empty() {
                return Line::agent(agent, Outcome::NoTurn);
            }
            // ponytail: no re-read + retry on a stale turn id (-32600). The hook stamps turnId only when
            // the event carries `turn_id` and the record drops the field otherwise, so a turn-id-less
            // Codex event mid-turn yields `no-turn` until the next tool event; a mismatch is a turn that
            // just ended. Add thread/read includeTurns if traces show it.
            let outcome = match cx.services.interrupt_turn(id, turn_id).await {
                InterruptResult::Sent => Outcome::InterruptSent,
                InterruptResult::Unavailable => Outcome::BridgeUnavailable,
                InterruptResult::Failed => Outcome::InterruptFailed,
            };
            Line::agent(agent, outcome)
        }
        PhoneInterrupt::Muse => {
            let turn = record
                .turn_id()
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            Line {
                later: Some(MuseJob {
                    // Cloned: the job outlives this drain.
                    session: id.clone(),
                    pairing: cx.config.pairing_id.clone(),
                    sent,
                    act: Act::Interrupt { turn },
                    message: None,
                }),
                ..Line::default()
            }
        }
        PhoneInterrupt::Unsupported => Line::agent(agent, Outcome::Unsupported),
    }
}

/// The reply branch of the drain: a send-message / cancel-message for an Antigravity or OpenCode session
/// goes to the inbox; every other agent gets an honest refusal.
#[expect(
    clippy::too_many_arguments,
    reason = "the drain's one call site hands over the validated command's parts"
)]
async fn reply_command(
    cx: &mut Cycle<'_>,
    dir: &Path,
    agent: &str,
    id: &SessionId,
    record: &Record,
    kind: ReplyKind,
    payload: &CommandPayload,
    now: UnixMillis,
) -> Line {
    // Same rules as a session id, so a tracked session always names its conversation.
    let Some(conv) = ConversationId::parse(id.as_str()) else {
        return Line::agent(agent, Outcome::Unsupported);
    };
    if Agent::parse(agent) == Some(Agent::Muse) {
        return muse_reply(cx, dir, conv, id, kind, payload).await;
    }
    if !inbox::replies_supported(agent) {
        // An honest refusal, not silence: the phone re-sends a message until it sees a receipt, so without
        // one its bubble says "Sending…" forever. `x` for a message this helper can never deliver (a
        // receipt already there, a re-send, is left as it is).
        if kind == ReplyKind::Send
            && let Some(mid) = reply_message_id(payload.mid.as_ref())
            && read_receipt(dir, &conv, &mid).is_none()
        {
            drop(write_receipt(dir, &conv, &mid, Receipt::Refused));
            replies::publish_reply_receipts(cx, id, dir).await;
        }
        return Line::agent(agent, Outcome::Unsupported);
    }
    let fields = ReplyFields {
        mid: payload.mid.as_ref(),
        text: payload.text.as_ref(),
    };
    let result =
        inbox::handle_reply_command(kind, dir, &conv, record, fields, now, ReplyDeps::real());
    // Every outcome but a malformed one changed (or re-confirms) a receipt the phone waits on.
    if result != ReplyResult::Malformed {
        replies::publish_reply_receipts(cx, id, dir).await;
    }
    Line::agent(agent, Outcome::Reply(result)).with("mid", payload.mid.clone())
}

/// A phone message for a Muse Code session. It is said at once or not at all: nothing waits on this computer,
/// so there is never one to cancel. At most once: the `w` receipt is on disk before Muse is asked
/// (`muse_work.rs`), so a helper that dies in between never says it twice. One that dies before that has left no
/// receipt, and the phone's next try is not mistaken for a repeat.
async fn muse_reply(
    cx: &mut Cycle<'_>,
    dir: &Path,
    conv: ConversationId,
    id: &SessionId,
    kind: ReplyKind,
    payload: &CommandPayload,
) -> Line {
    let name = Agent::Muse.as_str();
    let (Some(mid), ReplyKind::Send) = (reply_message_id(payload.mid.as_ref()), kind) else {
        return Line::agent(name, Outcome::Unsupported);
    };
    let told = read_receipt(dir, &conv, &mid).is_some();
    if told {
        replies::publish_reply_receipts(cx, id, dir).await;
    }
    if told || cx.state.muse.is_queued(id, &mid) {
        return Line::agent(name, Outcome::Reply(ReplyResult::Duplicate))
            .with("mid", payload.mid.clone());
    }
    let text = payload
        .text
        .as_ref()
        .and_then(Value::as_str)
        .and_then(reply_text);
    match text {
        Some(text) => Line {
            later: Some(MuseJob {
                // Cloned: the job outlives this drain.
                session: id.clone(),
                pairing: cx.config.pairing_id.clone(),
                sent: payload.ts,
                act: Act::Say(text.to_owned()),
                message: Some((conv, mid)),
            }),
            ..Line::default()
        },
        _ => Line::agent(name, Outcome::Reply(ReplyResult::Malformed)),
    }
}

/// Open on Mac: ask the agent's locate seam WHICH live process is this session's interactive TUI, then
/// raise its window. No candidate, or several equally plausible ones, is a deliberate NO-OP: focusing the
/// wrong window is worse than doing nothing.
async fn focus_terminal(
    cx: &mut Cycle<'_>,
    dir: &Path,
    agent: &str,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Line {
    if !locate::has_locator(agent) {
        return Line::agent(agent, Outcome::Unsupported);
    }
    let located = locate::locate_tui_pid(agent, id, record, &cx.env.seams);
    let noted = located.reason.map(LocateReason::as_str);
    let Some(pid) = located.pid else {
        let outcome = if located.reason == Some(LocateReason::Ambiguous) {
            Outcome::Ambiguous
        } else {
            Outcome::NoCandidate
        };
        return Line::agent(agent, outcome)
            .with("reason", Some(noted.unwrap_or("no-candidate").into()));
    };
    let request = FocusRequest {
        agent,
        session_id: id,
        record,
    };
    let head = |outcome: Outcome| {
        Line::default()
            .with("agent", Some(agent.into()))
            .with("pid", Some(pid.0.into()))
            .with("result", Some(outcome.as_str().into()))
    };
    match cx.services.focus_terminal(pid, &request).await {
        FocusResult::Focused { via, reason } => {
            let released = release_focused_tui_user_input_hold(cx, dir, id, now);
            let mut line = head(Outcome::Focused)
                .with("via", Some(via.into()))
                .with("reason", reason.or(noted).map(Into::into))
                .with("releasedTuiInput", released.then_some(Value::Bool(true)));
            line.focused = true;
            line
        }
        FocusResult::Failed { reason } => {
            let outcome = match reason {
                "herdr-ambiguous" => Outcome::Ambiguous,
                "osascript-failed" => Outcome::OsascriptFailed,
                "unsupported" => Outcome::Unsupported,
                _ => Outcome::NoCandidate,
            };
            let focus_reason = if matches!(reason, "herdr-cli-failed" | "herdr-ambiguous") {
                Some(reason)
            } else {
                noted
            };
            head(outcome)
                .with("why", Some(reason.into()))
                .with("reason", focus_reason.map(Into::into))
        }
    }
}

/// `releaseFocusedTuiUserInputHold`: after a successful focus, release ONLY the specialized TUI
/// `request_user_input` `PreToolUse` hold.
///
/// A local Codex TUI has no app-server connection on which the helper can submit `Op::UserInputAnswer`, so
/// the phone must never be shown answer choices it cannot deliver. The special hold is identified by its
/// encrypted release-only card (Codex + `request_user_input` + NO `permissionQuestions`), and it must still
/// satisfy the same owner-pid and 10-minute TTL gate as the LAN state feed. The synthetic allow is handed
/// to the existing answer store; the hook emits updatedInput and Codex then opens its native picker. The
/// relay resolve is merely the split-brain cleanup/fail-open backstop and never gates local delivery.
fn release_focused_tui_user_input_hold(
    cx: &mut Cycle<'_>,
    dir: &Path,
    id: &SessionId,
    now: UnixMillis,
) -> bool {
    if !decision_hold_is_live(dir, id, now) {
        return false;
    }
    let Some(text) = read_decision_hold_text(dir, id) else {
        return false;
    };
    let mut scratch = None;
    let Some(card) = parse_hold(&text, &mut scratch)
        .and_then(|hold| open_object(&cx.config.e2e_key, hold.blob.non_empty()?))
    else {
        return false;
    };
    let text_of = |key: &str| card.get(key).and_then(Value::as_str);
    let Some(request_id) = text_of("permissionRequestId").filter(|r| !r.is_empty()) else {
        return false;
    };
    if text_of("status") != Some("decisionPending")
        || text_of("agent") != Some("codex")
        || text_of("permissionToolName") != Some("request_user_input")
        || card.contains_key("permissionQuestions")
    {
        return false;
    }
    let mut answer = JsonObject::new();
    answer.insert("requestId".to_owned(), request_id.into());
    answer.insert("decision".to_owned(), "allow".into());
    // Epoch SECONDS (the command `ts` is milliseconds).
    answer.insert("ts".to_owned(), now.0.div_euclid(1000).into());
    let Some(answer_blob) = seal_object(&cx.config.e2e_key, &answer) else {
        return false;
    };
    if !cx
        .services
        .store_lan_answer(request_id, &answer_blob, now.0)
    {
        return false;
    }
    resolve_on_relay(cx, request_id);
    true
}

/// `resolveOnRelay(config, requestId)`, fire-and-forget: local delivery already succeeded, and the
/// worker's poll-liveness sweep expires the card if this best-effort cleanup misses.
fn resolve_on_relay(cx: &Cycle<'_>, request_id: &str) {
    #[derive(Serialize)]
    struct Body<'a> {
        #[serde(rename = "requestId")]
        request_id: &'a str,
    }
    let Ok(body) = to_js_json(&Body { request_id }) else {
        return;
    };
    let auth = relay::Auth {
        pairing_id: &cx.config.pairing_id,
        pc_secret: &cx.config.pc_secret,
    };
    let request = relay::decision_resolve_request(
        &cx.config.url,
        auth,
        &PluginVersion::current(),
        body,
        RESOLVE_TIMEOUT,
    );
    // Cloned on purpose: the send outlives this drain on its own local task (the client is a shared
    // handle to one connection pool, not a copy of it).
    let client = cx.env.relay.clone();
    drop(tokio::task::spawn_local(async move {
        drop(client.send(&request).await);
    }));
}

#[cfg(test)]
// Unix only for now: these tests set and assert Unix file modes.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::crypto::SymmetricKey;
    use crate::crypto::vectors::{rows, str_at};
    use crate::helper::run::HelperState;
    use crate::helper::run::test_rig::Rig;

    /// A reply command's `mid` is keyed by `String(v)`, which walks nested arrays: one as deep as a command parse
    /// allows (the payload object, then 511 arrays) is keyed on the smallest stack.
    #[test]
    fn a_mid_nested_to_the_depth_limit_is_keyed_on_a_small_stack() {
        use crate::base::json::{MAX_DEPTH, deep};
        let key = deep::on_small_stack(|| {
            let text = format!(
                r#"{{"kind":"send-message","sessionId":"s","ts":1,"nonce":"n","mid":{}}}"#,
                deep::arrays(MAX_DEPTH - 1)
            );
            let Opened::Command(p) = parse_command_payload(&text) else {
                panic!("not a command");
            };
            js_string(p.mid.as_ref())
        });
        assert_eq!(key, "1");
    }

    #[test]
    fn golden_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-commands.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            if name.starts_with("extractCommands") {
                // The relay hands the body over as text; "no body" is the empty text.
                let body = input.get("body").map_or_else(String::new, Value::to_string);
                let got: Vec<Value> = extract_commands(&body)
                    .into_iter()
                    .map(|c| serde_json::json!({"id": c.id, "blob": c.blob}))
                    .collect();
                assert_eq!(Value::Array(got), row["expected"], "{name}");
            } else {
                let ts = input["ts"].as_f64().unwrap();
                let now = UnixMillis(input["now"].as_i64().unwrap());
                assert_eq!(
                    Value::Bool(command_is_fresh(ts, now)),
                    row["expected"],
                    "{name}"
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 15);
    }

    #[test]
    fn payload_shape() {
        let cmd = |text: &str| match parse_command_payload(text) {
            Opened::Command(p) => Some(*p),
            _ => None,
        };
        let p = cmd(r#"{"kind":"send-message","sessionId":"s","ts":1,"nonce":"n","mid":null}"#)
            .unwrap();
        assert_eq!(p.mid, Some(Value::Null), "a present null is kept");
        assert_eq!(p.text, None);
        assert_eq!(js_string(p.mid.as_ref()), "null");
        assert_eq!(js_string(None), "undefined");
        assert_eq!(js_string(Some(&serde_json::json!([1, null, "a"]))), "1,,a");
        assert_eq!(
            js_string(Some(&serde_json::json!({"a": 1}))),
            "[object Object]"
        );
        assert_eq!(parse_command_payload("not json"), Opened::NotJson);
        for bad in [
            r#"{"hello":1}"#,
            "5",
            "[1]",
            r#"{"kind":"","sessionId":"s","ts":1,"nonce":"n"}"#,
            r#"{"kind":"k","sessionId":"s","ts":"1","nonce":"n"}"#,
            r#"{"kind":"k","sessionId":"s","ts":1,"nonce":""}"#,
            r#"{"kind":"k","sessionId":7,"ts":1,"nonce":"n"}"#,
        ] {
            assert_eq!(parse_command_payload(bad), Opened::Malformed, "{bad}");
        }
    }

    #[test]
    fn buffer_is_bounded() {
        let mut state = CommandState::new();
        state.buffer(
            (0..40)
                .map(|i| SealedCommand {
                    id: format!("c{i}"),
                    blob: "b".to_owned(),
                })
                .collect(),
        );
        assert_eq!(state.buffer.len(), COMMAND_BUFFER_MAX);
        state.accept_lan(LanCommand {
            nonce: "n".to_owned(),
            blob: "b".to_owned(),
        });
        assert_eq!(
            state.buffer.len(),
            COMMAND_BUFFER_MAX,
            "a full buffer drops a LAN command"
        );
        state.buffer.clear();
        state.accept_lan(LanCommand {
            nonce: "n".to_owned(),
            blob: "b".to_owned(),
        });
        assert_eq!(state.buffer[0].id, "lan:n");
    }

    /// The shared paired-helper rig (no network is reached: the cases below never post), plus the
    /// command sealing and the one-drain run these tests need.
    impl Rig {
        fn seal(&self, plain: &Value) -> String {
            blob::seal(&self.key, plain.to_string().as_bytes()).unwrap()
        }

        fn command(&self, kind: &str, session: &str, nonce: &str, extra: &Value) -> String {
            let mut plain = serde_json::json!({
                "kind": kind, "sessionId": session, "ts": self.env.now().0, "nonce": nonce,
            });
            for (k, v) in extra.as_object().unwrap() {
                plain[k] = v.clone();
            }
            self.seal(&plain)
        }

        /// Buffer `commands` and run one drain, as the loop does after a sweep.
        fn drain(&self, commands: Vec<(&str, String)>) -> Vec<Value> {
            let mut state = HelperState::new();
            buffer(&mut state, commands);
            self.cycle(&mut state, async |cx| drain(cx).await);
            self.take_trace()
        }
    }

    fn buffer(state: &mut HelperState, commands: Vec<(&str, String)>) {
        state.commands.buffer(
            commands
                .into_iter()
                .map(|(id, blob)| SealedCommand {
                    id: id.to_owned(),
                    blob,
                })
                .collect(),
        );
    }

    fn summary(lines: &[Value]) -> Vec<(String, String, Option<String>)> {
        lines
            .iter()
            .map(|l| {
                (
                    l["id"].as_str().unwrap().to_owned(),
                    l["result"].as_str().unwrap().to_owned(),
                    l["why"].as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    #[test]
    fn drain_validates_in_order_with_real_sealed_blobs() {
        let rig = Rig::new("drain-order");
        let working = serde_json::json!({"pid": std::process::id(), "ts": rig.env.now().0, "lastEvent": "working", "op": "update"});
        rig.record("s1", &working);
        rig.record("s2", &working);
        rig.record(
            "done",
            &serde_json::json!({"pid": std::process::id(), "op": "done", "lastEvent": "done"}),
        );
        let none = serde_json::json!({});
        let flag = rig.command("interrupt-session", "s1", "n1", &none);
        let foreign = blob::seal(
            &SymmetricKey::from_slice(&[9u8; 32]).unwrap(),
            br#"{"kind":"interrupt-session","sessionId":"s1","ts":1,"nonce":"f"}"#,
        )
        .unwrap();
        let stale_ts = rig.env.now().0 - 121_000;
        let lines = rig.drain(vec![
            ("c1", flag.clone()),
            ("c1", flag.clone()),
            ("c2", foreign),
            ("c3", blob::seal(&rig.key, b"not json").unwrap()),
            ("c4", rig.seal(&serde_json::json!({"hello": 1}))),
            ("c5", rig.command("rm-rf", "s1", "n5", &none)),
            (
                "c6",
                rig.command(
                    "interrupt-session",
                    "s1",
                    "n6",
                    &serde_json::json!({"ts": stale_ts}),
                ),
            ),
            ("c7", flag),
            ("c8", rig.command("interrupt-session", "nope", "n8", &none)),
            ("c9", rig.command("interrupt-session", "s2", "n9", &none)),
            ("c10", rig.command("interrupt-session", "s2", "n10", &none)),
            (
                "c11",
                rig.command("interrupt-session", "done", "n11", &none),
            ),
        ]);
        let s = |id: &str, r: &str, w: Option<&str>| {
            (id.to_owned(), r.to_owned(), w.map(str::to_owned))
        };
        assert_eq!(
            summary(&lines),
            [
                s("c1", "interrupt-flagged", None),
                s("c1", "duplicate", Some("id")),
                s("c2", "decrypt-failed", None),
                s("c3", "decrypt-failed", None),
                s("c4", "malformed", None),
                s("c5", "bad-kind", None),
                s("c6", "stale", None),
                s("c7", "replay", None),
                s("c8", "unknown-session", None),
                s("c9", "interrupt-flagged", None),
                s("c10", "duplicate", Some("batch")),
                s("c11", "not-running", None),
            ]
        );
        let keys: Vec<&str> = lines[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "ts",
                "pid",
                "event",
                "id",
                "sessionId",
                "kind",
                "agent",
                "result"
            ]
        );
        assert!(lines[6]["age"].as_f64().unwrap() >= 121_000.0);
        assert!(
            !lines[2].as_object().unwrap().contains_key("sessionId"),
            "nothing is known before the tag check"
        );
        assert!(rig.sessions().join("s1.interrupt").exists());
        assert!(rig.sessions().join("s2.interrupt").exists());
        assert!(!rig.sessions().join("done.interrupt").exists());
        assert!(rig.dir.path().exists());
    }

    #[test]
    fn replies_route_per_agent_and_focus_without_locator_is_unsupported() {
        let rig = Rig::new("drain-replies");
        let now = rig.env.now().0;
        let pid = std::process::id();
        rig.record("ag1", &serde_json::json!({"agent": "antigravity", "pid": pid, "ts": now, "lastEvent": "working"}));
        rig.record(
            "cur",
            &serde_json::json!({"agent": "cursor", "pid": pid, "ts": now, "lastEvent": "working"}),
        );
        let send = |mid: &str, nonce: &str| {
            rig.command(
                "send-message",
                "ag1",
                nonce,
                &serde_json::json!({"mid": mid, "text": "hi"}),
            )
        };
        let lines = rig.drain(vec![
            ("c1", send("mid-aaaaaaaa", "n1")),
            ("c2", send("mid-bbbbbbbb", "n2")),
            ("c3", send("mid-bbbbbbbb", "n3")),
            (
                "c4",
                rig.command(
                    "send-message",
                    "ag1",
                    "n4",
                    &serde_json::json!({"mid": "short", "text": "hi"}),
                ),
            ),
            (
                "c5",
                rig.command("focus-terminal", "cur", "n5", &serde_json::json!({})),
            ),
            (
                "c6",
                rig.command(
                    "cancel-message",
                    "ag1",
                    "n6",
                    &serde_json::json!({"mid": "mid-aaaaaaaa"}),
                ),
            ),
        ]);
        let s = |id: &str, r: &str, w: Option<&str>| {
            (id.to_owned(), r.to_owned(), w.map(str::to_owned))
        };
        assert_eq!(
            summary(&lines),
            [
                s("c1", "reply-queued", None),
                s("c2", "reply-queued", None),
                s("c3", "duplicate", Some("batch")),
                s("c4", "malformed", None),
                s("c5", "unsupported", None),
                s("c6", "reply-cancelled", None),
            ]
        );
        assert_eq!(lines[0]["mid"], "mid-aaaaaaaa");
        assert_eq!(lines[4]["agent"], "cursor");
        let receipt = |mid: &str| {
            std::fs::read_to_string(rig.sessions().join(format!("ag1.{mid}.agy-reply"))).unwrap()
        };
        assert_eq!(receipt("mid-aaaaaaaa"), "c");
        assert_eq!(receipt("mid-bbbbbbbb"), "q");
    }

    /// The ping helpers: a sealed ping as the phone builds it, and the drain's command lines only (the
    /// pong POST's own `pong` line may or may not have landed before the cycle ended).
    impl Rig {
        fn ping(&self, nonce: &str, ts: i64) -> String {
            self.seal(&serde_json::json!({"kind": "ping", "ts": ts, "nonce": nonce}))
        }

        fn drain_lines(
            &self,
            state: &mut HelperState,
            commands: Vec<(&str, String)>,
        ) -> Vec<Value> {
            buffer(state, commands);
            self.cycle(state, async |cx| drain(cx).await);
            self.take_trace()
                .into_iter()
                .filter(|l| l["event"] == "focus-terminal")
                .collect()
        }
    }

    fn results(lines: &[Value]) -> Vec<(String, String)> {
        lines
            .iter()
            .map(|l| {
                (
                    l["id"].as_str().unwrap().to_owned(),
                    l["result"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// NOM-293: a valid ping is answered (`pong`, with the leg that delivered it) and does nothing else: no
    /// session is named or read, the sessions folder is byte-for-byte as it was, no flag or receipt appears.
    #[test]
    fn a_ping_is_answered_and_touches_nothing_else() {
        let rig = Rig::new("ping-ok");
        let now = rig.env.now().0;
        let record = serde_json::json!({"pid": std::process::id(), "ts": now, "lastEvent": "working", "op": "update"});
        rig.record("s1", &record);
        let before = std::fs::read(rig.sessions().join("s1.json")).unwrap();
        let mut state = HelperState::new();
        let lines = rig.drain_lines(
            &mut state,
            vec![("c1", rig.ping("p1", now)), ("lan:x", rig.ping("p2", now))],
        );
        assert_eq!(
            results(&lines),
            [
                ("c1".into(), "pong".into()),
                ("lan:x".into(), "pong".into())
            ]
        );
        assert_eq!(
            (&lines[0]["via"], &lines[1]["via"]),
            (&"relay".into(), &"lan".into())
        );
        let keys: Vec<&str> = lines[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            ["ts", "pid", "event", "id", "kind", "result", "via"],
            "no sessionId, no agent"
        );
        let mut names: Vec<String> = std::fs::read_dir(rig.sessions())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["s1.json"]);
        assert_eq!(
            std::fs::read(rig.sessions().join("s1.json")).unwrap(),
            before
        );
        assert_eq!(state.commands.seen_nonces.len(), 2);
    }

    /// The pong the phone reads: `{nonce, recvAt, via}` in that order, sealed under the pairing key, inside
    /// the worker's 1024-character blob limit even at the longest nonce.
    #[test]
    fn the_pong_is_sealed_nonce_recv_at_and_via() {
        let rig = Rig::new("ping-pong");
        let nonce = "n".repeat(PING_NONCE_MAX);
        let body = pong_body(&rig.key, &nonce, UnixMillis(1_765_000_000_123), "relay").unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        let sealed = body["blob"].as_str().unwrap();
        assert!(sealed.len() <= 1024);
        assert_eq!(
            body.as_object().unwrap().len(),
            1,
            "the body is {{blob}} only"
        );
        let plain = String::from_utf8(blob::open(&rig.key, sealed).unwrap()).unwrap();
        assert_eq!(
            plain,
            format!(r#"{{"nonce":"{nonce}","recvAt":1765000000123,"via":"relay"}}"#)
        );
    }

    /// A ping is exactly `{kind, ts, nonce}`: any other key (even `sessionId`), a missing or empty nonce, a
    /// nonce over the cap, or a ts that is not a number is malformed and never answered. (A repeated key reads as
    /// `JSON.parse` reads it, last value wins, as for every command.)
    #[test]
    fn a_ping_with_any_extra_field_is_rejected() {
        assert_eq!(
            parse_command_payload(r#"{"kind":"ping","ts":5,"nonce":"n"}"#),
            Opened::Ping(Ping {
                ts: 5.0,
                nonce: "n".to_owned()
            })
        );
        let long = "n".repeat(PING_NONCE_MAX + 1);
        for bad in [
            r#"{"kind":"ping","ts":5,"nonce":"n","sessionId":"s1"}"#.to_owned(),
            r#"{"kind":"ping","ts":5,"nonce":"n","sentAt":5}"#.to_owned(),
            r#"{"kind":"ping","ts":5,"nonce":"n","mid":null}"#.to_owned(),
            r#"{"kind":"ping","ts":5}"#.to_owned(),
            r#"{"kind":"ping","ts":5,"nonce":""}"#.to_owned(),
            r#"{"kind":"ping","ts":"5","nonce":"n"}"#.to_owned(),
            r#"{"kind":"ping","nonce":"n"}"#.to_owned(),
            r#"{"kind":"ping","ts":5,"nonce":7}"#.to_owned(),
            format!(r#"{{"kind":"ping","ts":5,"nonce":"{long}"}}"#),
        ] {
            assert_eq!(parse_command_payload(&bad), Opened::Malformed, "{bad}");
        }
        let rig = Rig::new("ping-extra");
        let now = rig.env.now().0;
        let extra = rig.seal(
            &serde_json::json!({"kind": "ping", "ts": now, "nonce": "p1", "sessionId": "s1"}),
        );
        let mut state = HelperState::new();
        let lines = rig.drain_lines(&mut state, vec![("c1", extra)]);
        assert_eq!(results(&lines), [("c1".into(), "malformed".into())]);
        assert!(
            state.commands.seen_nonces.is_empty(),
            "a refused ping costs no nonce"
        );
    }

    /// Stale (older than 120 s, or more than 30 s ahead) and replayed pings are refused like every command;
    /// one ping delivered over LAN and the worker (the same blob) is answered once.
    #[test]
    fn stale_and_replayed_pings_are_refused_and_two_legs_answer_once() {
        let rig = Rig::new("ping-gates");
        let now = rig.env.now().0;
        let both = rig.ping("p3", now);
        let mut state = HelperState::new();
        let lines = rig.drain_lines(
            &mut state,
            vec![
                ("c1", rig.ping("p1", now - 121_000)),
                ("c2", rig.ping("p2", now + 31_000)),
                ("lan:p3", both.clone()),
                ("c3", both.clone()),
            ],
        );
        let more = rig.drain_lines(&mut state, vec![("c4", both)]);
        assert_eq!(
            results(&lines),
            [
                ("c1".into(), "stale".into()),
                ("c2".into(), "stale".into()),
                ("lan:p3".into(), "pong".into()),
                ("c3".into(), "replay".into()),
            ]
        );
        assert_eq!(results(&more), [("c4".into(), "replay".into())]);
        assert!(lines[0]["age"].as_f64().unwrap() >= 121_000.0);
    }

    /// At most 10 pings a minute are answered; the 11th is refused BEFORE its nonce is remembered, so a
    /// flood never fills the replay set the real commands share. Real commands are not rate-limited.
    #[test]
    fn the_ping_rate_limit_holds() {
        let rig = Rig::new("ping-limit");
        let now = rig.env.now().0;
        rig.record(
            "s1",
            &serde_json::json!({"pid": std::process::id(), "ts": now, "lastEvent": "working", "op": "update"}),
        );
        let mut commands: Vec<(String, String)> = (0..=PINGS_PER_WINDOW_MAX)
            .map(|i| (format!("c{i}"), rig.ping(&format!("p{i}"), now)))
            .collect();
        commands.push((
            "int".to_owned(),
            rig.command("interrupt-session", "s1", "i1", &serde_json::json!({})),
        ));
        let mut state = HelperState::new();
        let lines = rig.drain_lines(
            &mut state,
            commands
                .iter()
                .map(|(id, b)| (id.as_str(), b.clone()))
                .collect(),
        );
        let got: Vec<String> = results(&lines).into_iter().map(|(_, r)| r).collect();
        let mut want = vec!["pong"; PINGS_PER_WINDOW_MAX];
        want.extend(["rate-limited", "interrupt-flagged"]);
        assert_eq!(got, want);
        assert_eq!(state.commands.seen_nonces.len(), PINGS_PER_WINDOW_MAX + 1);

        // The window slides, and a clock stepped back frees it rather than blocking for hours.
        let mut budget = PingBudget::default();
        for i in 0..PINGS_PER_WINDOW_MAX {
            assert!(budget.has_room(UnixMillis(1_000 + i64::try_from(i).unwrap())));
            budget.spend(UnixMillis(1_000 + i64::try_from(i).unwrap()));
        }
        assert!(!budget.has_room(UnixMillis(1_000 + PING_WINDOW_MS - 1)));
        assert!(
            budget.has_room(UnixMillis(1_000 + PING_WINDOW_MS)),
            "the oldest left the window"
        );
        assert!(
            budget.has_room(UnixMillis(500)),
            "the clock stepped back past every entry"
        );
        assert_eq!(budget.answered.len(), 0);
    }

    /// The app's list of agents is as strict as a ping: exactly its four keys, short names, no session.
    #[test]
    fn app_agents_is_its_own_strict_shape() {
        let open = |agents: &str, more: &str| {
            parse_command_payload(&format!(
                r#"{{"kind":"app-agents","ts":5,"nonce":"n","agents":{agents}{more}}}"#
            ))
        };
        assert_eq!(
            open(r#"["claude","muse"]"#, ""),
            Opened::AppAgents(AppAgents {
                ping: Ping {
                    ts: 5.0,
                    nonce: "n".to_owned()
                },
                agents: vec!["claude".to_owned(), "muse".to_owned()],
            })
        );
        let many = format!("[{}]", vec![r#""a""#; APP_AGENTS_MAX + 1].join(","));
        for (agents, more) in [
            (r#"["muse"]"#, r#","sessionId":"s""#),
            (r#""muse""#, ""),
            (r#"[""]"#, ""),
            (many.as_str(), ""),
        ] {
            assert_eq!(open(agents, more), Opened::Malformed, "{agents}{more}");
        }
    }

    /// NOM-309: `usage-refresh` has the ping's strict shape and gates (fresh, nonce), plus at most one per
    /// minute, refused BEFORE its nonce is remembered. With no collector running (this rig starts none) the
    /// accepted one is `unsupported`; it names and touches no session.
    #[test]
    fn a_usage_refresh_is_strict_fresh_and_once_a_minute() {
        let refresh = |ts: i64, nonce: &str| serde_json::json!({"kind": "usage-refresh", "ts": ts, "nonce": nonce});
        assert_eq!(
            parse_command_payload(r#"{"kind":"usage-refresh","ts":5,"nonce":"n"}"#),
            Opened::UsageRefresh(Ping {
                ts: 5.0,
                nonce: "n".to_owned()
            })
        );
        assert_eq!(
            parse_command_payload(r#"{"kind":"usage-refresh","ts":5,"nonce":"n","sessionId":"s"}"#),
            Opened::Malformed
        );
        let rig = Rig::new("usage-refresh");
        let now = rig.env.now().0;
        let mut state = HelperState::new();
        let lines = rig.drain_lines(
            &mut state,
            vec![
                ("c1", rig.seal(&refresh(now - 121_000, "u0"))),
                ("c2", rig.seal(&refresh(now, "u1"))),
                ("c3", rig.seal(&refresh(now, "u2"))),
            ],
        );
        assert_eq!(
            results(&lines),
            [
                ("c1".into(), "stale".into()),
                ("c2".into(), "unsupported".into()),
                ("c3".into(), "rate-limited".into()),
            ]
        );
        assert_eq!(lines[1]["kind"], USAGE_REFRESH_KIND);
        assert!(lines[1].get("sessionId").is_none());
        assert_eq!(
            state.commands.seen_nonces.len(),
            1,
            "the refused one costs no nonce"
        );
        // A minute later the next one is accepted; a clock stepped back does not block it either.
        state.commands.usage_refreshed_at = Some(UnixMillis(now - USAGE_REFRESH_GAP_MS));
        let later = rig.drain_lines(&mut state, vec![("c4", rig.seal(&refresh(now, "u3")))]);
        assert_eq!(results(&later), [("c4".into(), "unsupported".into())]);
        state.commands.usage_refreshed_at = Some(UnixMillis(now + 3_600_000));
        let back = rig.drain_lines(&mut state, vec![("c5", rig.seal(&refresh(now, "u4")))]);
        assert_eq!(results(&back), [("c5".into(), "unsupported".into())]);
    }

    /// `activity-refresh` has the usage refresh's strict shape and gates, and at most 8 an hour (the relay
    /// takes 12 activity uploads an hour). This rig runs no activity loop: an accepted one is `unsupported`.
    #[test]
    fn an_activity_refresh_is_strict_fresh_and_within_its_budget() {
        let refresh = |ts: i64, nonce: &str| serde_json::json!({"kind": "activity-refresh", "ts": ts, "nonce": nonce});
        assert_eq!(
            parse_command_payload(r#"{"kind":"activity-refresh","ts":5,"nonce":"n"}"#),
            Opened::ActivityRefresh(Ping {
                ts: 5.0,
                nonce: "n".to_owned()
            })
        );
        assert_eq!(
            parse_command_payload(
                r#"{"kind":"activity-refresh","ts":5,"nonce":"n","sessionId":"s"}"#
            ),
            Opened::Malformed
        );
        let rig = Rig::new("activity-refresh");
        let now = rig.env.now().0;
        let mut state = HelperState::new();
        let accepted = rig.seal(&refresh(now, "a1"));
        let lines = rig.drain_lines(
            &mut state,
            vec![
                ("c1", rig.seal(&refresh(now - 121_000, "a0"))),
                ("c2", accepted.clone()),
                ("c3", rig.seal(&refresh(now, "a2"))),
            ],
        );
        assert_eq!(
            results(&lines),
            [
                ("c1".into(), "stale".into()),
                ("c2".into(), "unsupported".into()),
                ("c3".into(), "rate-limited".into()),
            ]
        );
        assert_eq!(lines[1]["kind"], ACTIVITY_REFRESH_KIND);
        assert!(lines[1].get("sessionId").is_none());
        assert_eq!(
            state.commands.seen_nonces.len(),
            1,
            "the refused one costs no nonce"
        );
        assert!(
            state.commands.usage_refreshed_at.is_none(),
            "a usage refresh has its own budget"
        );
        // The same sealed command again, once the minute is over: a replay.
        state.commands.activity_refreshes = ActivityRefreshBudget::default();
        let again = rig.drain_lines(&mut state, vec![("c4", accepted)]);
        assert_eq!(results(&again), [("c4".into(), "replay".into())]);

        let mut budget = ActivityRefreshBudget::default();
        let mut at = 1_000_000;
        for _ in 0..ACTIVITY_REFRESHES_PER_WINDOW_MAX {
            assert!(budget.has_room(UnixMillis(at)));
            budget.spend(UnixMillis(at));
            assert!(!budget.has_room(UnixMillis(at + ACTIVITY_REFRESH_GAP_MS - 1)));
            at += ACTIVITY_REFRESH_GAP_MS;
        }
        assert!(!budget.has_room(UnixMillis(at)), "the hour's share is used");
        assert!(
            budget.has_room(UnixMillis(1_000_000 + ACTIVITY_REFRESH_WINDOW_MS)),
            "the oldest left the window"
        );
        assert!(
            budget.has_room(UnixMillis(500)),
            "the clock stepped back past every entry"
        );
    }

    /// WDA-59: an empty buffer costs nothing: the drain returns 0 at once, writes no trace line and touches
    /// no gate state (nothing is decrypted, no id or nonce is remembered). A non-empty buffer is TAKEN whole
    /// (TypeScript's synchronous splice): the drain leaves it empty, so no command is ever drained twice.
    #[test]
    fn an_empty_buffer_costs_nothing_and_a_drain_takes_the_whole_buffer() {
        let rig = Rig::new("drain-empty");
        let mut state = HelperState::new();
        let focused = rig.cycle(&mut state, async |cx| drain(cx).await);
        assert_eq!(focused, 0);
        assert!(
            rig.take_trace().is_empty(),
            "no trace line for an empty buffer"
        );
        assert!(state.commands.executed_ids.is_empty(), "no id remembered");
        assert!(state.commands.seen_nonces.is_empty(), "nothing decrypted");

        let none = serde_json::json!({});
        buffer(
            &mut state,
            vec![
                ("c1", rig.command("interrupt-session", "gone1", "n1", &none)),
                ("c2", rig.command("interrupt-session", "gone2", "n2", &none)),
            ],
        );
        let focused = rig.cycle(&mut state, async |cx| drain(cx).await);
        assert_eq!(focused, 0);
        assert!(
            state.commands.buffer.is_empty(),
            "the drain took the buffer"
        );
        assert_eq!(rig.take_trace().len(), 2);
        assert_eq!(state.commands.seen_nonces.len(), 2);
    }

    /// WDA-66: error containment. One command whose action fails (the interrupt flag cannot be written:
    /// the sessions dir is read-only) is traced `no-candidate` why `error`, and every later command in the
    /// batch still runs through its gates and its action.
    #[test]
    fn a_failing_command_is_contained_and_the_rest_of_the_batch_runs() {
        use std::os::unix::fs::PermissionsExt;
        let rig = Rig::new("drain-contain");
        let now = rig.env.now().0;
        let pid = std::process::id();
        rig.record(
            "s1",
            &serde_json::json!({"pid": pid, "ts": now, "lastEvent": "working", "op": "update"}),
        );
        rig.record(
            "done",
            &serde_json::json!({"pid": pid, "op": "done", "lastEvent": "done"}),
        );
        rig.record(
            "cur",
            &serde_json::json!({"agent": "cursor", "pid": pid, "ts": now, "lastEvent": "working"}),
        );
        let none = serde_json::json!({});
        let commands = vec![
            ("c1", rig.command("interrupt-session", "s1", "n1", &none)),
            ("c2", rig.command("interrupt-session", "done", "n2", &none)),
            ("c3", rig.command("interrupt-session", "nope", "n3", &none)),
            ("c4", rig.command("focus-terminal", "cur", "n4", &none)),
        ];
        let sessions = rig.sessions();
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o500)).unwrap();
        // Root writes into a 0500 dir anyway; the failure only exists for an ordinary user.
        let writable = std::fs::write(sessions.join("probe"), b"").is_ok();
        let lines = if writable {
            Vec::new()
        } else {
            rig.drain(commands)
        };
        std::fs::set_permissions(&sessions, std::fs::Permissions::from_mode(0o700)).unwrap();
        if writable {
            return;
        }
        let s = |id: &str, r: &str, w: Option<&str>| {
            (id.to_owned(), r.to_owned(), w.map(str::to_owned))
        };
        assert_eq!(
            summary(&lines),
            [
                s("c1", "no-candidate", Some("error")),
                s("c2", "not-running", None),
                s("c3", "unknown-session", None),
                s("c4", "unsupported", None),
            ]
        );
        let keys: Vec<&str> = lines[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "ts",
                "pid",
                "event",
                "id",
                "sessionId",
                "kind",
                "result",
                "why"
            ],
            "the error line is the base plus result and why, as TypeScript's catch writes it"
        );
        assert!(!sessions.join("s1.interrupt").exists());
    }

    /// WDA-68: drains never overlap. Every drain takes the loop's one `&mut Cycle` and is awaited in place
    /// (the sweep's per-record LAN drain, the loop's drain after the sweep, the pause's LAN drain), so the
    /// borrow checker forbids a second drain while one runs. What that guarantees, in order: drains
    /// requested back to back run strictly one after another, each batch's lines all written before the
    /// next batch starts; a LAN drain takes EVERY command queued so far (and anything the worker buffered)
    /// in one batch; a drain with nothing new writes nothing.
    #[test]
    fn drains_requested_back_to_back_run_strictly_one_after_another() {
        use crate::helper::run::serve_pushed_commands;
        use crate::lan::ops::LanCommand;
        let rig = Rig::new("drain-serial");
        let now = rig.env.now().0;
        let working = serde_json::json!({"pid": std::process::id(), "ts": now, "lastEvent": "working", "op": "update"});
        for id in ["s1", "s2", "s3", "s4", "s5"] {
            rig.record(id, &working);
        }
        let none = serde_json::json!({});
        let lan = |nonce: &str, session: &str| LanCommand {
            nonce: nonce.to_owned(),
            blob: rig.command("interrupt-session", session, nonce, &none),
        };
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let mut state = HelperState::new();
        state.lan_commands = Some(rx);
        buffer(
            &mut state,
            vec![("w1", rig.command("interrupt-session", "s1", "w1", &none))],
        );
        for (nonce, session) in [("n2", "s2"), ("n3", "s3"), ("n4", "s4")] {
            tx.try_send(lan(nonce, session)).unwrap();
        }
        let ids = |lines: &[Value]| -> Vec<String> {
            lines
                .iter()
                .map(|l| l["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let (first, idle, back_to_back) = rig.cycle(&mut state, async |cx| {
            serve_pushed_commands(cx).await;
            let first = rig.take_trace();
            serve_pushed_commands(cx).await;
            drain(cx).await;
            let idle = rig.take_trace();
            buffer(
                cx.state,
                vec![("w5", rig.command("interrupt-session", "s5", "w5", &none))],
            );
            drain(cx).await;
            tx.try_send(lan("n6", "s1")).unwrap();
            serve_pushed_commands(cx).await;
            (first, idle, rig.take_trace())
        });
        assert_eq!(ids(&first), ["w1", "lan:n2", "lan:n3", "lan:n4"]);
        assert!(idle.is_empty(), "nothing new: no line");
        assert_eq!(
            ids(&back_to_back),
            ["w5", "lan:n6"],
            "the second drain starts after the first has written its last line"
        );
        assert_eq!(state.commands.buffer.len(), 0);
    }
}
