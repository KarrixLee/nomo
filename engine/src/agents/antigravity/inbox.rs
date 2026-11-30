//! Phone → Antigravity REPLIES, the hook side (`core/antigravity-inbox.ts`): taking the queued messages of
//! a conversation for a `PreInvocation`'s `injectSteps`, the Stop's continue-nudge guard, the receipts the
//! phone reads back, and the 24 h prune. The helper's side (queueing, cancelling, resuming an idle `agy`)
//! arrives with the helper; the file formats and the receipt letters live in `session::marker`.
//!
//! RACE-SAFETY: every message is its own file, so writers never read-modify-write a shared queue. Taking
//! and cancelling both start with an atomic rename of the message file: exactly one of them wins.
//!
//! RECEIPTS: `<conv>.<mid>.agy-reply` holds one letter, q queued · w waking · d delivered · r resumed ·
//! c cancelled · x refused. Forward-only. The newest [`RECEIPTS_MAX`] ride in the session blob as an
//! append-last `replies` map; the phone re-sends a message until it sees a receipt for it.

use std::path::Path;

use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::json::{LenientNumber, LenientStr, from_object_text};
use crate::base::jsstr::js_to_number;
use crate::session::ConversationId;
use crate::session::marker::{
    AGY_INBOX_SUFFIX, AGY_NUDGE_SUFFIX, AGY_RECEIPT_SUFFIX, AGY_RESUME_SUFFIX, MessageId, Receipt,
    read_receipt, reply_text, write_receipt,
};

/// Receipts kept per conversation (and carried in its blob).
pub const RECEIPTS_MAX: usize = 16;
/// The phone stops re-sending a message after this long; a receipt is never evicted sooner (a re-send of
/// an evicted mid would be queued, and delivered, a second time).
pub const PHONE_GIVE_UP_MS: f64 = 3_600_000.0;
/// A message nobody consumed in a day (the conversation was abandoned) is dropped.
pub const INBOX_MAX_AGE_MS: f64 = 86_400_000.0;
/// Within this long of a Stop's continue, another Stop does NOT continue again (no endless loop if the
/// `PreInvocation` that should consume the inbox keeps failing).
pub const NUDGE_WINDOW_MS: f64 = 60_000.0;

/// A message file is small (`{"mid","text","ts"}`, text ≤ 4,000 units).
const MESSAGE_READ_LIMIT: usize = 64 * 1024;

/// One taken message.
#[derive(Debug, Clone, PartialEq)]
pub struct TakenReply {
    pub mid: MessageId,
    pub text: String,
    pub ts: f64,
}

fn reply_file(
    dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
    suffix: &str,
) -> std::path::PathBuf {
    dir.join(format!("{}.{}{suffix}", conv.as_str(), mid.as_str()))
}

/// The mids of `conv`'s files with `suffix` (names that do not parse exactly are not ours), in directory
/// order.
fn mids_of(dir: &Path, conv: &ConversationId, suffix: &str) -> Vec<MessageId> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let prefix = format!("{}.", conv.as_str());
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let mid = name.to_str()?.strip_prefix(&prefix)?.strip_suffix(suffix)?;
            MessageId::parse(mid)
        })
        .collect()
}

/// Is anything queued for `conv`?
pub fn has_queued_replies(dir: &Path, conv: &ConversationId) -> bool {
    !mids_of(dir, conv, AGY_INBOX_SUFFIX).is_empty()
}

/// ICU-style ordering of two message ids (`localeCompare`, used only to break a timestamp tie): `_` before
/// `-`, digits before letters, letters case-insensitively, then lowercase before uppercase. ponytail: the
/// mid alphabet is `[A-Za-z0-9_-]`, which this covers exactly; nothing else ever reaches it.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    fn primary(c: u8) -> (u8, u8) {
        match c {
            b'_' => (0, 0),
            b'-' => (1, 0),
            b'0'..=b'9' => (2, c),
            b'a'..=b'z' => (3, c),
            b'A'..=b'Z' => (3, c.to_ascii_lowercase()),
            _ => (4, c),
        }
    }
    let primary_keys = |s: &str| s.bytes().map(primary).collect::<Vec<_>>();
    primary_keys(a).cmp(&primary_keys(b)).then_with(|| {
        // Tertiary: at the first case difference, lowercase sorts first.
        let tertiary = |s: &str| {
            s.bytes()
                .map(|c| c.is_ascii_uppercase())
                .collect::<Vec<_>>()
        };
        tertiary(a).cmp(&tertiary(b))
    })
}

