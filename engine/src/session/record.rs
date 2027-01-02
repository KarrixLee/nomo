//! Session records `sessions/<id>.json`: the whole-record rewrite every hook does, the tolerant read, and
//! the read-modify-write patches other writers make (`hook.ts` `trackSessionAt`; `shared.ts` `readRecord`,
//! `stampPermissionDetailFullAt`, `settleDecisionHoldRecordAt`; `outbox.ts` `markDoneDeliveredAt`,
//! `markUpdatePendingAt`).
//!
//! Two rules make old files readable and new files acceptable to 2.5.3 (plan 5.1):
//! - a record is read tolerantly and rewritten KEEPING unknown keys in place: a patch keeps an existing
//!   key's slot and appends a new key last, exactly as `{...record, key}` does;
//! - clearing a marker REMOVES the key, never writes `null` (readers test `=== true` / `typeof`).
//!
//! The record is the one genuinely open on-disk format (any writer of any version may have added keys),
//! so it is held as an ordered JSON object with typed accessors, and every write goes through
//! [`crate::base::json::to_js_json`] so a TypeScript-written record round-trips byte for byte.

use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::SessionId;
use super::folder::{FolderIdentity, FolderPin};
use crate::agents::Agent;
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonError, JsonObject, parse_object, remove_key, set_key, to_js_json};
use crate::base::procs::Pid;
use crate::wire::blob::Status;
use crate::wire::envelope::{AttentionKind, Op, Prio};

/// A record carries at most two unabridged texts of 262,144 code points (up to 4 bytes each) plus small
/// fields; anything larger is not a record and is not loaded.
const RECORD_READ_LIMIT: usize = 4 * 1024 * 1024 + 64 * 1024;

/// The record file of a session (`<dir>/<id>.json`).
pub fn record_path(sessions_dir: &Path, session_id: &SessionId) -> PathBuf {
    sessions_dir.join(format!("{}.json", session_id.as_str()))
}

/// An existing record, keys in their on-disk order.
#[derive(Clone, PartialEq)]
pub struct Record {
    obj: JsonObject,
}

/// Fields whose text is the user's own content (a whole plan, a whole command or file edit) or a sealed
/// blob: `Debug` shows that they exist, never what they hold.
const REDACTED_IN_DEBUG: &[&str] = &[
    "planFull",
    "permissionDetailFull",
    "permissionQuestionsFull",
    "blob",
    "title",
    "origin",
];

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut map = f.debug_map();
        for (key, value) in &self.obj {
            if REDACTED_IN_DEBUG.contains(&key.as_str()) {
                map.entry(key, &"<redacted>");
            } else {
                map.entry(key, value);
            }
        }
        map.finish()
    }
}

/// A value a patch writes. `Absent` removes the key (what spreading `undefined` serialises to).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FieldValue<'a> {
    Text(&'a str),
    Int(i64),
    Bool(bool),
    Absent,
}

impl Record {
    /// `JSON.parse` of the text when it is an object; anything else reads as no record.
    pub fn parse(text: &str) -> Option<Record> {
        parse_object(text).map(|obj| Record { obj })
    }

    /// `readRecord`: the record of `session_id`, or `None` when absent, unreadable, oversized or not a
    /// JSON object.
    pub fn read(sessions_dir: &Path, session_id: &SessionId) -> Option<Record> {
        Record::parse(
            &fsx::read_limited(&record_path(sessions_dir, session_id), RECORD_READ_LIMIT).ok()?,
        )
    }

    /// The exact JSON text TypeScript's `JSON.stringify(record)` would write.
    ///
    /// # Errors
    ///
    /// Only if serialisation fails (a parsed record always serialises).
    pub fn to_json(&self) -> Result<String, JsonError> {
        to_js_json(&self.obj)
    }

    /// Atomic 0600 write: the record holds the hostname, the cwd and the absolute transcript path.
    ///
    /// # Errors
    ///
    /// The atomic write's I/O error.
    pub fn write(&self, sessions_dir: &Path, session_id: &SessionId) -> io::Result<()> {
        let text = self.to_json().map_err(io::Error::other)?;
        fsx::atomic_write(
            &record_path(sessions_dir, session_id),
            text.as_bytes(),
            Some(MODE_OWNER_ONLY),
        )
    }

