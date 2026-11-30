//! The marker files beside session records: the remote-approval `.hold`, the phone-interrupt flags, Devin
//! "Always allow" grants, and the Antigravity reply inbox, receipts, nudge and resume stamps
//! (`shared.ts:2198-2428`; `antigravity-inbox.ts` file formats).
//!
//! None ends in `.json`, on purpose: every reader of `sessions/` filters on that extension, so a marker
//! is never mistaken for a session row. All are written atomically 0600.
//!
//! M2 brings the formats and the primitive reads/writes; the inbox protocol built on them (take, cancel,
//! receipt eviction) arrives with the Antigravity hook (M5).

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{LenientNumber, LenientStr, from_object_text, to_js_json};
use crate::base::procs::Pid;

use super::{ConversationId, SessionId};

/// Markers are small; a sealed hold card is at most ~3 KB.
const MARKER_READ_LIMIT: usize = 64 * 1024;

pub const DECISION_HOLD_SUFFIX: &str = ".hold";

/// `<id>.hold`.
pub fn hold_file_name(session_id: &SessionId) -> String {
    format!("{}{DECISION_HOLD_SUFFIX}", session_id.as_str())
}

/// One live remote-approval hold (`DecisionHold`): the record channel's copy of the decision card, so the
/// LAN feed can serve it and outrank the plain attention frame CC's Notification hook writes meanwhile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionHold {
    /// The SEALED card, byte-identical to the blob posted to `/v1/cc/decision`.
    pub blob: String,
    /// When the hold began (epoch ms): the TTL anchor.
    pub at: i64,
    /// The HOLDING HOOK's pid (not the session's): probed for liveness, so a killed hook releases the card.
    pub pid: u32,
    /// APPEND-LAST: the holding decision's id, the compare-and-clear discriminator when holds share one
    /// process (OpenCode).
    #[serde(rename = "holdId", skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<String>,
    /// APPEND-LAST (NOM-165): the decision's requestId, so the helper can retire the worker's card when the
    /// holder dies without its `finally`.
    #[serde(rename = "requestId", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// What a hold marker on disk says, read leniently: the readers only trust each field when it has the
/// right type (`typeof marker.pid === "number"`), so one malformed field never hides the others.
#[derive(Debug, Default, Deserialize)]
pub struct HoldMarker<'a> {
    #[serde(borrow, default)]
    pub blob: LenientStr<'a>,
    #[serde(default)]
    pub at: LenientNumber,
    #[serde(default)]
    pub pid: LenientNumber,
    #[serde(rename = "holdId", borrow, default)]
    pub hold_id: LenientStr<'a>,
    #[serde(rename = "requestId", borrow, default)]
    pub request_id: LenientStr<'a>,
}

