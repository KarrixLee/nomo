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
use crate::base::json::{JsonObject, LenientNumber, LenientStr, from_object_text, to_js_json};
use crate::base::procs::Pid;
use crate::crypto::kdf::sha256_hex;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DecisionHold<'a> {
    /// The SEALED card, byte-identical to the blob posted to `/v1/cc/decision`.
    pub blob: &'a str,
    /// When the hold began (epoch ms): the TTL anchor.
    pub at: i64,
    /// The HOLDING HOOK's pid (not the session's): probed for liveness, so a killed hook releases the card.
    pub pid: u32,
    /// APPEND-LAST: the holding decision's id, the compare-and-clear discriminator when holds share one
    /// process (OpenCode).
    #[serde(rename = "holdId", skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<&'a str>,
    /// APPEND-LAST (NOM-165): the decision's requestId, so the helper can retire the worker's card when the
    /// holder dies without its `finally`.
    #[serde(rename = "requestId", skip_serializing_if = "Option::is_none")]
    pub request_id: Option<&'a str>,
    /// APPEND-LAST: [`held_call`] of the tool call that is being asked about, where its question can also be
    /// answered in the terminal (Claude Code). That call's own `PostToolUse` then says the question is over.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<&'a str>,
}

/// One tool call as a hold marker names it: a hash of its name and its input (the keys in any order). Claude
/// Code gives a `PermissionRequest` no call id.
pub fn held_call(tool_name: &str, tool_input: &JsonObject) -> Option<String> {
    let keys: std::collections::BTreeMap<_, _> = tool_input.iter().collect();
    Some(sha256_hex(&to_js_json(&(tool_name, keys)).ok()?))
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
    #[serde(borrow, default)]
    pub call: LenientStr<'a>,
}

/// Stamp a live hold beside its session record.
///
/// # Errors
///
/// The atomic write's I/O error.
pub fn write_decision_hold(
    sessions_dir: &Path,
    session_id: &SessionId,
    hold: &DecisionHold<'_>,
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
///
/// THE UNLINK RE-CHECKS WHAT IT REMOVES (NOM-265): `before_unlink` seals and rewrites the record, and a
/// parallel prompt's hook can stamp its own hold in that window; a plain unlink then deleted the NEWER
/// hold, and the LAN feed stopped outranking the attention frame with its card. The marker is moved aside
/// to a name unique to this call (one atomic rename), judged again there, and a hold that turns out not to
/// be ours is linked straight back (unless a still newer one has landed meanwhile, which then wins).
pub fn clear_decision_hold(
    sessions_dir: &Path,
    session_id: &SessionId,
    pid: Pid,
    hold_id: Option<&str>,
    before_unlink: impl FnOnce(),
) -> bool {
    let path = sessions_dir.join(hold_file_name(session_id));
    if !hold_is_ours(&path, pid, hold_id) {
        return false;
    }
    before_unlink();
    // Unique to this call: holds of one process (OpenCode) clear under the same pid.
    let seq = CLEAR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut moved = path.clone().into_os_string();
    moved.push(format!(".{}.{seq}.clearing", std::process::id()));
    let moved = std::path::PathBuf::from(moved);
    if std::fs::rename(&path, &moved).is_err() {
        return true; // already gone (an op:end removed it)
    }
    if !hold_is_ours(&moved, pid, hold_id) {
        let _ = std::fs::hard_link(&moved, &path);
    }
    fsx::remove_if_present(&moved);
    true
}

/// Numbers each clear's moved-aside name within this process.
static CLEAR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// May this hook clear the marker at `path`? Not when another pid owns it, nor (both present) another
/// `holdId` of the same pid. No marker, or one that is unreadable or not an object, is nobody's.
fn hold_is_ours(path: &Path, pid: Pid, hold_id: Option<&str>) -> bool {
    let Ok(text) = fsx::read_limited(path, MARKER_READ_LIMIT) else {
        return true;
    };
    let mut scratch = None;
    let Some(marker) = parse_hold(&text, &mut scratch) else {
        return true;
    };
    if marker
        .pid
        .0
        .is_some_and(|owner| Pid::from_f64(owner) != Some(pid))
    {
        return false; // a newer hold owns this session now
    }
    // Same process: a sibling decision stamped over ours.
    !matches!((hold_id, marker.hold_id.get()), (Some(mine), Some(theirs)) if mine != theirs)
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

/// The lock of the one process that has a Muse session's pending requests on the phone (`agents/muse/ask.rs`).
pub const MUSE_ASK_LOCK_SUFFIX: &str = ".muse-ask";

pub fn muse_ask_lock_path(sessions_dir: &Path, session_id: &SessionId) -> std::path::PathBuf {
    sessions_dir.join(format!("{}{MUSE_ASK_LOCK_SUFFIX}", session_id.as_str()))
}

/// The row is gone: its lock file goes with it.
pub fn forget_muse_ask_lock(record_path: &Path) {
    crate::base::fsx::remove_if_present(&record_path.with_extension("muse-ask"));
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
                    blob: h["blob"].as_str().unwrap(),
                    at: h["at"].as_i64().unwrap(),
                    pid: u32::try_from(h["pid"].as_u64().unwrap()).unwrap(),
                    hold_id: h["holdId"].as_str(),
                    request_id: h["requestId"].as_str(),
                    call: None,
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
        let hold = |pid, hold_id: Option<&'static str>| DecisionHold {
            blob: "B",
            at: 1,
            pid,
            hold_id,
            request_id: None,
            call: None,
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

    /// HK-2653 (NOM-265): a parallel permission hook that stamps its own hold while ours is settling the
    /// record (the `before_unlink` window: a seal and a record rewrite) keeps it; only our marker goes.
    #[test]
    fn a_hold_stamped_while_ours_settles_survives_our_clear() {
        let dir = TestDir::new("clear-race");
        let d = dir.path();
        let hold = |pid, hold_id: Option<&'static str>| DecisionHold {
            blob: "B",
            at: 1,
            pid,
            hold_id,
            request_id: None,
            call: None,
        };
        for (theirs, ours_id) in [(hold(8, None), None), (hold(7, Some("h2")), Some("h1"))] {
            write_decision_hold(d, &sid("s"), &hold(7, ours_id)).unwrap();
            assert!(clear_decision_hold(d, &sid("s"), Pid(7), ours_id, || {
                write_decision_hold(d, &sid("s"), &theirs).unwrap();
            }));
            let left = read_decision_hold_text(d, &sid("s"));
            let mut scratch = None;
            let marker = left.as_deref().and_then(|t| parse_hold(t, &mut scratch));
            let owner = marker.map(|m| (m.pid.0, m.hold_id.get().map(str::to_owned)));
            assert_eq!(
                owner,
                Some((
                    Some(f64::from(theirs.pid)),
                    theirs.hold_id.map(str::to_owned)
                )),
                "{left:?}"
            );
            std::fs::remove_file(d.join("s.hold")).unwrap();
        }
        // Nothing but the marker itself is ever left behind.
        assert_eq!(std::fs::read_dir(d).unwrap().count(), 0);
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
