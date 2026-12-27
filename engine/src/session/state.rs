//! The Mac's DISPLAY-STATE machine for LAN status v2 (`core/session-state.ts`, NOM-47 phase A).
//!
//! WHAT IT IS: one function, [`compute_session_state`], that takes every input this machine holds about
//! ONE session and returns the single state the phone should render — not an event, not a frame, a state.
//! The Mac owns strictly more information than the worker (record + hold marker + holder-pid liveness +
//! session-pid liveness + CC's own session file + the helper's own pre-delivery correctives), so the Mac
//! decides, and the LAN feed ships complete snapshots of that decision.
//!
//! PURE but for one read: no clock, no process probes. Every liveness fact arrives as a boolean the caller
//! already established, so a test states the world instead of building one. The one exception is the one
//! TypeScript has too: [`build_state_plaintext`] re-reads the folder's live git branch (`sessionBranch`),
//! so a LAN row and the helper's corrective frame for one state stay textually identical.
//!
//! THE `why` CODE is not decoration. Every returned state names the input that decided it ([`Why`]), and
//! that name rides the wire into the phone's debug line, so a user staring at a wrong row learns WHICH
//! input was wrong.
//!
//! How the LAN feed drives it, per session per reconcile pass: read the record ([`Record::read`]), the
//! `.hold` marker ([`crate::session::marker::parse_hold`]), and for a Claude non-provisional record CC's
//! own `~/.claude/sessions/<pid>.json` ([`parse_cc_session_file`], read with
//! [`CC_SESSION_FILE_READ_LIMIT`]) plus the once-per-pid cached process-start probe; probe both pids; call
//! [`compute_session_state`]. A [`StateBlob::Plain`] is sealed by the feed (after copying the `carry`
//! blob's append-last keys), a [`StateBlob::Sealed`] rides verbatim, a [`StateBlob::Last`] re-serves what
//! the feed last served.

use serde::Serialize;

use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::json::{JsonError, LenientNumber, LenientStr, from_object_text};
use crate::base::jsstr::is_js_whitespace;
use crate::session::folder::session_branch;
use crate::session::marker::HoldMarker;
use crate::session::record::{Outcome, Record};
use crate::wire::blob::{
    BlobFields, DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug, Status,
    build_blob, format_plan_picker_debug,
};
use crate::wire::envelope::{AttentionKind, Op, Prio};

/// Why a state could not be computed. Only a blob that cannot be serialised, which a map of strings and
/// integers never is; the feed treats it like a failed seal (the session is left out of the v2 map).
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("authored blob: {0}")]
    Json(#[from] JsonError),
}

/// The 24 h abandonment cap — the helper's `SESSION_STALE_MS`, mirrored. Past it the sweep retires the
/// record; rank 1 calls the session ended at the same moment so the phone never sees a live row the sweep
/// has given up on.
pub const SESSION_STATE_STALE_MS: i64 = 86_400_000;

/// The hard ceiling on a hold marker. 10 min mirrors the worker's decision-poll key TTL
/// (`DECPOLL_TTL_SECONDS`) — the same "no hook can still be polling for this" bound expressed server-side.
pub const STATE_HOLD_MAX_AGE_MS: f64 = 600_000.0;

// --- CC's own session file (~/.claude/sessions/<pid>.json) -------------------------------------------
//
// Verified present on CC 2.1.220. A real row, verbatim:
//
//   {"pid":4391,"sessionId":"996bca26-…","cwd":"/Users/karrix/api-status","startedAt":1785615095362,
//    "procStart":"Sat Aug  1 20:11:34 2026","version":"2.1.220","peerProtocol":1,"kind":"interactive",
//    "entrypoint":"cli","name":"api-status-53","nameSource":"derived","status":"idle",
//    "updatedAt":1785673169315,"statusUpdatedAt":1785673169315}
//
// TREAT AS UNDOCUMENTED AND UNVERSIONED. Every rule below degrades to today's behaviour when the input is
// absent or unusable, and there is NO rule for which this file is the sole evidence: it can only (a) hold
// back a `done`, (b) advance a stale `working` to `done`, or (c) supply a fallback title. It never creates
// a row, never overrides a live hold, and never contributes to rank 1 or 2.
//
// CONSUMED BY PER-FIELD SHAPE CHECKS, NOT A `version` ALLOW-LIST: pinning a major would lose the feature
// on every CC release until someone re-tested it. Each field is checked for the exact shape it is used
// at; anything else reads as absent, which is always "no opinion", never a default.

/// CC's session file is a few hundred bytes; anything past this is not one and is not read.
pub const CC_SESSION_FILE_READ_LIMIT: usize = 64 * 1024;

/// How old CC's `status` may be before we stop believing it. VERIFIED TRAP: a live pid whose last status
/// write was three days old — the file is written when the status CHANGES, and a session parked at a
/// prompt stops changing.
pub const CC_STATUS_MAX_AGE_MS: f64 = 600_000.0;

/// How far ahead of our clock a `statusUpdatedAt` may sit before it reads as unusable (CC and this helper
/// share a wall clock, so anything meaningfully in the future is a corrupt/foreign write).
const CC_STATUS_FUTURE_SKEW_MS: f64 = 5_000.0;

/// How far the file's claimed process start may sit from the probed one and still be the SAME process.
/// Both ends round to whole seconds and `startedAt` is written about a second after the fork; a RECYCLED
/// pid shows minutes or hours.
pub const CC_PROC_START_TOLERANCE_MS: f64 = 5_000.0;