/// Stamp a live hold beside its session record.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_decision_hold(
    sessions_dir: &Path,
    session_id: &SessionId,
    hold: &DecisionHold,
) -> io::Result<()> {
    let text = to_js_json(hold).map_err(io::Error::other)?;
    fsx::atomic_write(
        &sessions_dir.join(hold_file_name(session_id)),
        text.as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

/// The marker's text, or `None` when there is none (the overwhelmingly common case) or it is unreadable.
/// Parse it with [`parse_hold`].
pub fn read_decision_hold_text(sessions_dir: &Path, session_id: &SessionId) -> Option<String> {
    fsx::read_limited(
        &sessions_dir.join(hold_file_name(session_id)),
        MARKER_READ_LIMIT,
    )
    .ok()
}

/// A marker's fields; `None` for text that is not a JSON object. `scratch` holds a repaired copy when
/// the text needs the `JSON.parse` repairs (see [`from_object_text`]).
pub fn parse_hold<'a>(text: &'a str, scratch: &'a mut Option<String>) -> Option<HoldMarker<'a>> {
    from_object_text(text, scratch)
}

/// Remove a hold marker, COMPARE-AND-CLEAR (`clearDecisionHoldAt`). Claude runs tools in parallel, so a
/// second permission hook may have stamped its hold over ours: a marker owned by another pid, or by the
/// same pid under a different `holdId` (both present), is left alone. An unreadable marker is removed
/// (nobody can own it). `before_unlink` runs only when the clear is accepted and always BEFORE the unlink:
/// the LAN feed reads record and marker independently, so the record must be settled first. Returns
/// whether this caller owned the marker.
pub fn clear_decision_hold(
    sessions_dir: &Path,
    session_id: &SessionId,
    pid: Pid,
    hold_id: Option<&str>,
    before_unlink: impl FnOnce(),
) -> bool {
    let path = sessions_dir.join(hold_file_name(session_id));
    let text = fsx::read_limited(&path, MARKER_READ_LIMIT).ok();
    let mut scratch = None;
    if let Some(text) = &text
        && let Some(marker) = parse_hold(text, &mut scratch)
    {
        if marker
            .pid
            .0
            .is_some_and(|owner| Pid::from_f64(owner) != Some(pid))
        {
            return false; // a newer hold owns this session now
        }
        if let (Some(mine), Some(theirs)) = (hold_id, marker.hold_id.get())
            && mine != theirs
        {
            return false; // same process, a sibling decision stamped over ours
        }
    }
    before_unlink();
    fsx::remove_if_present(&path);
    true
}

/// Which phone-interrupt flag: Claude's status hook, Antigravity's, or OpenCode's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptFlag {
    Claude,
    Antigravity,
    OpenCode,
}

impl InterruptFlag {
    pub const fn suffix(self) -> &'static str {
        match self {
            InterruptFlag::Claude => ".interrupt",
            InterruptFlag::Antigravity => ".agy-interrupt",
            InterruptFlag::OpenCode => ".oc-interrupt",
        }
    }
}

/// A flag older than this is ignored: an hour covers the longest tool, and only a crashed session leaves
/// one behind (`INTERRUPT_FLAG_MAX_AGE_MS`).
pub const INTERRUPT_FLAG_MAX_AGE_MS: u32 = 3_600_000;

pub fn interrupt_file_name(session_id: &SessionId, flag: InterruptFlag) -> String {
    format!("{}{}", session_id.as_str(), flag.suffix())
}

#[derive(Serialize)]
struct InterruptStamp {
    at: i64,
}

/// `{"at":<ms>}`, written by the helper when a validated interrupt command names a hook-flag agent.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_interrupt_flag(
    sessions_dir: &Path,
    session_id: &SessionId,
    now: UnixMillis,
    flag: InterruptFlag,
) -> io::Result<()> {
    let text = to_js_json(&InterruptStamp { at: now.0 }).map_err(io::Error::other)?;
    fsx::atomic_write(
        &sessions_dir.join(interrupt_file_name(session_id, flag)),
        text.as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

/// Is a fresh flag present? Deliberately does NOT consume it: every other tool call already queued in the
/// same assistant message must be denied too.
pub fn interrupt_flag_set(
    sessions_dir: &Path,
    session_id: &SessionId,
    now: UnixMillis,
    flag: InterruptFlag,
) -> bool {
    #[derive(Deserialize)]
    struct Stamp {
        #[serde(default)]
        at: LenientNumber,
    }
    let Ok(text) = fsx::read_limited(
        &sessions_dir.join(interrupt_file_name(session_id, flag)),
        MARKER_READ_LIMIT,
    ) else {
        return false;
    };
    let mut scratch = None;
    from_object_text::<Stamp>(&text, &mut scratch)
        .and_then(|s| s.at.0)
        .is_some_and(|at| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "epoch milliseconds are far below 2^53, as in JavaScript"
            )]
            let now = now.0 as f64;
            now - at <= f64::from(INTERRUPT_FLAG_MAX_AGE_MS)
        })
}

pub fn clear_interrupt_flag(sessions_dir: &Path, session_id: &SessionId, flag: InterruptFlag) {
    fsx::remove_if_present(&sessions_dir.join(interrupt_file_name(session_id, flag)));
}

pub const DEVIN_GRANTS_SUFFIX: &str = ".devin-allow";

/// A Devin session's grants file.
pub fn devin_grants_path(sessions_dir: &Path, session_id: &SessionId) -> std::path::PathBuf {
    sessions_dir.join(format!("{}{DEVIN_GRANTS_SUFFIX}", session_id.as_str()))
}