    /// Apply `{...record, ...patch}`: existing keys keep their slot, new keys go last, `Absent` removes.
    pub fn patch(&mut self, fields: &[(&str, FieldValue<'_>)]) {
        for (key, value) in fields {
            match value {
                FieldValue::Text(s) => set_key(&mut self.obj, key, (*s).into()),
                FieldValue::Int(n) => set_key(&mut self.obj, key, (*n).into()),
                FieldValue::Bool(b) => set_key(&mut self.obj, key, (*b).into()),
                FieldValue::Absent => {
                    remove_key(&mut self.obj, key);
                }
            }
        }
    }

    /// Any key's value, verbatim (`record[key]`), for the helper's nets that read keys this module has no
    /// named accessor for. `None` when absent.
    pub fn field(&self, key: &str) -> Option<&serde_json::Value> {
        self.obj.get(key)
    }

    /// `typeof record[key] === "number"` (a finite number: D11 reads `1e400` as absent).
    pub fn number_field(&self, key: &str) -> Option<f64> {
        self.number(key)
    }

    /// `typeof record[key] === "string"`.
    pub fn text_field(&self, key: &str) -> Option<&str> {
        self.text(key)
    }

    /// `record[key] === true`.
    pub fn flag(&self, key: &str) -> bool {
        self.is_true(key)
    }

    /// The ordered object, for a writer that builds a new record from this one (`{...record, …}` with
    /// open values a [`FieldValue`] cannot carry).
    pub fn as_object(&self) -> &JsonObject {
        &self.obj
    }

    /// A record from an ordered object (the inverse of [`Record::as_object`]).
    pub fn from_object(obj: JsonObject) -> Self {
        Record { obj }
    }

    /// Set any JSON value, keeping an existing key's slot (`{...record, [key]: value}`).
    pub fn set_value(&mut self, key: &str, value: serde_json::Value) {
        set_key(&mut self.obj, key, value);
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.obj.get(key).and_then(serde_json::Value::as_str)
    }

    fn number(&self, key: &str) -> Option<f64> {
        self.obj.get(key).and_then(serde_json::Value::as_f64)
    }

    fn is_true(&self, key: &str) -> bool {
        self.obj.get(key) == Some(&serde_json::Value::Bool(true))
    }

    /// The session's agent process.
    pub fn pid(&self) -> Option<Pid> {
        self.number("pid").and_then(Pid::from_f64)
    }
    /// The write time (`typeof record.ts === "number"`).
    pub fn ts(&self) -> Option<UnixMillis> {
        self.number("ts").and_then(UnixMillis::from_js)
    }
    pub fn op(&self) -> Option<Op> {
        self.text("op").and_then(Op::parse)
    }
    /// `record.prio`: `None` for anything but the two wire values (TypeScript compares `=== 1`).
    pub fn prio(&self) -> Option<Prio> {
        match self
            .number("prio")
            .and_then(crate::base::jsstr::js_exact_integer)
        {
            Some(1) => Some(Prio::High),
            Some(0) => Some(Prio::Normal),
            _ => None,
        }
    }
    pub fn blob(&self) -> Option<&str> {
        self.text("blob")
    }
    pub fn last_event(&self) -> Option<&str> {
        self.text("lastEvent")
    }
    /// The stored agent literal. Absent means Claude; an unknown literal from a newer integration is kept
    /// verbatim and never coerced (`AgentKindWire`).
    pub fn agent_literal(&self) -> Option<&str> {
        self.text("agent")
    }
    /// `agentKindOf`: a missing, empty or non-string `agent` is corrupt, not unknown, and keeps the
    /// historical Claude default (NOM-234: `agent: ""` read as an unknown agent was never idle-reaped);
    /// any other literal this build does not know is `None` (passed through, never coerced).
    pub fn agent(&self) -> Option<Agent> {
        match self.agent_literal() {
            None | Some("") => Some(Agent::Claude),
            Some(literal) => Agent::parse(literal),
        }
    }
    pub fn title(&self) -> Option<&str> {
        self.text("title")
    }
    pub fn model(&self) -> Option<&str> {
        self.text("model")
    }
    pub fn pairing_id(&self) -> Option<&str> {
        self.text("pairingId")
    }
    pub fn plugin_version(&self) -> Option<&str> {
        self.text("pluginVersion")
    }
    pub fn last_env_ts(&self) -> Option<UnixMillis> {
        self.number("lastEnvTs").and_then(UnixMillis::from_js)
    }
    /// The latest ts the relay may hold for this session: the record's `ts` or its `lastEnvTs`, whichever is
    /// later. A blob-less end is stamped past it, or the relay drops it as stale and the row stays a ghost
    /// (NOM-265); the two retire paths read it from this one place (NOM-282).
    pub fn latest_ts(&self) -> Option<UnixMillis> {
        self.ts().max(self.last_env_ts())
    }
    pub fn session_started_at(&self) -> Option<UnixMillis> {
        self.number("sessionStartedAt")
            .and_then(UnixMillis::from_js)
    }
    pub fn turn_started_at(&self) -> Option<UnixSeconds> {
        self.number("turnStartedAt").and_then(UnixSeconds::from_js)
    }
    pub fn sent_done(&self) -> bool {
        self.is_true("sentDone")
    }
    pub fn done_pending(&self) -> bool {
        self.is_true("donePending")
    }
    pub fn update_pending(&self) -> bool {
        self.is_true("updatePending")
    }
    /// A discovery row the helper surfaced before the first hook (`provisional === true`).
    pub fn provisional(&self) -> bool {
        self.is_true("provisional")
    }
    /// A Codex retired-owner marker's stamp (finite number only).
    pub fn retired_at(&self) -> Option<f64> {
        self.number("retiredAt").filter(|n| n.is_finite())
    }
    pub fn awaiting_prompt(&self) -> bool {
        self.is_true("awaitingPrompt")
    }
    pub fn pending_plan_picker(&self) -> bool {
        self.is_true("pendingPlanPicker")
    }
    pub fn plan_picker_verification_pending(&self) -> bool {
        self.is_true("planPickerVerificationPending")
    }
    pub fn plan_picker_settled(&self) -> bool {
        self.is_true("planPickerSettled")
    }
    /// The record's `ts` as a plain number (`ts ?? 0` ordering), whatever its fraction.
    pub fn ts_number(&self) -> Option<f64> {
        self.number("ts")
    }
    pub fn permission_detail_full(&self) -> Option<&str> {
        self.text("permissionDetailFull")
    }
    /// The turn id the producer parked (Cursor's `generation_id`, Devin's `prompt_id`, Codex's turn).
    pub fn turn_id(&self) -> Option<&str> {
        self.text("turnId")
    }
    /// Cursor only: the generation whose `stop` was seen (`""` when unknown still counts as seen).
    pub fn stopped_generation(&self) -> Option<&str> {
        self.text("stoppedGeneration")
    }
    /// Cursor only: when the owner lookup last found nothing (epoch ms, `typeof === "number"`).
    pub fn owner_checked_at(&self) -> Option<f64> {
        self.number("ownerCheckedAt")
    }
    pub fn transcript(&self) -> Option<&str> {
        self.text("transcript")
    }
    /// The record's pinned folder (label, key and the local-only paths), for `folder_identity`.
    pub fn folder_pin(&self) -> FolderPin<'_> {
        FolderPin {
            label: self.text("label"),
            folder_key: self.text("folderKey"),
            cwd: self.text("cwd"),
            git_dir: self.text("gitDir"),
        }
    }
    /// `record.machine` as stored (any string, empty included).
    pub fn machine(&self) -> Option<&str> {
        self.text("machine")
    }
    /// The parked unabridged plan (`planFull`).
    pub fn plan_full(&self) -> Option<&str> {
        self.text("planFull")
    }
    /// `record.attentionKind === "userInput"`; anything else is no discriminator.
    pub fn attention_kind(&self) -> Option<AttentionKind> {
        (self.text("attentionKind") == Some(AttentionKind::UserInput.as_str()))
            .then_some(AttentionKind::UserInput)
    }
    /// NOM-45's "the worker was unreachable" stamp (finite number only).
    pub fn attention_stalled_at(&self) -> Option<f64> {
        self.number("attentionStalledAt").filter(|n| n.is_finite())
    }
    /// The uncut question set's JSON (`permissionQuestionsFull`, NOM-239), teed for the LAN `read` op.
    pub fn permission_questions_full(&self) -> Option<&str> {
        self.text("permissionQuestionsFull")
    }
    /// The hold the teed permission copies belong to (`permissionFullRequestId`, NOM-239).
    pub fn permission_full_request_id(&self) -> Option<&str> {
        self.text("permissionFullRequestId")
    }
    /// Codex only: the precision-correlated TUI pid (`tuiPid`, finite number only), the one process whose
    /// death says a daemon-fronted session ended.
    pub fn tui_pid(&self) -> Option<f64> {
        self.number("tuiPid").filter(|n| n.is_finite())
    }
    /// `record.pid` as the raw JavaScript number (finite), for joins that compare numbers, not processes.
    pub fn pid_number(&self) -> Option<f64> {
        self.number("pid").filter(|n| n.is_finite())
    }
    /// How the done this record describes ended ([`Track::outcome`]); `None` while it describes no done.
    pub fn outcome(&self) -> Option<Outcome> {
        Outcome::of(self).filter(|_| self.op() == Some(Op::Done))
    }
    /// Who reviews the record's own turn ([`Track::approvals`]).
    pub fn approvals(&self) -> Option<Approvals> {
        match self.text("approvals")? {
            "auto" => Some(Approvals::Auto),
            "other" => Some(Approvals::Other),
            "unknown" => Some(Approvals::Unknown),
            _ => None,
        }
    }
    /// [`turn_keys`] for a frame rebuilt from this record; how it ended only on a `done` one.
    pub fn turn_keys(&self, done: bool) -> JsonObject {
        turn_keys(self.outcome().filter(|_| done), self.approvals())
    }
    /// Did the turn this record belongs to stop on a failure, whatever the row shows since? A "press Enter"
    /// attention lands on a failed turn and keeps the fact, so the event that goes on opens a new turn.
    pub fn turn_failed(&self) -> bool {
        matches!(Outcome::of(self), Some(Outcome::Failed(_)))
    }
    /// Set how the done ended, replacing what the record said (the helper's corrective done).
    pub fn set_outcome(&mut self, outcome: Option<Outcome>) {
        self.patch(&[
            ("outcome", FieldValue::Absent),
            ("outcomeReason", FieldValue::Absent),
            ("stopCode", FieldValue::Absent),
            ("resetAt", FieldValue::Absent),
        ]);
        for (key, value) in outcome.map_or_default(Outcome::blob_extra) {
            self.set_value(&key, value);
        }
    }
    /// The first creator's provenance, kept verbatim (it is an open object written by any version).
    /// `null` reads as absent (`record.origin ?? …`).
    pub fn origin(&self) -> Option<&serde_json::Value> {
        self.obj.get("origin").filter(|v| !v.is_null())
    }
}

/// Who reviews this Codex turn's approvals, once its rollout was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approvals {
    /// Codex's own reviewer: sealed as `approvals:"auto"` on every frame of the turn.
    Auto,
    /// Known, and not that one (the user, or no approvals at all). Never sealed: it is written down so the
    /// turn's later hooks do not read the rollout again.
    Other,
    /// The rollout did not say, though the turn was already running. Never sealed, and written down for the
    /// same reason.
    Unknown,
}