/// How far past the record's own `ts` CC's idle must sit before it may advance a `working` row to `done`:
/// a CC status write landing microseconds before a hook's record write describing work that just started.
pub const CC_IDLE_DONE_GRACE_MS: f64 = 3_000.0;

/// Month abbreviations in the order `procStart` renders them (C locale, which is what CC emits).
const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// One `~/.claude/sessions/<pid>.json`, as far as it is consumed. Every field optional except the two
/// JOIN KEYS; a string field is kept only when non-empty, a number only when it is a number.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CcSessionFile {
    /// The `claude` process. Must equal both the filename's `<pid>` and the record's `pid`.
    pub pid: f64,
    /// CC's own session id. Must equal the nomo session id.
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Epoch ms, ≈ process birth + 1 s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<f64>,
    /// UTC-RENDERED process birth. See [`parse_cc_proc_start`] — NEVER string-compare this against `ps`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proc_start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// `"cli"` on interactive rows, `"sdk-cli"` on the rows that carry no `status` at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    /// CC's derived session name — the fallback title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_source: Option<String>,
    /// `"busy"` | `"idle"`, and ABSENT on sdk-cli rows. Absence means no opinion, never idle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
    /// When `status` was last written. Verified to go DAYS stale on a live pid.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_updated_at: Option<f64>,
}

/// The file read leniently: one malformed field never hides the others.
#[derive(Default, serde::Deserialize)]
struct CcFileFields<'a> {
    #[serde(default)]
    pid: LenientNumber,
    #[serde(rename = "sessionId", borrow, default)]
    session_id: LenientStr<'a>,
    #[serde(borrow, default)]
    cwd: LenientStr<'a>,
    #[serde(rename = "startedAt", default)]
    started_at: LenientNumber,
    #[serde(rename = "procStart", borrow, default)]
    proc_start: LenientStr<'a>,
    #[serde(borrow, default)]
    version: LenientStr<'a>,
    #[serde(borrow, default)]
    kind: LenientStr<'a>,
    #[serde(borrow, default)]
    entrypoint: LenientStr<'a>,
    #[serde(borrow, default)]
    name: LenientStr<'a>,
    #[serde(rename = "nameSource", borrow, default)]
    name_source: LenientStr<'a>,
    #[serde(borrow, default)]
    status: LenientStr<'a>,
    #[serde(rename = "updatedAt", default)]
    updated_at: LenientNumber,
    #[serde(rename = "statusUpdatedAt", default)]
    status_updated_at: LenientNumber,
}

/// Parse CC's `procStart` — `"Sat Aug  1 20:11:34 2026"` — to epoch ms, interpreting it as **UTC**.
///
/// THE TRAP, field-verified on a TZ +08 machine with a live pid:
///
/// ```text
///     ~/.claude/sessions/4391.json   procStart  "Sat Aug  1 20:11:34 2026"
///     ps -o lstart= -p 4391                     "Sun  2 Aug 04:11:34 2026"
/// ```
///
/// Same process. CC renders UTC; every macOS tool renders local. A string compare fails on every machine
/// not on UTC, and a local-time parse yields an epoch hours off — which then "matches" nothing, or worse,
/// matches a genuinely different process. So the components are parsed explicitly and assembled as UTC
/// (`Date.UTC`, including its rule that a year 0–99 means 1900–1999, and its overflow of out-of-range
/// hours/minutes/seconds into the next unit).
///
/// `None` for anything not exactly
/// `^\s*[A-Za-z]{3}\s+([A-Za-z]{3})\s+(\d{1,2})\s+(\d{2}):(\d{2}):(\d{2})\s+(\d{4})\s*$` (JavaScript
/// `\s`), for an unknown month, and for a day that rolled over ("Feb 31" → Mar 3): a nonsense date is not
/// evidence.
pub fn parse_cc_proc_start(value: &str) -> Option<i64> {
    let mut p = Scan(value);
    p.skip_ws();
    p.letters3()?;
    p.ws1()?;
    let month_name = p.letters3()?.to_ascii_lowercase();
    p.ws1()?;
    let day = p.digits(1, 2)?;
    p.ws1()?;
    let hour = p.digits(2, 2)?;
    p.byte(b':')?;
    let minute = p.digits(2, 2)?;
    p.byte(b':')?;
    let second = p.digits(2, 2)?;
    p.ws1()?;
    let year = p.digits(4, 4)?;
    p.skip_ws();
    if !p.0.is_empty() {
        return None;
    }
    let month = MONTHS.iter().position(|m| *m == month_name)?;
    let month = i64::try_from(month).ok()?;
    let year = if year <= 99 { 1900 + year } else { year };
    let ms = (days_from_civil(year, month + 1, 1) + day - 1) * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1000;
    // `new Date(utc).getUTCDate() === day`.
    (civil_day_of_month(ms.div_euclid(86_400_000)) == day).then_some(ms)
}

/// A tiny cursor for [`parse_cc_proc_start`]'s fixed grammar (each token class is disjoint from the next,
/// so greedy scanning is exactly the regex's match).
struct Scan<'a>(&'a str);