/// Forget the grants of the session whose RECORD is at `record_path` (`<dir>/<id>.json`): a grant never
/// outlives its row into a later session reusing the slug. A no-op for every other agent.
pub fn forget_devin_grants(record_path: &Path) {
    if record_path.extension().is_some_and(|e| e == "json") {
        fsx::remove_if_present(&record_path.with_extension("devin-allow"));
    }
}

/// Forget EVERY session's grants (unpair, reset, a new pairing): no Always-allow outlives its pairing.
pub fn forget_all_devin_grants(sessions_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(DEVIN_GRANTS_SUFFIX)
        {
            fsx::remove_if_present(&entry.path());
        }
    }
}

/// Antigravity reply files: `<conv>.<mid>.agy-inbox`, `<conv>.<mid>.agy-reply`, `<conv>.agy-nudge`,
/// `<conv>.agy-resume`.
pub const AGY_INBOX_SUFFIX: &str = ".agy-inbox";
pub const AGY_RECEIPT_SUFFIX: &str = ".agy-reply";
pub const AGY_NUDGE_SUFFIX: &str = ".agy-nudge";
pub const AGY_RESUME_SUFFIX: &str = ".agy-resume";
/// The phone refuses (never truncates) a longer message.
pub const REPLY_TEXT_MAX_CHARS: usize = 4000;

/// The phone's message id: 8–64 of `[A-Za-z0-9_-]`, no dots (it is spliced into a file name after the
/// conversation id, so this check is also the path-safety check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageId(String);