impl Approvals {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

/// The append-last blob keys of one turn, in their sealed order: how a done ended, then `approvals`. The ONE
/// builder for the hook's frame, the helper's rebuilt ones and the LAN's, whose texts must be identical.
pub fn turn_keys(outcome: Option<Outcome>, approvals: Option<Approvals>) -> JsonObject {
    let mut keys = outcome.map_or_default(Outcome::blob_extra);
    if approvals == Some(Approvals::Auto) {
        keys.insert("approvals".to_owned(), Approvals::Auto.as_str().into());
    }
    keys
}

/// How a done ended, when it was not a plain finish: the sealed `outcome` key, which phones since 2.5.3 show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The user cut the turn off (Esc).
    Interrupted,
    /// The request failed and the turn ended with it.
    Failed(Failure),
}

/// Why a turn failed, as far as the agent names a documented code. The agent's error TEXT is never read into
/// this: it can quote a prompt, a path or an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// A usage or rate limit, with the time it resets when the agent wrote one down.
    Limit { reset_at: Option<UnixSeconds> },
    /// The sign-in is no longer accepted.
    SignIn,
    /// Anything else (a server error, billing): the phone shows "Failed" and no reason.
    Other,
}

impl Failure {
    /// The closed `error` code of a `StopFailure` (Claude Code's; Muse Code names the same ones).
    pub fn of_code(code: Option<&str>) -> Self {
        match code {
            Some("rate_limit") => Self::Limit { reset_at: None },
            Some("authentication_failed") => Self::SignIn,
            _ => Self::Other,
        }
    }
}

impl Outcome {
    /// The outcome a record's own keys spell. An unknown `stopCode` is a failure without a reason.
    fn of(record: &Record) -> Option<Self> {
        match record.text("outcome")? {
            "interrupted" => Some(Self::Interrupted),
            "failed" => Some(Self::Failed(match record.text("stopCode") {
                Some("limit") => Failure::Limit {
                    reset_at: record.number("resetAt").and_then(UnixSeconds::from_js),
                },
                Some("signIn") => Failure::SignIn,
                _ => Failure::Other,
            })),
            _ => None,
        }
    }

    /// The append-last blob keys, as `BlobFields::extra`: `outcome, outcomeReason?, stopCode?, resetAt?`.
    /// `outcomeReason` is one of two fixed sentences, for the apps that do not know `stopCode`.
    pub fn blob_extra(self) -> JsonObject {
        let mut extra = JsonObject::new();
        let mut put = |key: &str, value: serde_json::Value| {
            extra.insert(key.to_owned(), value);
        };
        match self {
            Self::Interrupted => put("outcome", "interrupted".into()),
            Self::Failed(failure) => {
                put("outcome", "failed".into());
                match failure {
                    Failure::Limit { reset_at } => {
                        put("outcomeReason", "Limit reached".into());
                        put("stopCode", "limit".into());
                        if let Some(at) = reset_at {
                            put("resetAt", at.0.into());
                        }
                    }
                    Failure::SignIn => {
                        put("outcomeReason", "Sign in again".into());
                        put("stopCode", "signIn".into());
                    }
                    Failure::Other => {}
                }
            }
        }
        extra
    }
}