/// Take every queued message of `conv` (rename-claimed as `<file>.<pid>.take`, so a racing take or cancel
/// never gets the same one), oldest first. Their `d` receipts are the caller's to write, only AFTER the
/// message was handed over; an unreadable message is refused (`x`) here.
pub fn take_replies(dir: &Path, conv: &ConversationId) -> Vec<TakenReply> {
    #[derive(serde::Deserialize)]
    struct Message<'a> {
        #[serde(borrow, default)]
        text: LenientStr<'a>,
        #[serde(default)]
        ts: LenientNumber,
    }
    let mut out = Vec::new();
    for mid in mids_of(dir, conv, AGY_INBOX_SUFFIX) {
        let path = reply_file(dir, conv, &mid, AGY_INBOX_SUFFIX);
        let mut claimed = path.clone().into_os_string();
        claimed.push(format!(".{}.take", std::process::id()));
        let claimed = std::path::PathBuf::from(claimed);
        if std::fs::rename(&path, &claimed).is_err() {
            continue; // cancelled or taken by someone else
        }
        let parsed = fsx::read_limited(&claimed, MESSAGE_READ_LIMIT)
            .ok()
            .and_then(|text| {
                let mut scratch = None;
                let m = from_object_text::<Message<'_>>(&text, &mut scratch)?;
                let body = reply_text(m.text.get()?)?.to_owned();
                Some((body, m.ts.0.unwrap_or(0.0)))
            });
        match parsed {
            Some((text, ts)) => out.push(TakenReply { mid, text, ts }),
            // Unreadable: dropped, and the phone told. A failed receipt write leaves the phone re-sending.
            None => drop(write_receipt(dir, conv, &mid, Receipt::Refused)),
        }
        fsx::remove_if_present(&claimed);
    }
    out.sort_by(|a, b| {
        a.ts.partial_cmp(&b.ts)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| locale_compare(a.mid.as_str(), b.mid.as_str()))
    });
    out
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let d = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(d.as_secs_f64() * 1000.0)
}

/// A canonical array index (`Object.keys` lists those first, in numeric order).
fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// A conversation's receipts as `(mid, receipt)` in the order the blob's `replies` object lists them:
/// oldest first by mtime, except that all-digit mids (JavaScript integer-like keys) come first in numeric
/// order. Beyond the newest [`RECEIPTS_MAX`], a receipt is deleted only once it is final (not q/w) AND older
/// than the phone's give-up window.
pub fn read_receipts(
    dir: &Path,
    conv: &ConversationId,
    now: UnixMillis,
) -> Vec<(MessageId, Receipt)> {
    let mut rows: Vec<(MessageId, f64)> = mids_of(dir, conv, AGY_RECEIPT_SUFFIX)
        .into_iter()
        .filter_map(|mid| {
            let at = mtime_ms(&reply_file(dir, conv, &mid, AGY_RECEIPT_SUFFIX))?;
            Some((mid, at))
        })
        .collect();
    rows.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now_f = now.0 as f64;
    let evict = rows.len().saturating_sub(RECEIPTS_MAX);
    let mut evicted: Vec<bool> = vec![false; rows.len()];
    for (slot, (mid, at)) in evicted.iter_mut().zip(rows.iter()).take(evict) {
        let state = read_receipt(dir, conv, mid);
        if state.is_some_and(|s| !matches!(s, Receipt::Queued | Receipt::Waking))
            && now_f - at > PHONE_GIVE_UP_MS
        {
            fsx::remove_if_present(&reply_file(dir, conv, mid, AGY_RECEIPT_SUFFIX));
            *slot = true;
        }
    }
    let mut kept: Vec<(MessageId, Receipt)> = rows
        .into_iter()
        .zip(evicted)
        .filter(|(_, gone)| !gone)
        .filter_map(|((mid, _), _)| read_receipt(dir, conv, &mid).map(|s| (mid, s)))
        .collect();
    // JavaScript object key order: integer-like keys first (ascending), the rest in insertion order.
    kept.sort_by_key(|(mid, _)| array_index(mid.as_str()).map_or((1, 0), |n| (0, n)));
    kept
}

/// `<conv>.agy-nudge`: did a Stop of this conversation ask the agent to continue within the window?
pub fn nudged_recently(dir: &Path, conv: &ConversationId, now: UnixMillis) -> bool {
    let Ok(text) = fsx::read_limited(
        &dir.join(format!("{}{AGY_NUDGE_SUFFIX}", conv.as_str())),
        64,
    ) else {
        return false;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now_f = now.0 as f64;
    now_f - js_to_number(&text) < NUDGE_WINDOW_MS
}

pub fn clear_nudge(dir: &Path, conv: &ConversationId) {
    fsx::remove_if_present(&dir.join(format!("{}{AGY_NUDGE_SUFFIX}", conv.as_str())));
}

/// The resumed run is alive (its first `PreInvocation` fired): its `w` messages go `r`. True if any did.
pub fn confirm_resume(dir: &Path, conv: &ConversationId) -> bool {
    let mut moved = false;
    for mid in mids_of(dir, conv, AGY_RECEIPT_SUFFIX) {
        if read_receipt(dir, conv, &mid) == Some(Receipt::Waking) {
            // A failed write leaves the `w`: the next PreInvocation tries again.
            moved |= write_receipt(dir, conv, &mid, Receipt::Resumed).is_ok();
        }
    }
    moved
}

/// `/\.agy-inbox\.\d+\.(take|cancel)$/`: a claim a killed process left behind.
fn is_stale_claim(name: &str) -> bool {
    let Some(rest) = name
        .strip_suffix(".take")
        .or_else(|| name.strip_suffix(".cancel"))
    else {
        return false;
    };
    let Some((head, pid)) = rest.rsplit_once('.') else {
        return false;
    };
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && head.ends_with(AGY_INBOX_SUFFIX)
}

/// Drop messages, receipts, nudge and resume marks, and leftover claims older than a day, any
/// conversation, so an abandoned one cannot keep every `PreInvocation` on the wrapper's synchronous path.
/// File mtimes against the real clock.
pub fn prune_stale_replies(dir: &Path, now_ms: f64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let ours = [
            AGY_INBOX_SUFFIX,
            AGY_RECEIPT_SUFFIX,
            AGY_NUDGE_SUFFIX,
            AGY_RESUME_SUFFIX,
        ]
        .iter()
        .any(|s| name.ends_with(s))
            || is_stale_claim(name);
        if ours && mtime_ms(&entry.path()).is_some_and(|m| now_ms - m > INBOX_MAX_AGE_MS) {
            fsx::remove_if_present(&entry.path());
        }
    }
}