impl MessageId {
    pub fn parse(v: &str) -> Option<Self> {
        let ok = (8..=64).contains(&v.len())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        ok.then(|| MessageId(v.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A message the agent may receive: non-blank, at most 4,000 UTF-16 units, no control character but `\n`.
pub fn reply_text(v: &str) -> Option<&str> {
    let ok = !crate::base::jsstr::js_trim(v).is_empty()
        && crate::base::jsstr::utf16_len(v) <= REPLY_TEXT_MAX_CHARS
        && !v
            .chars()
            .any(|c| matches!(c, '\u{0}'..='\u{9}' | '\u{B}'..='\u{1F}' | '\u{7F}'));
    ok.then_some(v)
}

/// A queued phone message: `{"mid","text","ts"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueuedReply<'a> {
    pub mid: &'a str,
    pub text: &'a str,
    pub ts: i64,
}

/// A reply's receipt, the one letter in its `.agy-reply` file: q queued · w waking (Nomo is starting an
/// `agy` to resume the conversation) · d delivered · r resumed (the resumed run reached its first step) ·
/// c cancelled · x refused (or a resumed run died before its first step). Forward-only: q < w < d/r; c and
/// x are final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Queued,
    Waking,
    Delivered,
    Resumed,
    Cancelled,
    Refused,
}

impl Receipt {
    pub const fn letter(self) -> &'static str {
        match self {
            Receipt::Queued => "q",
            Receipt::Waking => "w",
            Receipt::Delivered => "d",
            Receipt::Resumed => "r",
            Receipt::Cancelled => "c",
            Receipt::Refused => "x",
        }
    }

    /// The receipt a file's trimmed text names (`/^[qwdrcx]$/`).
    pub fn parse(text: &str) -> Option<Receipt> {
        Some(match crate::base::jsstr::js_trim(text) {
            "q" => Receipt::Queued,
            "w" => Receipt::Waking,
            "d" => Receipt::Delivered,
            "r" => Receipt::Resumed,
            "c" => Receipt::Cancelled,
            "x" => Receipt::Refused,
            _ => return None,
        })
    }
}

fn reply_file(
    sessions_dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
    suffix: &str,
) -> std::path::PathBuf {
    sessions_dir.join(format!("{}.{}{suffix}", conv.as_str(), mid.as_str()))
}

///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_receipt(
    sessions_dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
    receipt: Receipt,
) -> io::Result<()> {
    fsx::atomic_write(
        &reply_file(sessions_dir, conv, mid, AGY_RECEIPT_SUFFIX),
        receipt.letter().as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

pub fn read_receipt(
    sessions_dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
) -> Option<Receipt> {
    Receipt::parse(
        &fsx::read_limited(
            &reply_file(sessions_dir, conv, mid, AGY_RECEIPT_SUFFIX),
            MARKER_READ_LIMIT,
        )
        .ok()?,
    )
}

/// Queue one message: the `q` receipt FIRST (a consumer can then never deliver a message the phone was
/// not told is queued), then the message file.
///
/// # Errors
///
/// The first write's I/O error (no message file is written without its receipt).
pub fn enqueue_reply(
    sessions_dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
    reply: &QueuedReply<'_>,
) -> io::Result<()> {
    write_receipt(sessions_dir, conv, mid, Receipt::Queued)?;
    let text = to_js_json(reply).map_err(io::Error::other)?;
    fsx::atomic_write(
        &reply_file(sessions_dir, conv, mid, AGY_INBOX_SUFFIX),
        text.as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

/// The nudge stamp (epoch-ms text) that stops a Stop from continuing twice in a row for queued messages.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_nudge(sessions_dir: &Path, conv: &ConversationId, now: UnixMillis) -> io::Result<()> {
    fsx::atomic_write(
        &sessions_dir.join(format!("{}{AGY_NUDGE_SUFFIX}", conv.as_str())),
        now.0.to_string().as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

/// The resume stamp: the pid that resumed the conversation, as text.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_resume(sessions_dir: &Path, conv: &ConversationId, pid: Pid) -> io::Result<()> {
    fsx::atomic_write(
        &sessions_dir.join(format!("{}{AGY_RESUME_SUFFIX}", conv.as_str())),
        pid.0.to_string().as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(id: &str) -> SessionId {
        SessionId::parse(id).unwrap()
    }

    fn conv(id: &str) -> ConversationId {
        ConversationId::parse(id).unwrap()
    }
    use crate::base::fsx::testdir::TestDir;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn marker_vectors() {
        for r in rows("m2-marker.json") {
            let name = str_at(&r, "/name");
            let dir = TestDir::new("marker");
            let d = dir.path();
            let input = &r["input"];
            if name.starts_with("hold ") {
                let h = &input["hold"];
                let hold = DecisionHold {
                    blob: h["blob"].as_str().unwrap().to_owned(),
                    at: h["at"].as_i64().unwrap(),
                    pid: u32::try_from(h["pid"].as_u64().unwrap()).unwrap(),
                    hold_id: h["holdId"].as_str().map(str::to_owned),
                    request_id: h["requestId"].as_str().map(str::to_owned),
                };
                write_decision_hold(d, &sid("s1"), &hold).unwrap();
                assert_eq!(
                    std::fs::read_to_string(d.join(str_at(&r, "/expected/file"))).unwrap(),
                    str_at(&r, "/expected/text"),
                    "{name}"
                );
            } else if name.starts_with("interrupt ") {
                let flag = match input["suffix"].as_str().unwrap() {
                    ".agy-interrupt" => InterruptFlag::Antigravity,
                    ".oc-interrupt" => InterruptFlag::OpenCode,
                    _ => InterruptFlag::Claude,
                };
                let now = UnixMillis(input["now"].as_i64().unwrap());
                write_interrupt_flag(d, &sid("s1"), now, flag).unwrap();
                assert_eq!(
                    std::fs::read_to_string(d.join(str_at(&r, "/expected/file"))).unwrap(),
                    str_at(&r, "/expected/text"),
                    "{name}"
                );
                assert!(interrupt_flag_set(
                    d,
                    &sid("s1"),
                    UnixMillis(now.0 + i64::from(INTERRUPT_FLAG_MAX_AGE_MS)),
                    flag
                ));
                assert!(!interrupt_flag_set(
                    d,
                    &sid("s1"),
                    UnixMillis(now.0 + i64::from(INTERRUPT_FLAG_MAX_AGE_MS) + 1),
                    flag
                ));
            } else if name.starts_with("agy inbox") {
                let reply = &input["reply"];
                let mid = MessageId::parse(reply["mid"].as_str().unwrap()).unwrap();
                let q = QueuedReply {
                    mid: mid.as_str(),
                    text: reply["text"].as_str().unwrap(),
                    ts: reply["ts"].as_i64().unwrap(),
                };
                enqueue_reply(d, &conv(input["conv"].as_str().unwrap()), &mid, &q).unwrap();
                assert_eq!(
                    std::fs::read_to_string(d.join(str_at(&r, "/expected/inboxFile"))).unwrap(),
                    str_at(&r, "/expected/inboxText")
                );
                assert_eq!(
                    std::fs::read_to_string(d.join(str_at(&r, "/expected/receiptFile"))).unwrap(),
                    str_at(&r, "/expected/receiptText")
                );
            } else if name.starts_with("agy receipt") {
                let mid = MessageId::parse(input["mid"].as_str().unwrap()).unwrap();
                write_receipt(
                    d,
                    &conv(input["conv"].as_str().unwrap()),
                    &mid,
                    Receipt::parse(input["state"].as_str().unwrap()).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    read_receipt(d, &conv(input["conv"].as_str().unwrap()), &mid)
                        .map(Receipt::letter),
                    Some(str_at(&r, "/expected/receiptText"))
                );
            } else {
                panic!("unhandled marker row {name}");
            }
        }
    }

    #[test]
    fn compare_and_clear() {
        let dir = TestDir::new("clear");
        let d = dir.path();
        let hold = |pid, hold_id: Option<&str>| DecisionHold {
            blob: "B".into(),
            at: 1,
            pid,
            hold_id: hold_id.map(str::to_owned),
            request_id: None,
        };
        write_decision_hold(d, &sid("s"), &hold(7, None)).unwrap();
        let mut ran = false;
        assert!(
            !clear_decision_hold(d, &sid("s"), Pid(8), None, || ran = true),
            "another pid owns it"
        );
        assert!(!ran);
        assert!(d.join("s.hold").exists());
        write_decision_hold(d, &sid("s"), &hold(7, Some("h1"))).unwrap();
        assert!(
            !clear_decision_hold(d, &sid("s"), Pid(7), Some("h2"), || ()),
            "sibling decision in the same process"
        );
        assert!(
            clear_decision_hold(d, &sid("s"), Pid(7), None, || ()),
            "no holdId on our side: pid alone decides"
        );
        assert!(!d.join("s.hold").exists());
        std::fs::write(d.join("s.hold"), "garbage").unwrap();
        let mut order = Vec::new();
        assert!(clear_decision_hold(d, &sid("s"), Pid(1), Some("x"), || {
            order.push(d.join("s.hold").exists());
        }));
        assert_eq!(order, vec![true], "before_unlink runs before the unlink");
        assert!(
            clear_decision_hold(d, &sid("s"), Pid(1), None, || ()),
            "no marker: nothing to do, still ours"
        );
    }

    #[test]
    fn devin_grants_and_reply_validation() {
        let dir = TestDir::new("grants");
        let d = dir.path();
        for id in ["a", "b"] {
            std::fs::write(devin_grants_path(d, &sid(id)), "[]").unwrap();
        }
        forget_devin_grants(&d.join("a.json"));
        assert!(
            !devin_grants_path(d, &sid("a")).exists() && devin_grants_path(d, &sid("b")).exists()
        );
        forget_all_devin_grants(d);
        assert!(!devin_grants_path(d, &sid("b")).exists());
        assert!(MessageId::parse("mid_ABC-1").is_some());
        for bad in [
            "short",
            "has.dot.inside",
            "../../etc/passwd",
            &"x".repeat(65),
        ] {
            assert!(MessageId::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(reply_text("hi\nthere"), Some("hi\nthere"));
        for bad in ["", "  ", "tab\there", &"x".repeat(4001)] {
            assert!(reply_text(bad).is_none());
        }
        write_nudge(d, &conv("c"), UnixMillis(5)).unwrap();
        write_resume(d, &conv("c"), Pid(9)).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("c.agy-nudge")).unwrap(), "5");
        assert_eq!(
            std::fs::read_to_string(d.join("c.agy-resume")).unwrap(),
            "9"
        );
    }
}