/// Local provenance of the hook run that FIRST created a record (`SessionOrigin`): never in the blob or the
/// clear envelope, it exists to make a phantom row diagnosable on the Mac. Field names mirror the hook
/// payload and process vocabulary, so a record can be compared with hook stdin and `ps` directly.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SessionOrigin<'a> {
    pub hook_event_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<&'a str>,
    pub ppid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ppid_command: Option<&'a str>,
}

/// The origin a rewrite carries: freshly built, or the existing record's, verbatim.
#[derive(Debug, Clone, Copy)]
pub enum Origin<'a> {
    New(SessionOrigin<'a>),
    Existing(&'a serde_json::Value),
}

/// Everything `trackSessionAt` writes. The record is rebuilt WHOLE on every hook: that is how
/// `updatePending`, `permissionDetailFull`, `attentionStalledAt` and `awaitingPrompt` expire on their own.
#[derive(Debug, Clone, Copy)]
pub struct Track<'a> {
    /// The session's agent process (`process.ppid` of the hook).
    pub pid: Pid,
    pub machine: &'a str,
    pub folder: &'a FolderIdentity,
    /// The write time (`Date.now()` at write), epoch ms.
    pub now: UnixMillis,
    /// `transcript_path`, or `""`.
    pub transcript: &'a str,
    /// Never [`Op::End`]: an end deletes the record instead (see [`track_session_at`]).
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
    /// The sealed blob just sent (re-sent verbatim by heartbeats).
    pub blob: Option<&'a str>,
    pub agent: Agent,
    /// The version of the integration writing the record (normally this build's).
    pub plugin_version: &'a str,
    pub session_started_at: Option<UnixMillis>,
    pub turn_started_at: Option<UnixSeconds>,
    pub turn_id: Option<&'a str>,
    /// The last non-empty title (callers thread `title ?? record.title`).
    pub title: Option<&'a str>,
    pub model: Option<&'a str>,
    /// The pairing that sealed `blob`: a heartbeat may re-send it only while that pairing is live.
    pub pairing_id: Option<&'a str>,
    pub pending_plan_picker: bool,
    pub plan_picker_verification_pending: bool,
    pub dbg: Option<&'a str>,
    pub origin: Option<Origin<'a>>,
    pub attention_kind: Option<AttentionKind>,
    /// The unabridged plan when the blob's copy had to be cut.
    pub plan_full: Option<&'a str>,
    /// "Opened, no prompt yet": only a `SessionStart` passes true.
    pub awaiting_prompt: bool,
    /// The `ts` of the envelope this record goes with: the next hook's stamp must exceed it.
    pub last_env_ts: Option<UnixMillis>,
    /// How this turn ended when it did not simply finish: frames rebuilt from the record keep saying so,
    /// until the next hook rebuilds the record without it.
    pub outcome: Option<Outcome>,
    /// Codex only: who reviews this turn's approvals. Belongs to `turn_id`; a new turn starts without it.
    pub approvals: Option<Approvals>,
}

/// JavaScript truthiness of a JSON value (`if (origin)`).
fn js_truthy(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
    }
}

/// `redactOrigin`: an origin object with a string `ppid_command` gets it redacted in place; anything else
/// is written as it was.
fn redact_origin(v: &serde_json::Value) -> serde_json::Value {
    let mut out = v.clone();
    if let serde_json::Value::Object(obj) = &mut out
        && let Some(serde_json::Value::String(cmd)) = obj.get_mut("ppid_command")
    {
        *cmd = crate::base::procs::redact_command_line(cmd);
    }
    out
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

impl Track<'_> {
    /// The record object in the frozen order (facts, "SessionRecord": 31 keys, optional ones omitted).
    ///
    /// # Errors
    ///
    /// Only if an origin cannot be serialised (it always can).
    pub fn build(&self) -> Result<Record, JsonError> {
        let mut obj = JsonObject::new();
        let mut put = |key: &str, value: serde_json::Value| {
            obj.insert(key.to_owned(), value);
        };
        put("pid", self.pid.0.into());
        put("machine", self.machine.into());
        put("label", self.folder.label.as_str().into());
        if let Some(k) = non_empty(self.folder.folder_key.as_deref()) {
            put("folderKey", k.into());
        }
        if let Some(c) = non_empty(self.folder.cwd.as_deref()) {
            put("cwd", c.into());
        }
        if let Some(g) = non_empty(self.folder.git_dir.as_deref()) {
            put("gitDir", g.into());
        }
        put("ts", self.now.0.into());
        put("transcript", self.transcript.into());
        put(
            "lastEvent",
            if self.op == Op::Start {
                "sessionStart"
            } else {
                self.status.as_str()
            }
            .into(),
        );
        put("sentDone", (self.op == Op::Done).into());
        // Stamped PESSIMISTICALLY: the record is written before the frame leaves, so the done counts as
        // undelivered until a confirmed 2xx clears it (the helper re-sends whatever is left).
        if self.op == Op::Done {
            put("donePending", true.into());
        }
        put("op", self.op.as_str().into());
        put("prio", self.prio.as_u8().into());
        if let Some(b) = non_empty(self.blob) {
            put("blob", b.into());
        }
        if let Some(a) = self.agent.wire_key() {
            put("agent", a.into());
        }
        put("pluginVersion", self.plugin_version.into());
        if let Some(v) = self.session_started_at {
            put("sessionStartedAt", v.0.into());
        }
        if let Some(t) = self.turn_started_at {
            put("turnStartedAt", t.0.into());
        }
        if let Some(t) = non_empty(self.turn_id) {
            put("turnId", t.into());
        }
        if let Some(t) = non_empty(self.title) {
            put("title", t.into());
        }
        if let Some(m) = non_empty(self.model) {
            put("model", m.into());
        }
        if let Some(p) = non_empty(self.pairing_id) {
            put("pairingId", p.into());
        }
        if self.pending_plan_picker {
            put("pendingPlanPicker", true.into());
        }
        if self.plan_picker_verification_pending {
            put("planPickerVerificationPending", true.into());
        }
        if self.pending_plan_picker || self.plan_picker_verification_pending {
            put("planPickerPendingSince", self.now.0.into());
        }
        if let Some(d) = non_empty(self.dbg) {
            put("dbg", d.into());
        }
        match self.origin {
            Some(Origin::New(o)) => {
                put("origin", serde_json::to_value(o).map_err(JsonError::from)?);
            }
            // The record owns its object; the existing origin is borrowed from the record being replaced.
            // `...(origin ? {origin: redactOrigin(origin)} : {})`: a falsy origin is omitted, and a raw
            // `ppid_command` a pre-2.5.4 plugin wrote is scrubbed on this write, in its own slot (NOM-242).
            Some(Origin::Existing(v)) if js_truthy(v) => put("origin", redact_origin(v)),
            Some(Origin::Existing(_)) | None => {}
        }
        if let Some(k) = self.attention_kind {
            put("attentionKind", k.as_str().into());
        }
        if let Some(p) = non_empty(self.plan_full) {
            put("planFull", p.into());
        }
        if self.awaiting_prompt {
            put("awaitingPrompt", true.into());
        }
        if let Some(v) = self.last_env_ts {
            put("lastEnvTs", v.0.into());
        }
        for (key, value) in self.outcome.map_or_default(Outcome::blob_extra) {
            put(&key, value);
        }
        if let Some(a) = self.approvals {
            put("approvals", a.as_str().into());
        }
        Ok(Record { obj })
    }
}