/// The real clock in epoch ms (the prune compares file mtimes, never the injectable clock).
pub fn real_now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::marker::{QueuedReply, enqueue_reply, write_nudge};

    fn conv() -> ConversationId {
        ConversationId::parse("c0ffee").unwrap()
    }

    #[test]
    fn take_is_one_use_ordered_and_refuses_garbage() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyinbox");
        let d = dir.path();
        for (mid, ts) in [("mid_BBBBBB", 5), ("mid_aaaaaa", 5), ("mid_cccccc", 1)] {
            let m = MessageId::parse(mid).unwrap();
            enqueue_reply(
                d,
                &conv(),
                &m,
                &QueuedReply {
                    mid,
                    text: "hi",
                    ts,
                },
            )
            .unwrap();
        }
        let bad = MessageId::parse("mid_badbad").unwrap();
        std::fs::write(
            reply_file(d, &conv(), &bad, AGY_INBOX_SUFFIX),
            "{\"text\":\"tab\\there\"}",
        )
        .unwrap();
        assert!(has_queued_replies(d, &conv()));
        let taken: Vec<String> = take_replies(d, &conv())
            .iter()
            .map(|r| r.mid.as_str().to_owned())
            .collect();
        assert_eq!(taken, ["mid_cccccc", "mid_aaaaaa", "mid_BBBBBB"]);
        assert_eq!(read_receipt(d, &conv(), &bad), Some(Receipt::Refused));
        assert!(!has_queued_replies(d, &conv()));
        assert_eq!(take_replies(d, &conv()), Vec::new());
        assert!(
            !std::fs::read_dir(d)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains(".take"))
        );
    }

    #[test]
    fn receipts_order_like_a_js_object_and_resume_confirms() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyreceipts");
        let d = dir.path();
        for (mid, r) in [
            ("mid_zzzzzz", Receipt::Delivered),
            ("12345678", Receipt::Waking),
            ("00000001", Receipt::Queued),
        ] {
            write_receipt(d, &conv(), &MessageId::parse(mid).unwrap(), r).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let order: Vec<String> = read_receipts(d, &conv(), UnixMillis(0))
            .iter()
            .map(|(m, _)| m.as_str().to_owned())
            .collect();
        assert_eq!(
            order,
            ["12345678", "mid_zzzzzz", "00000001"],
            "an integer-like key first; 00000001 is not one"
        );
        assert!(confirm_resume(d, &conv()));
        assert_eq!(
            read_receipt(d, &conv(), &MessageId::parse("12345678").unwrap()),
            Some(Receipt::Resumed)
        );
        assert!(!confirm_resume(d, &conv()));
    }

    #[test]
    fn nudge_window_and_prune() {
        let dir = crate::base::fsx::testdir::TestDir::new("agynudge");
        let d = dir.path();
        write_nudge(d, &conv(), UnixMillis(1_000_000)).unwrap();
        assert!(nudged_recently(d, &conv(), UnixMillis(1_059_999)));
        assert!(!nudged_recently(d, &conv(), UnixMillis(1_060_000)));
        clear_nudge(d, &conv());
        assert!(!nudged_recently(d, &conv(), UnixMillis(1_000_001)));
        std::fs::write(d.join("x.mid_aaaaaa.agy-inbox.42.take"), "").unwrap();
        std::fs::write(d.join("keep.json"), "").unwrap();
        prune_stale_replies(d, real_now_ms() + INBOX_MAX_AGE_MS + 10_000.0);
        assert!(!d.join("x.mid_aaaaaa.agy-inbox.42.take").exists());
        assert!(d.join("keep.json").exists());
        assert!(is_stale_claim("a.b.agy-inbox.1.cancel") && !is_stale_claim("a.agy-inbox.x.take"));
    }
}