impl<'a> Scan<'a> {
    fn skip_ws(&mut self) -> usize {
        let rest = self.0.trim_start_matches(is_js_whitespace);
        let skipped = self.0.len() - rest.len();
        self.0 = rest;
        skipped
    }
    fn ws1(&mut self) -> Option<()> {
        (self.skip_ws() > 0).then_some(())
    }
    fn letters3(&mut self) -> Option<&'a str> {
        let head = self.0.get(..3)?;
        if !head.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        self.0 = self.0.get(3..)?;
        Some(head)
    }
    fn byte(&mut self, want: u8) -> Option<()> {
        self.0 = self.0.strip_prefix(char::from(want))?;
        Some(())
    }
    /// `\d{min,max}` (ASCII digits), greedy; a longer run fails (the next token never starts with one).
    fn digits(&mut self, min: usize, max: usize) -> Option<i64> {
        let n = self.0.bytes().take_while(u8::is_ascii_digit).count();
        if n < min || n > max {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head.parse().ok()
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The day of the month of a day count since 1970-01-01 (`civil_from_days`, day only).
fn civil_day_of_month(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    doy - (153 * mp + 2) / 5 + 1
}

/// Shape-check one `~/.claude/sessions/<pid>.json` (`parseCcSessionFile`). PER-FIELD, silent degrade: a
/// field of the wrong type is simply not carried, and the two join keys (a number `pid`, a non-empty
/// `sessionId`) are the only ones whose absence voids the file. No `version` gate. `None` for text that
/// is not a JSON object.
pub fn parse_cc_session_file(raw: &str) -> Option<CcSessionFile> {
    let mut scratch = None;
    let f: CcFileFields<'_> = from_object_text(raw, &mut scratch)?;
    let owned = |s: &LenientStr<'_>| s.non_empty().map(str::to_owned);
    Some(CcSessionFile {
        pid: f.pid.0.filter(|n| n.is_finite())?,
        session_id: owned(&f.session_id)?,
        cwd: owned(&f.cwd),
        started_at: f.started_at.0,
        proc_start: owned(&f.proc_start),
        version: owned(&f.version),
        kind: owned(&f.kind),
        entrypoint: owned(&f.entrypoint),
        name: owned(&f.name),
        name_source: owned(&f.name_source),
        status: owned(&f.status),
        updated_at: f.updated_at.0,
        status_updated_at: f.status_updated_at.0,
    })
}

/// CC's two status literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CcStatus {
    Busy,
    Idle,
}

impl CcStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            CcStatus::Busy => "busy",
            CcStatus::Idle => "idle",
        }
    }
}

/// What CC has to say about one session right now, once every gate has passed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CcOpinion<'a> {
    pub status: CcStatus,
    pub status_updated_at: f64,
    /// CC's derived session name, when it has one (`nameSource === "derived"`) — the fallback title.
    pub name: Option<&'a str>,
}

/// The other side of the CC-file join.
#[derive(Debug, Clone, Copy)]
pub struct CcJoin<'a> {
    /// The record's `pid` (the filename's `<pid>` the caller resolved the file by).
    pub pid: Option<f64>,
    /// The NOMO session id.
    pub session_id: &'a str,
    /// The caller's once-per-pid CACHED process-start probe (epoch ms, `ps -o lstart=`).
    pub proc_started_at: Option<f64>,
}

/// The join + freshness gates (`ccOpinion`), all four in one place; `None` the moment any fails.
///
/// 1. BOTH JOIN KEYS: `file.pid == join.pid` and `file.sessionId == join.sessionId`. A mismatch means
///    we are looking at some other session's state, so the WHOLE file is ignored.
/// 2. PROCESS-START MATCH, parsed to epoch: the probe must exist; the file's `startedAt`, else
///    [`parse_cc_proc_start`] of its `procStart`, must be within [`CC_PROC_START_TOLERANCE_MS`]. We cannot
///    verify without a probe, so we do not trust.
/// 3. `status` must be one of the two literals; absence is NO OPINION, never idle.
/// 4. `statusUpdatedAt` younger than [`CC_STATUS_MAX_AGE_MS`] and at most 5 s in the future.
pub fn cc_opinion<'f>(
    file: Option<&'f CcSessionFile>,
    join: &CcJoin<'_>,
    now: UnixMillis,
) -> Option<CcOpinion<'f>> {
    let file = file?;
    // 1 — both join keys.
    #[expect(
        clippy::float_cmp,
        reason = "TypeScript compares the two JSON numbers with `!==`; exact equality is the rule"
    )]
    let same_pid = join.pid.filter(|p| p.is_finite())? == file.pid;
    if !same_pid || file.session_id != join.session_id {
        return None;
    }
    // 2 — process-start match, parsed to epoch on both sides.
    let probed = join.proc_started_at.filter(|p| p.is_finite())?;
    let claimed = match file.started_at.filter(|n| n.is_finite()) {
        Some(at) => at,
        #[expect(
            clippy::cast_precision_loss,
            reason = "a four-digit-year epoch in ms is far below 2^53"
        )]
        None => parse_cc_proc_start(file.proc_start.as_deref()?)? as f64,
    };
    if (claimed - probed).abs() > CC_PROC_START_TOLERANCE_MS {
        return None;
    }
    // 3 — status present and one of the two literals.
    let status = match file.status.as_deref() {
        Some("busy") => CcStatus::Busy,
        Some("idle") => CcStatus::Idle,
        _ => return None,
    };
    // 4 — status freshness.
    let at = file.status_updated_at.filter(|n| n.is_finite())?;
    let now = js_ms(now);
    if now - at >= CC_STATUS_MAX_AGE_MS || at - now > CC_STATUS_FUTURE_SKEW_MS {
        return None;
    }
    Some(CcOpinion {
        status,
        status_updated_at: at,
        name: file
            .name
            .as_deref()
            .filter(|_| file.name_source.as_deref() == Some("derived")),
    })
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far below 2^53"
)]
const fn js_ms(t: UnixMillis) -> f64 {
    t.0 as f64
}

// --- the state machine -------------------------------------------------------------------------------

/// The five display states, highest rank first. `Ended` is the only terminal one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayState {
    Ended,
    DecisionPending,
    Done,
    NeedsAttention,
    Working,
}