/// `trackSessionAt`: write the session's record BEFORE its frame leaves. A caller that stamps no envelope
/// `ts` itself carries the record's existing `lastEnvTs` through. `op: End` instead deletes the record and
/// the `.hold` and `.interrupt` markers beside it (the chokepoint where "the session is over" is known; a
/// holder killed by `SIGKILL` never cleans up after itself). Best-effort: errors are returned for the caller to
/// trace, never raised past the entry.
///
/// # Errors
///
/// The write's I/O error; removals on `End` never fail.
pub fn track_session_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    track: &Track<'_>,
) -> io::Result<()> {
    // NEVER ANOTHER AGENT'S RECORD (NOM-266). A hook carrying an id another agent's row already uses (a
    // payload that names it, or two integrations that mint the same id) would rebuild that row whole under
    // its own agent, or delete it on its end. The entries refuse earlier and send nothing (the Claude/Codex
    // status hook, Codex's notify backstop, Cursor, Devin, Antigravity); this is the one place every writer
    // passes, so no path is left out.
    let existing = Record::read(sessions_dir, session_id);
    if existing
        .as_ref()
        .is_some_and(|r| r.agent() != Some(track.agent))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the record belongs to another agent",
        ));
    }
    if track.op == Op::End {
        fsx::remove_if_present(&record_path(sessions_dir, session_id));
        fsx::remove_if_present(&sessions_dir.join(super::marker::hold_file_name(session_id)));
        fsx::remove_if_present(&sessions_dir.join(super::marker::interrupt_file_name(
            session_id,
            super::marker::InterruptFlag::Claude,
        )));
        return Ok(());
    }
    let carried;
    let track = if track.last_env_ts.is_none() {
        carried = Track {
            last_env_ts: existing.as_ref().and_then(Record::last_env_ts),
            ..*track
        };
        &carried
    } else {
        track
    };
    track
        .build()
        .map_err(io::Error::other)?
        .write(sessions_dir, session_id)
}

/// Read-modify-write of one record; `edit` returns whether anything changed (no change, no write).
fn patch_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    edit: impl FnOnce(&mut Record) -> bool,
) -> io::Result<bool> {
    let Some(mut record) = Record::read(sessions_dir, session_id) else {
        return Ok(false);
    };
    if !edit(&mut record) {
        return Ok(false);
    }
    record.write(sessions_dir, session_id)?;
    Ok(true)
}

/// `markDoneDeliveredAt`: a confirmed 2xx for a done clears `donePending`, but only while the record still
/// holds THAT frame's blob (the courier's done(N) may land after turn N+1 stamped its own debt).
///
/// # Errors
///
/// The rewrite's I/O error. An absent or unreadable record is `Ok(false)`.
pub fn mark_done_delivered_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    blob: Option<&str>,
) -> io::Result<bool> {
    patch_at(sessions_dir, session_id, |r| {
        if !r.done_pending() || blob.is_some_and(|b| r.blob() != Some(b)) {
            return false;
        }
        r.patch(&[("donePending", FieldValue::Absent)]);
        true
    })
}

/// `markUpdatePendingAt`: a start/update that did not land is owed a re-send; keyed on the exact blob,
/// never on a done, never twice.
///
/// # Errors
///
/// The rewrite's I/O error. An absent or unreadable record is `Ok(false)`.
pub fn mark_update_pending_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    blob: Option<&str>,
) -> io::Result<bool> {
    patch_at(sessions_dir, session_id, |r| {
        let Some(blob) = non_empty(blob) else {
            return false;
        };
        if r.blob() != Some(blob) || r.op() == Some(Op::Done) || r.update_pending() {
            return false;
        }
        r.patch(&[("updatePending", FieldValue::Bool(true))]);
        true
    })
}

/// The three record keys one hold's unabridged copies own (`permissionFullPatch`): `None` removes a key,
/// which is how a hold with nothing cut clears an earlier hold's copies; the request id rides only beside
/// a copy (NOM-239).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionFull<'a> {
    pub detail: Option<&'a str>,
    pub questions: Option<&'a str>,
    pub request_id: Option<&'a str>,
}

impl<'a> PermissionFull<'a> {
    pub fn new(
        detail: Option<&'a str>,
        questions: Option<&'a str>,
        request_id: Option<&'a str>,
    ) -> Self {
        let any = detail.is_some() || questions.is_some();
        Self {
            detail,
            questions,
            request_id: request_id.filter(|_| any),
        }
    }

    fn fields(&self) -> [(&'static str, Option<&'a str>); 3] {
        [
            ("permissionDetailFull", self.detail),
            ("permissionQuestionsFull", self.questions),
            ("permissionFullRequestId", self.request_id),
        ]
    }
}

impl Record {
    /// `record[key] === value` with `undefined` for `None`: a key holding anything but that exact string
    /// (a number, `null`) differs.
    fn text_field_is(&self, key: &str, value: Option<&str>) -> bool {
        match (self.obj.get(key), value) {
            (None, None) => true,
            (Some(serde_json::Value::String(s)), Some(v)) => s == v,
            _ => false,
        }
    }

    /// `permissionFullChanged`: would writing these copies change the record? (The hold's no-IO fast path.)
    pub fn permission_full_changed(&self, full: &PermissionFull<'_>) -> bool {
        full.fields()
            .iter()
            .any(|(key, value)| !self.text_field_is(key, *value))
    }
}

/// `stampPermissionDetailFullAt`: tee the unabridged permission detail and question set onto an existing
/// record (NOM-44 phase 4, NOM-239) so a phone on the same network can pull them; no record or no change,
/// no write.
///
/// # Errors
///
/// The rewrite's I/O error. An absent or unreadable record is `Ok(false)`.
pub fn stamp_permission_full_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    full: &PermissionFull<'_>,
) -> io::Result<bool> {
    patch_at(sessions_dir, session_id, |r| {
        if !r.permission_full_changed(full) {
            return false;
        }
        let fields = full
            .fields()
            .map(|(key, value)| (key, value.map_or(FieldValue::Absent, FieldValue::Text)));
        r.patch(&fields);
        true
    })
}