impl DisplayState {
    pub const fn as_str(self) -> &'static str {
        match self {
            DisplayState::Ended => "ended",
            DisplayState::DecisionPending => "decisionPending",
            DisplayState::Done => "done",
            DisplayState::NeedsAttention => "needsAttention",
            DisplayState::Working => "working",
        }
    }
}

/// The input that decided the state, as it rides the wire (`why`, ≤16 chars, diagnostic only).
///
/// - `reap` the session's pid is gone (or the record was); `stale` the 24 h cap; `end` a delivered
///   `op:end` or the helper's pre-delivery end corrective
/// - `hold` a LIVE `.hold` marker
/// - `attn` the record's own `prio:1`; `attn/net` the same rung, but the episode ended because THE WORKER
///   WAS UNREACHABLE (`attentionStalledAt`, NOM-45): the phone renders it as auto-retrying
/// - `done` the record's own terminal state; `work` everything else with a live pid
/// - `+cc` CC's session file contributed; `/cx` CODEX — no CC equivalent, so record-only fidelity, made
///   visible deliberately
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Reap,
    Stale,
    End,
    Hold,
    Attn,
    AttnNet,
    Done,
    DoneCc,
    DoneCx,
    Work,
    WorkCc,
    WorkCx,
}

impl Why {
    pub const fn as_str(self) -> &'static str {
        match self {
            Why::Reap => "reap",
            Why::Stale => "stale",
            Why::End => "end",
            Why::Hold => "hold",
            Why::Attn => "attn",
            Why::AttnNet => "attn/net",
            Why::Done => "done",
            Why::DoneCc => "done+cc",
            Why::DoneCx => "done/cx",
            Why::Work => "work",
            Why::WorkCc => "work+cc",
            Why::WorkCx => "work/cx",
        }
    }
}

/// The agent a record names (`AgentKindWire`): a known one, or a newer integration's literal passed
/// through verbatim (never coerced).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentWire<'a> {
    Known(Agent),
    Unknown(&'a str),
}

impl AgentWire<'_> {
    pub const fn as_str(&self) -> &str {
        match self {
            AgentWire::Known(a) => a.as_str(),
            AgentWire::Unknown(s) => s,
        }
    }

    /// The agent `record` names (`agentKindOf`).
    pub fn of(record: &Record) -> AgentWire<'_> {
        match record.agent() {
            Some(a) => AgentWire::Known(a),
            // `agent()` is `None` only for a non-empty literal this build does not know.
            None => AgentWire::Unknown(record.agent_literal().unwrap_or_default()),
        }
    }
}

/// Where the card's ciphertext comes from. The feed seals only what the MAC AUTHORED; everything the hooks
/// already sealed rides verbatim — a re-derived working blob would lose the hook's `detail` and every
/// permission field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateBlob<'a> {
    /// An existing ciphertext (the record's blob, or the hold's card) — passed through untouched. A live
    /// hold's card is served exactly as the hook sealed it, so a cut question card's
    /// `permissionQuestionsTruncated` (NOM-239, nomo #67) reaches the phone unchanged.
    Sealed(&'a str),
    /// A plaintext the MAC authored (JSON text, already fitted to `BLOB_FIT_CHARS`), for the feed to seal
    /// under the pairing e2eKey. `carry` (Antigravity and OpenCode only) is the record's sealed blob,
    /// whose append-last `surface`/`replies`/OpenCode 2.x keys the feed copies onto the plaintext.
    Plain {
        text: String,
        carry: Option<&'a str>,
    },
    /// "Re-serve whatever you last served for this session": the record is gone, but the phone must still
    /// learn the row ended rather than watch it vanish.
    Last,
}

/// One session's computed display state. `ts` is when this state was last OBSERVED — for display and the
/// island's `lastTs`, explicitly NOT an ordering guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionState<'a> {
    pub state: DisplayState,
    pub terminal: bool,
    pub ts: UnixMillis,
    pub why: Why,
    pub blob: StateBlob<'a>,
    pub agent: AgentWire<'a>,
    pub started_at: Option<UnixMillis>,
    /// The clear discriminator that says this attention episode is a QUESTION. Present ONLY on the two
    /// states a user can answer (`DecisionPending` / `NeedsAttention`): the helper's nets rewrite records
    /// by spreading `...record`, so the marker outlives its episode.
    pub attention_kind: Option<AttentionKind>,
}

/// What the helper's nets have concluded about this session THIS sweep, before delivery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Correctives {
    /// The sweep has decided this session is over (reap/stale/interrupt-end), POST not yet confirmed.
    pub ended: bool,
    /// The sweep has decided this session's turn finished (a corrective op:done is queued).
    pub done: bool,
}

/// Everything [`compute_session_state`] knows about one session.
#[derive(Debug, Clone, Copy)]
pub struct SessionStateInput<'a> {
    /// The NOMO session id (the record's file basename) — one half of the CC-file join, sealed as `sid`.
    pub session_id: &'a str,
    /// The session record, or `None` when it was reaped between passes.
    pub record: Option<&'a Record>,
    /// The CURRENT pairing. A record sealed under any other one is not this phone's to render.
    pub pairing_id: Option<&'a str>,
    /// The `.hold` marker beside the record, if any.
    pub hold: Option<&'a HoldMarker<'a>>,
    /// Is the SESSION's authoritative owner process alive? (For a daemon-fronted Codex record, its
    /// correlated `tuiPid` when present.)
    pub pid_alive: bool,
    /// Is the HOLDING HOOK's process alive? Irrelevant when there is no hold.
    pub hold_pid_alive: bool,
    /// CC's own file for this session's pid, already parsed. `None` ⇒ every rule degrades to today.
    pub cc: Option<&'a CcSessionFile>,
    /// The once-per-pid CACHED process-start probe (epoch ms). `None` ⇒ the CC file contributes nothing.
    pub cc_proc_started_at: Option<f64>,
    pub correctives: Correctives,
    pub now: UnixMillis,
}