/// `settleDecisionHoldRecordAt`: move a record out of the hold this process owned, but only while it is
/// still the plain `update` row the hold overlaid (prio 1), or — for a working settle given `held_since` —
/// an `update` or `start` row untouched since the hold began. A later hook's state is newer and is never
/// walked back. A `start` is claimed only untouched (NOM-246 H8): a row whose only frame is its prompt
/// (Devin and Antigravity write nothing else before a hold) was stranded on the card's needsAttention.
///
/// # Errors
///
/// The rewrite's I/O error. An absent or unreadable record is `Ok(false)`.
pub fn settle_decision_hold_record_at(
    sessions_dir: &Path,
    session_id: &SessionId,
    patch: &[(&str, FieldValue<'_>)],
    held_since: Option<UnixMillis>,
) -> io::Result<bool> {
    patch_at(sessions_dir, session_id, |r| {
        let op = r.op();
        if !matches!(op, Some(Op::Update | Op::Start)) {
            return false;
        }
        let untouched = held_since.is_some_and(|since| r.ts().is_some_and(|ts| ts <= since));
        if !untouched && (op != Some(Op::Update) || r.prio() != Some(Prio::High)) {
            return false;
        }
        r.patch(patch);
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(id: &str) -> SessionId {
        SessionId::parse(id).unwrap()
    }
    use crate::base::fsx::testdir::TestDir;
    use crate::crypto::vectors::{rows, str_at};

    fn s<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
        v[key].as_str()
    }

    /// A vector's `folder`: a bare label, or the whole identity.
    fn vector_folder(folder: &serde_json::Value) -> FolderIdentity {
        match folder {
            serde_json::Value::String(label) => FolderIdentity {
                label: label.clone(),
                ..FolderIdentity::default()
            },
            f => FolderIdentity {
                label: f["label"].as_str().unwrap().to_owned(),
                folder_key: s(f, "folderKey").map(str::to_owned),
                cwd: s(f, "cwd").map(str::to_owned),
                git_dir: s(f, "gitDir").map(str::to_owned),
            },
        }
    }

    #[test]
    fn track_vectors() {
        for r in rows("m2-record.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("track "))
        {
            let name = str_at(r, "/name");
            let a = &r["input"];
            let dir = TestDir::new("track");
            let sessions = dir.path().join("sessions");
            std::fs::create_dir_all(&sessions).unwrap();
            let id = &sid(a["sessionId"].as_str().unwrap());
            // A seeded record is the same agent's (NOM-266: another agent's is never rewritten or deleted).
            let agent_key = format!("\"agent\":\"{}\"", a["agent"].as_str().unwrap());
            if let Some(seed) = a["seedLastEnvTs"].as_f64() {
                std::fs::write(
                    record_path(&sessions, id),
                    format!("{{\"pid\":2,\"lastEnvTs\":{seed},{agent_key}}}"),
                )
                .unwrap();
            }
            if a["op"] == "end" {
                for ext in [".json", ".hold", ".interrupt", ".devin-allow"] {
                    std::fs::write(sessions.join(format!("{}{ext}", id.as_str())), "{}").unwrap();
                }
                std::fs::write(record_path(&sessions, id), format!("{{{agent_key}}}")).unwrap();
            }
            let folder = vector_folder(&a["folder"]);
            let origin_json = &a["origin"];
            let origin = origin_json.is_object().then(|| {
                Origin::New(SessionOrigin {
                    hook_event_name: s(origin_json, "hook_event_name").unwrap(),
                    source: s(origin_json, "source"),
                    agent_id: s(origin_json, "agent_id"),
                    agent_type: s(origin_json, "agent_type"),
                    cwd: s(origin_json, "cwd"),
                    ppid: u32::try_from(origin_json["ppid"].as_u64().unwrap()).unwrap(),
                    ppid_command: s(origin_json, "ppid_command"),
                })
            });
            let track = Track {
                pid: Pid(u32::try_from(a["pid"].as_u64().unwrap()).unwrap()),
                machine: a["machine"].as_str().unwrap(),
                folder: &folder,
                now: UnixMillis(a["now"].as_i64().unwrap()),
                transcript: a["transcript"].as_str().unwrap(),
                op: Op::parse(a["op"].as_str().unwrap()).unwrap(),
                prio: if a["prio"] == 1 {
                    Prio::High
                } else {
                    Prio::Normal
                },
                status: match a["status"].as_str().unwrap() {
                    "working" => Status::Working,
                    "needsAttention" => Status::NeedsAttention,
                    _ => Status::Done,
                },
                blob: a["blob"].as_str(),
                agent: Agent::parse(a["agent"].as_str().unwrap()).unwrap(),
                plugin_version: a["pluginVersion"].as_str().unwrap(),
                session_started_at: a["sessionStartedAt"].as_i64().map(UnixMillis),
                turn_started_at: a["turnStartedAt"].as_i64().map(UnixSeconds),
                turn_id: s(a, "turnId"),
                title: s(a, "title"),
                model: s(a, "model"),
                pairing_id: s(a, "pairingId"),
                pending_plan_picker: a["pendingPlanPicker"] == true,
                plan_picker_verification_pending: a["planPickerVerificationPending"] == true,
                dbg: s(a, "dbg"),
                origin,
                attention_kind: (a["attentionKind"] == "userInput")
                    .then_some(AttentionKind::UserInput),
                plan_full: s(a, "planFull"),
                awaiting_prompt: a["awaitingPrompt"] == true,
                last_env_ts: a["lastEnvTs"].as_i64().map(UnixMillis),
                outcome: None,
                approvals: None,
            };
            track_session_at(&sessions, id, &track).unwrap();
            let text = std::fs::read_to_string(record_path(&sessions, id)).ok();
            assert_eq!(text.as_deref(), r["expected"]["text"].as_str(), "{name}");
            let left: Vec<String> = ["json", "hold", "interrupt", "devin-allow"]
                .iter()
                .filter(|e| sessions.join(format!("{}.{e}", id.as_str())).exists())
                .map(|e| (*e).to_owned())
                .collect();
            let want: Vec<String> = r["expected"]["left"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(left, want, "{name}: files left");
        }
    }

    /// NOM-266: another agent's record is never rebuilt or deleted under this agent's name, whatever the op.
    #[test]
    fn another_agents_record_is_never_taken_over() {
        let dir = TestDir::new("track-other");
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let id = &sid("s1");
        let codex = r#"{"pid":7,"agent":"codex","op":"update","title":"Codex work"}"#;
        let folder = FolderIdentity::default();
        for op in [Op::Update, Op::Done, Op::End] {
            std::fs::write(record_path(&sessions, id), codex).unwrap();
            let track = Track {
                pid: Pid(8),
                machine: "m",
                folder: &folder,
                now: UnixMillis(1),
                transcript: "",
                op,
                prio: Prio::Normal,
                status: Status::Working,
                blob: None,
                agent: Agent::Claude,
                plugin_version: "0",
                session_started_at: None,
                turn_started_at: None,
                turn_id: None,
                title: None,
                model: None,
                pairing_id: None,
                pending_plan_picker: false,
                plan_picker_verification_pending: false,
                dbg: None,
                origin: None,
                attention_kind: None,
                plan_full: None,
                awaiting_prompt: false,
                last_env_ts: None,
                outcome: None,
                approvals: None,
            };
            let refused = track_session_at(&sessions, id, &track).map_err(|e| e.kind());
            assert_eq!(refused, Err(std::io::ErrorKind::PermissionDenied), "{op:?}");
            assert_eq!(
                std::fs::read_to_string(record_path(&sessions, id)).unwrap(),
                codex,
                "{op:?}"
            );
            // The owner itself is served as before.
            let own = Track {
                agent: Agent::Codex,
                ..track
            };
            assert!(track_session_at(&sessions, id, &own).is_ok(), "{op:?}");
        }
    }

    #[test]
    fn only_codex_reviewing_by_itself_is_sealed() {
        let text = |approvals: &str, op: &str, done| {
            let record = Record::parse(&format!(
                r#"{{"op":"{op}","outcome":"failed","approvals":"{approvals}"}}"#
            ));
            serde_json::to_string(&record.unwrap().turn_keys(done)).unwrap()
        };
        for op in ["update", "done"] {
            assert_eq!(text("auto", op, false), r#"{"approvals":"auto"}"#);
        }
        assert_eq!(
            text("auto", "done", true),
            r#"{"outcome":"failed","approvals":"auto"}"#
        );
        for unknown in ["other", "later", ""] {
            assert_eq!(text(unknown, "update", false), "{}");
        }
    }

    #[test]
    fn an_outcome_is_read_back_from_a_done_record() {
        let reset = UnixSeconds(1_798_370_400);
        for (outcome, text) in [
            (Outcome::Interrupted, r#"{"outcome":"interrupted"}"#),
            (Outcome::Failed(Failure::Other), r#"{"outcome":"failed"}"#),
            (
                Outcome::Failed(Failure::SignIn),
                r#"{"outcome":"failed","outcomeReason":"Sign in again","stopCode":"signIn"}"#,
            ),
            (
                Outcome::Failed(Failure::Limit { reset_at: None }),
                r#"{"outcome":"failed","outcomeReason":"Limit reached","stopCode":"limit"}"#,
            ),
            (
                Outcome::Failed(Failure::Limit {
                    reset_at: Some(reset),
                }),
                r#"{"outcome":"failed","outcomeReason":"Limit reached","stopCode":"limit","resetAt":1798370400}"#,
            ),
        ] {
            assert_eq!(serde_json::to_string(&outcome.blob_extra()).unwrap(), text);
            let mut record = Record::parse(
                r#"{"op":"done","outcome":"failed","outcomeReason":"Limit reached","stopCode":"limit","resetAt":1}"#,
            )
            .unwrap();
            record.set_outcome(Some(outcome));
            assert_eq!(record.outcome(), Some(outcome), "nothing old is left over");
            assert_eq!(
                record.turn_failed(),
                outcome != Outcome::Interrupted,
                "{text}"
            );
            // An attention over the failed turn is no failed done, and the turn has still failed.
            record.patch(&[("op", FieldValue::Text("update"))]);
            assert_eq!(record.outcome(), None);
            assert_eq!(record.turn_failed(), outcome != Outcome::Interrupted);
        }
        let unknown = Record::parse(r#"{"op":"done","outcome":"failed","stopCode":"later"}"#);
        assert_eq!(
            unknown.unwrap().outcome(),
            Some(Outcome::Failed(Failure::Other))
        );
        let foreign = Record::parse(r#"{"op":"done","outcome":"later"}"#).unwrap();
        assert_eq!((foreign.outcome(), foreign.turn_failed()), (None, false));
    }

    #[test]
    fn patch_vectors() {
        for r in rows("m2-record.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("patch "))
        {
            let name = str_at(r, "/name");
            let dir = TestDir::new("patch");
            std::fs::write(
                record_path(dir.path(), &sid("r")),
                str_at(r, "/input/before"),
            )
            .unwrap();
            let args = &r["input"]["args"];
            let d = dir.path();
            if name.contains("markDoneDelivered") {
                mark_done_delivered_at(d, &sid("r"), args["blob"].as_str()).unwrap();
            } else if name.contains("markUpdatePending") {
                mark_update_pending_at(d, &sid("r"), args["blob"].as_str()).unwrap();
            } else if name.contains("stampPermissionDetailFull") {
                stamp_permission_full_at(
                    d,
                    &sid("r"),
                    &PermissionFull::new(args["value"].as_str(), None, None),
                )
                .unwrap();
            } else if name.contains("settle") {
                let fields: Vec<(String, serde_json::Value)> = args["patch"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let patch: Vec<(&str, FieldValue<'_>)> = fields
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str(),
                            v.as_str().map_or_else(
                                || FieldValue::Int(v.as_i64().unwrap()),
                                FieldValue::Text,
                            ),
                        )
                    })
                    .collect();
                settle_decision_hold_record_at(
                    d,
                    &sid("r"),
                    &patch,
                    args["heldSince"].as_i64().map(UnixMillis),
                )
                .unwrap();
            } else {
                panic!("unhandled patch row {name}");
            }
            assert_eq!(
                std::fs::read_to_string(record_path(d, &sid("r"))).unwrap(),
                str_at(r, "/expected/text"),
                "{name}"
            );
        }
    }

    /// TypeScript keeps an unpaired surrogate and `JSON.stringify` writes it as a `\udXXX` escape (the only
    /// way such an escape appears in its output); the Rust engine reads it as U+FFFD (plan 5.6 D1).
    fn lone_surrogates_as_replacement(ts_text: &str) -> String {
        let mut out = String::new();
        let mut rest = ts_text;
        while let Some(at) = rest.find("\\ud") {
            out.push_str(&rest[..at]);
            out.push('\u{FFFD}');
            rest = &rest[at + 6..];
        }
        out.push_str(rest);
        out
    }

    /// "Every fixture record is read and rewritten with no byte change": each TypeScript-written record in
    /// the vectors, and the TS rewrite of hand-made oddities, reproduced exactly.
    #[test]
    fn records_round_trip_byte_for_byte() {
        let mut checked = 0;
        for r in rows("m2-record.json") {
            let name = str_at(&r, "/name");
            if name.starts_with("roundtrip") {
                let record = Record::parse(str_at(&r, "/input/text")).unwrap();
                assert_eq!(
                    record.to_json().unwrap(),
                    lone_surrogates_as_replacement(str_at(&r, "/expected/text")),
                    "{name}"
                );
                checked += 1;
            }
            for text in [
                r["expected"]["text"].as_str(),
                r["input"]["before"].as_str(),
            ]
            .into_iter()
            .flatten()
            {
                assert_eq!(
                    Record::parse(text).unwrap().to_json().unwrap(),
                    lone_surrogates_as_replacement(text),
                    "{name}: TypeScript-written record changed on rewrite"
                );
                checked += 1;
            }
        }
        assert!(checked > 20, "{checked}");
    }

    #[test]
    fn every_file_a_session_id_names_stays_in_the_sessions_dir() {
        use crate::session::marker::{
            InterruptFlag, devin_grants_path, hold_file_name, interrupt_file_name,
        };
        let dir = Path::new("/state/sessions");
        for id in ["s1", "a.b", "...", &"x".repeat(128)] {
            let id = sid(id);
            let names = [
                record_path(dir, &id),
                dir.join(hold_file_name(&id)),
                dir.join(interrupt_file_name(&id, InterruptFlag::OpenCode)),
                devin_grants_path(dir, &id),
            ];
            for path in names {
                assert_eq!(path.parent(), Some(dir), "{}", path.display());
            }
        }
    }

    #[test]
    fn debug_never_shows_full_texts() {
        let r = Record::parse(r#"{"pid":1,"planFull":"secret plan","permissionDetailFull":"rm -rf ~/x","title":"t","blob":"B","op":"update"}"#).unwrap();
        let shown = format!("{r:?}");
        for secret in ["secret plan", "rm -rf", "\"B\""] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("\"op\"") && shown.contains("<redacted>"));
    }

    #[test]
    fn accessors_read_like_typescript() {
        let r = Record::parse(r#"{"pid":42,"op":"update","prio":1,"agent":"gemini","donePending":"yes","sentDone":true,"label":"p","cwd":"/c"}"#).unwrap();
        assert_eq!(
            (r.pid(), r.op(), r.prio()),
            (Some(Pid(42)), Some(Op::Update), Some(Prio::High))
        );
        assert_eq!(
            (r.agent_literal(), r.agent()),
            (Some("gemini"), None),
            "unknown literal kept, never coerced"
        );
        assert!(!r.done_pending(), "=== true only");
        assert!(r.sent_done());
        assert_eq!(r.folder_pin().cwd, Some("/c"));
        assert_eq!(Record::parse("[1]"), None);
        assert_eq!(Record::parse("{}").unwrap().agent(), Some(Agent::Claude));
    }

    /// NEW-11: `spec/vectors/record-roundtrip.json`: a 2.5.3 record (with a key this engine does not know)
    /// through `markDoneDeliveredAt` / `markUpdatePendingAt` / `stampPermissionDetailFullAt`; the file
    /// afterwards must be TypeScript's byte for byte (slots kept, new keys last, cleared keys removed).
    #[test]
    fn record_roundtrip_vectors() {
        for r in rows("record-roundtrip.json") {
            let name = str_at(&r, "/name");
            let dir = TestDir::new("record-roundtrip");
            let id = sid("s1");
            let path = record_path(dir.path(), &id);
            std::fs::write(&path, str_at(&r, "/input/recordText")).unwrap();
            let args = r["input"]["call"]["args"].as_array().unwrap();
            let arg = |n: usize| args.get(n).map(|a| a.as_str().unwrap());
            match str_at(&r, "/input/call/fn") {
                "markDoneDeliveredAt" => mark_done_delivered_at(dir.path(), &id, arg(0)),
                "markUpdatePendingAt" => mark_update_pending_at(dir.path(), &id, arg(0)),
                "stampPermissionDetailFullAt" => stamp_permission_full_at(
                    dir.path(),
                    &id,
                    &PermissionFull::new(arg(0), arg(1), arg(2)),
                ),
                other => panic!("unhandled call {other}"),
            }
            .unwrap();
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                str_at(&r, "/expected/recordText"),
                "{name}"
            );
        }
    }
}