/// The blob plaintext the Mac authors when it computes a state the record's own blob does not describe
/// (`buildStatePlaintext`).
///
/// KEY ORDER AND CONTENT MIRROR the helper's corrective working/done envelopes EXACTLY: those are what
/// the helper POSTs for the SAME corrective through the worker, so a LAN row and a worker row for one
/// state stay textually identical and a handoff cannot reflow the phone's text (invariant 22). `at` is in
/// epoch SECONDS; `sid` and the RECORD's `pluginVersion` are append-last; Codex gets its `wd` breadcrumb;
/// the parked plan is restated only for an agent whose plan is ambient session state (OpenCode).
///
/// # Errors
///
/// Only if the plaintext cannot be serialised (it always can).
pub fn build_state_plaintext(
    record: &Record,
    status: Status,
    at: UnixMillis,
    title_fallback: Option<&str>,
    session_id: Option<&str>,
) -> Result<String, StateError> {
    let agent = AgentWire::of(record);
    let pin = record.folder_pin();
    // The folder's LIVE branch, re-read from the record's pinned paths — what the helper's corrective
    // builders do for the worker leg.
    let branch = session_branch(pin.cwd, pin.git_dir);
    let dbg = (agent == AgentWire::Known(Agent::Codex)).then(|| {
        let done = status == Status::Done;
        format_plan_picker_debug(&PlanPickerDebug {
            event: if done { "done" } else { "working" },
            classifier: if done { "done" } else { "resolved" },
            marker: DebugMarker::None,
            daemon: DaemonQuery::NotAsked,
            disposition: DaemonDisposition::NotApplicable,
            ttl: None,
            by: DebugActor::Helper,
            version: None,
        })
    });
    let (known, unknown) = match agent {
        AgentWire::Known(a) => (a, None),
        AgentWire::Unknown(s) => (Agent::Claude, Some(s)),
    };
    let extra = record
        .outcome()
        .filter(|_| status == Status::Done)
        .map(Outcome::blob_extra);
    let fields = BlobFields {
        extra: extra.as_ref(),
        turn_started_at: record.turn_started_at(),
        model: record.model(),
        at: Some(at.to_seconds()),
        folder_key: pin.folder_key,
        branch: branch.as_deref(),
        sid: session_id,
        // The record's OWN version, omitted when it has none (never this build's).
        plugin_version: record.plugin_version(),
        unknown_agent: unknown,
        // OpenCode's plan is its live todo list; a Claude/Codex `planFull` belongs to one attention
        // episode, so restating it would put a stale proposal on a working/done row.
        plan: (known == Agent::OpenCode && unknown.is_none())
            .then(|| record.plan_full())
            .flatten(),
        dbg: dbg.as_deref(),
        ..BlobFields::new(
            status,
            // The record's cached last non-empty title, else CC's derived name, else "". Re-pushing
            // title:"" regressed the phone to the folder-name label once already.
            non_empty(record.title())
                .or(non_empty(title_fallback))
                .unwrap_or(""),
            record.machine().unwrap_or(""),
            pin.label.unwrap_or(""),
            known,
        )
    };
    Ok(build_blob(&fields)?.text)
}

/// Is this `.hold` marker LIVE? A non-empty blob, a finite `at` no older than [`STATE_HOLD_MAX_AGE_MS`],
/// a finite holder pid, and that holder alive (`stateHoldLive`).
///
/// THE DELIBERATE DIVERGENCE FROM v1 (and from the worker): there is no `suppressible` clause. The worker
/// sees one event at a time and cannot know the holding hook is still blocked, so a parallel tool's
/// `PostToolUse` takes its row back mid-hold. The Mac holds both facts at once: the holding hook being
/// alive IS the statement that the prompt is still open. So a live hold outranks a `prio:0` record write,
/// and only a TERMINAL record state takes the card down early.
pub fn state_hold_live(
    hold: Option<&HoldMarker<'_>>,
    hold_pid_alive: bool,
    now: UnixMillis,
) -> bool {
    let Some(hold) = hold else { return false };
    hold.blob.non_empty().is_some()
        && hold
            .at
            .0
            .is_some_and(|at| at.is_finite() && js_ms(now) - at <= STATE_HOLD_MAX_AGE_MS)
        && hold.pid.0.is_some_and(f64::is_finite)
        && hold_pid_alive
}

/// THE RANKING (`computeSessionState`). Highest first; each rung names the input that decided it.
///
/// | Rank | State           | Condition                                                     | why            |
/// |------|-----------------|---------------------------------------------------------------|----------------|
/// |  1   | ended           | delivered/decided end, 24 h-abandoned record, or a dead pid   | end/stale/reap |
/// |  3'  | done            | record terminal, pid alive, and CC does not say busy (newer)  | done, done+cc  |
/// |  2   | decisionPending | a LIVE hold (marker + holder pid alive + inside the TTL)      | hold           |
/// |  3   | done            | CC says idle past the record's ts + grace on a working row    | done+cc        |
/// |  4   | needsAttention  | record prio 1 and no live hold                                | attn, attn/net |
/// |  5   | working         | anything else with a live pid                                 | work, work+cc  |
///
/// RANK 3' IS EVALUATED BEFORE RANK 2 and that is not a typo: a hold whose session has already finished
/// is a card nobody can answer; a hold whose session is still running is the truth no matter what a
/// parallel tool just wrote.
///
/// `Ok(None)` is a REFUSAL ("nothing honest to say"): no blob, or a blob sealed under another (or an
/// unknown) pairing. A record without `ts` is stamped `now`, not dropped.
///
/// # Errors
///
/// Only if an authored plaintext cannot be serialised (it always can).
#[expect(
    clippy::too_many_lines,
    reason = "the ranking reads top to bottom as one table; splitting the rungs apart hides their order"
)]
pub fn compute_session_state<'a>(
    input: &SessionStateInput<'a>,
) -> Result<Option<SessionState<'a>>, StateError> {
    let now = input.now;
    // --- the record vanished between passes -------------------------------------------------------
    // No blob to read, so the caller re-serves the last one it sent. It still must be SAID: a row that
    // silently disappears is the "no silent destructive UI" rule broken on the wire.
    let Some(record) = input.record else {
        return Ok(Some(SessionState {
            state: DisplayState::Ended,
            terminal: true,
            ts: now,
            why: Why::Reap,
            blob: StateBlob::Last,
            agent: AgentWire::Known(Agent::Claude),
            started_at: None,
            attention_kind: None,
        }));
    };

    // --- refusals -----------------------------------------------------------------------------------
    let Some(blob) = record.blob().filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    // Sealed under `record.pairingId`; after a re-pair the current key cannot open it ("Encrypted session
    // forever"). A record with no pairingId is UNKNOWN, never assumed.
    match input.pairing_id {
        Some(current) if record.pairing_id() == Some(current) => {}
        _ => return Ok(None),
    }

    let agent = AgentWire::of(record);
    let is_codex = agent == AgentWire::Known(Agent::Codex);
    let ts = record.ts().unwrap_or(now);
    let ts_ms = js_ms(ts);
    let started_at = record.session_started_at();
    let sealed = StateBlob::Sealed(blob);
    let asking = record.attention_kind();
    let carry = matches!(
        agent,
        AgentWire::Known(Agent::Antigravity | Agent::OpenCode)
    )
    .then_some(blob);
    let session_id = input.session_id;
    let authored = |status: Status, at: UnixMillis, title: Option<&str>| {
        build_state_plaintext(record, status, at, title, Some(session_id))
            .map(|text| StateBlob::Plain { text, carry })
    };
    let of = |state, why, blob, terminal| SessionState {
        state,
        terminal,
        ts,
        why,
        blob,
        agent,
        started_at,
        attention_kind: None,
    };

    // --- rank 1: ended ------------------------------------------------------------------------------
    // Staleness before liveness, so an abandoned file is always retired; the two authored ends first:
    // they are more specific than either clock.
    let op = record.op();
    if input.correctives.ended || op == Some(Op::End) {
        return Ok(Some(of(DisplayState::Ended, Why::End, sealed, true)));
    }
    if record
        .ts()
        .is_some_and(|t| now.0 - t.0 > SESSION_STATE_STALE_MS)
    {
        return Ok(Some(of(DisplayState::Ended, Why::Stale, sealed, true)));
    }
    if !input.pid_alive {
        return Ok(Some(of(DisplayState::Ended, Why::Reap, sealed, true)));
    }

    // --- CC's opinion, gated --------------------------------------------------------------------------
    // CLAUDE ONLY, and never for a PROVISIONAL row: no other agent has an equivalent file, and a
    // provisional row has no trustworthy join. Codex says so on the wire through `/cx`.
    let cc_usable = agent == AgentWire::Known(Agent::Claude) && !record.provisional();
    let opinion = if cc_usable {
        cc_opinion(
            input.cc,
            &CcJoin {
                pid: record.pid_number(),
                session_id,
                proc_started_at: input.cc_proc_started_at,
            },
            now,
        )
    } else {
        None
    };
    let cc_name = opinion.and_then(|o| o.name);
    let says = |status: CcStatus| opinion.filter(|o| o.status == status);
    let busy_after_ts = says(CcStatus::Busy).filter(|o| o.status_updated_at > ts_ms);

    // --- rank 3' (record-terminal), evaluated before the hold ----------------------------------------
    let record_done =
        input.correctives.done || op == Some(Op::Done) || record.last_event() == Some("done");
    // CC HOLDS BACK A PREMATURE DONE: a `Stop` during a fan-out or a long tool-less generation, and CC
    // says busy NEWER than the record's own write. Falls through to rank 5 with an authored working blob.
    if record_done && busy_after_ts.is_none() {
        // THE BLOB IS AUTHORED, never the record's own: THE RECORD'S BLOB CANNOT CARRY A STATE THE RECORD
        // ITSELF DID NOT WRITE. A corrective done is written as `{...record, op:"done"}`, so the previous
        // hook's `prio` and `blob` survive on disk; passing that blob through painted a FINISHED session
        // needsAttention (field report 2026-08-03), outranking a running one for the island.
        //
        // Stamped at `ts` (the record's own), NOT `now`: the feed signs the pre-seal description, so a
        // stamp that moved every sweep would re-seal and wake every long poll on a session that is over.
        let why = if says(CcStatus::Idle).is_some() {
            Why::DoneCc
        } else if is_codex {
            Why::DoneCx
        } else {
            Why::Done
        };
        let blob = authored(Status::Done, ts, cc_name)?;
        return Ok(Some(of(DisplayState::Done, why, blob, false)));
    }

    // --- rank 2: a live hold --------------------------------------------------------------------------
    // The card's blob is the hold's blob VERBATIM — sealed by the hook with its own `ev:hold` dbg tail.
    if state_hold_live(input.hold, input.hold_pid_alive, now)
        && let Some(card) = input.hold.and_then(|h| h.blob.non_empty())
    {
        return Ok(Some(SessionState {
            attention_kind: asking,
            ..of(
                DisplayState::DecisionPending,
                Why::Hold,
                StateBlob::Sealed(card),
                false,
            )
        }));
    }

    // --- rank 3 (CC-driven): a missed done, or an Esc-interrupt ---------------------------------------
    // CC flips to idle the moment the turn ends — seconds before the transcript scan notices. Strictly
    // bounded (invariant 19): it may only advance a WORKING row; it never touches a prio:1 attention
    // episode (a prompt the user is looking at reads idle to CC) and never creates a row.
    if !record_done
        && record.prio() != Some(Prio::High)
        && record.last_event() != Some("needsAttention")
        && let Some(idle) =
            says(CcStatus::Idle).filter(|o| o.status_updated_at > ts_ms + CC_IDLE_DONE_GRACE_MS)
    {
        let at = UnixMillis::from_js(idle.status_updated_at).unwrap_or(ts);
        let blob = authored(Status::Done, at, cc_name)?;
        return Ok(Some(of(DisplayState::Done, Why::DoneCc, blob, false)));
    }

    // --- rank 4: needsAttention -----------------------------------------------------------------------
    // `attn/net` is the SAME rung with a different cause named (NOM-45), read ONLY here: a
    // done/working/ended row must never wear a previous episode's stall marker.
    if record.prio() == Some(Prio::High) {
        let why = if record.attention_stalled_at().is_some() {
            Why::AttnNet
        } else {
            Why::Attn
        };
        return Ok(Some(SessionState {
            attention_kind: asking,
            ..of(DisplayState::NeedsAttention, why, sealed, false)
        }));
    }

    // --- rank 5: working ------------------------------------------------------------------------------
    let why = if busy_after_ts.is_some() {
        Why::WorkCc
    } else if is_codex {
        Why::WorkCx
    } else {
        Why::Work
    };
    // The one case the record's own blob cannot carry: it says done, we computed working. Stamped at CC'S
    // OWN STATUS WRITE, not `now`: `now` re-signed this blob every wall second and woke every LAN long
    // poll for as long as CC kept saying busy. (`busy_after_ts` is always set when `record_done` is — the
    // only path here with a done record is the held-back one; the `ts` fallback is belt and braces.)
    let blob = if record_done {
        let at = busy_after_ts
            .and_then(|o| UnixMillis::from_js(o.status_updated_at))
            .unwrap_or(ts);
        authored(Status::Working, at, cc_name)?
    } else {
        sealed
    };
    Ok(Some(of(DisplayState::Working, why, blob, false)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::base::fsx::testdir::TestDir;
    use crate::base::json::{parse_object, to_js_json};
    use crate::crypto::vectors::{rows, str_at};
    use crate::session::marker::parse_hold;
    use serde_json::Value;

    /// A CC file object from a vector, through the real parser (so wrong-typed fields drop exactly as
    /// they would from disk).
    fn cc_of(v: &Value) -> Option<CcSessionFile> {
        v.is_object()
            .then(|| parse_cc_session_file(&v.to_string()))
            .flatten()
    }

    fn js(v: &Value) -> String {
        to_js_json(v).unwrap()
    }

    #[test]
    fn cc_vectors() {
        for r in rows("ledger-session-state-cc.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            let expected = &r["expected"];
            if name.starts_with("parseCcSessionFile") {
                match parse_cc_session_file(str_at(&r, "/input/raw")) {
                    None => assert!(expected.is_null(), "{name}"),
                    Some(f) => assert_eq!(to_js_json(&f).unwrap(), js(expected), "{name}"),
                }
            } else if name.starts_with("parseCcProcStart") {
                let got = input["value"].as_str().and_then(parse_cc_proc_start);
                assert_eq!(got, expected.as_i64(), "{name}");
            } else if name.starts_with("ccOpinion") {
                let file = cc_of(&input["file"]);
                let join = CcJoin {
                    pid: input["join"]["pid"].as_f64(),
                    session_id: str_at(&r, "/input/join/sessionId"),
                    proc_started_at: input["join"]["procStartedAt"].as_f64(),
                };
                let now = UnixMillis(input["now"].as_i64().unwrap());
                match cc_opinion(file.as_ref(), &join, now) {
                    None => assert!(expected.is_null(), "{name}"),
                    Some(o) => {
                        let mut want = serde_json::Map::new();
                        want.insert("status".into(), o.status.as_str().into());
                        want.insert("statusUpdatedAt".into(), o.status_updated_at.into());
                        if let Some(n) = o.name {
                            want.insert("name".into(), n.into());
                        }
                        assert_eq!(to_js_json(&want).unwrap(), js(expected), "{name}");
                    }
                }
            } else {
                panic!("unhandled row {name}");
            }
        }
    }

    fn state_json(s: &SessionState<'_>) -> String {
        let mut o = serde_json::Map::new();
        o.insert("state".into(), s.state.as_str().into());
        o.insert("terminal".into(), s.terminal.into());
        o.insert("ts".into(), s.ts.0.into());
        o.insert("why".into(), s.why.as_str().into());
        let mut b = serde_json::Map::new();
        match &s.blob {
            StateBlob::Sealed(v) => {
                b.insert("kind".into(), "sealed".into());
                b.insert("value".into(), (*v).into());
            }
            StateBlob::Plain { text, carry } => {
                b.insert("kind".into(), "plain".into());
                b.insert("value".into(), Value::Object(parse_object(text).unwrap()));
                if let Some(c) = carry {
                    b.insert("carry".into(), (*c).into());
                }
            }
            StateBlob::Last => {
                b.insert("kind".into(), "last".into());
            }
        }
        o.insert("blob".into(), Value::Object(b));
        o.insert("agent".into(), s.agent.as_str().into());
        if let Some(t) = s.started_at {
            o.insert("startedAt".into(), t.0.into());
        }
        if let Some(k) = s.attention_kind {
            o.insert("attentionKind".into(), k.as_str().into());
        }
        to_js_json(&o).unwrap()
    }

    #[test]
    fn session_state_vectors() {
        for r in rows("ledger-session-state.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let record = i["record"]
                .is_object()
                .then(|| Record::parse(&i["record"].to_string()).unwrap());
            let hold_text = i["hold"].is_object().then(|| i["hold"].to_string());
            let mut scratch = None;
            let hold = hold_text
                .as_deref()
                .and_then(|t| parse_hold(t, &mut scratch));
            let cc = cc_of(&i["cc"]);
            let input = SessionStateInput {
                session_id: str_at(&r, "/input/sessionId"),
                record: record.as_ref(),
                pairing_id: i["pairingId"].as_str(),
                hold: hold.as_ref(),
                pid_alive: i["pidAlive"].as_bool().unwrap(),
                hold_pid_alive: i["holdPidAlive"].as_bool() == Some(true),
                cc: cc.as_ref(),
                cc_proc_started_at: i["ccProcStartedAt"].as_f64(),
                correctives: Correctives {
                    ended: i["correctives"]["ended"].as_bool() == Some(true),
                    done: i["correctives"]["done"].as_bool() == Some(true),
                },
                now: UnixMillis(i["now"].as_i64().unwrap()),
            };
            match compute_session_state(&input).unwrap() {
                None => assert!(r["expected"].is_null(), "{name}: refused"),
                Some(s) => assert_eq!(state_json(&s), js(&r["expected"]), "{name}"),
            }
        }
    }

    #[cfg(unix)] // Windows: the vectors are written with Unix paths, not built yet
    #[test]
    fn plaintext_vectors() {
        for r in rows("ledger-session-state-plaintext.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let dir = TestDir::new("state-plain");
            let root = dir.path().to_str().unwrap();
            if let Some(fixture) = i["fixture"].as_object().or(r["fixture"].as_object()) {
                for (rel, body) in fixture {
                    let p = dir.path().join(rel);
                    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                    std::fs::write(p, body.as_str().unwrap()).unwrap();
                }
            }
            let rooted = |v: &Value| v.to_string().replace("<root>", root);
            let record = Record::parse(&rooted(&i["record"])).unwrap();
            let status = match str_at(&r, "/input/status") {
                "done" => Status::Done,
                "working" => Status::Working,
                other => panic!("{name}: status {other}"),
            };
            let text = build_state_plaintext(
                &record,
                status,
                UnixMillis(i["at"].as_i64().unwrap()),
                i["titleFallback"].as_str(),
                i["sessionId"].as_str(),
            )
            .unwrap();
            let want: Value = serde_json::from_str(&rooted(&r["expected"])).unwrap();
            assert_eq!(text, js(&want), "{name}");
        }
    }

    #[test]
    fn proc_start_follows_date_utc_rules() {
        // A two-digit year means 19xx, as `Date.UTC` reads it.
        assert_eq!(parse_cc_proc_start("Thu Jan  1 00:00:00 0070"), Some(0));
        // Minutes past 59 overflow into the hour on the same day: accepted, as `Date.UTC` does.
        assert_eq!(
            parse_cc_proc_start("Thu Jan  1 00:99:00 1970"),
            Some(99 * 60_000)
        );
        // Hours that roll into the next day change the day of month: refused.
        assert_eq!(parse_cc_proc_start("Thu Jan  1 25:00:00 1970"), None);
        assert!(parse_cc_proc_start("Thu Feb 29 10:00:00 2028").is_some());
        assert_eq!(parse_cc_proc_start("Thu Feb 29 10:00:00 2026"), None);
        // JavaScript `\s` (NBSP, BOM) separates; NEL does not.
        assert!(parse_cc_proc_start("\u{feff}Sat\u{a0}Aug  1 20:11:34 2026\n").is_some());
        assert_eq!(parse_cc_proc_start("Sat\u{85}Aug  1 20:11:34 2026"), None);
        assert_eq!(parse_cc_proc_start("Sat Aug 123 20:11:34 2026"), None);
        assert_eq!(parse_cc_proc_start("Saturday Aug 1 20:11:34 2026"), None);
        assert_eq!(parse_cc_proc_start("Sät Aug  1 20:11:34 2026"), None);
    }

    #[test]
    fn hold_liveness_gate() {
        let now = UnixMillis(10_000_000);
        let mut scratch = None;
        let text = r#"{"blob":"x","at":9400000,"pid":7}"#;
        let hold = parse_hold(text, &mut scratch).unwrap();
        assert!(
            state_hold_live(Some(&hold), true, now),
            "exactly at the TTL"
        );
        assert!(!state_hold_live(Some(&hold), false, now), "holder dead");
        assert!(!state_hold_live(None, true, now));
        let mut scratch = None;
        let old = r#"{"blob":"x","at":9399999,"pid":7}"#;
        let hold = parse_hold(old, &mut scratch).unwrap();
        assert!(
            !state_hold_live(Some(&hold), true, now),
            "1 ms past the TTL"
        );
    }
}
