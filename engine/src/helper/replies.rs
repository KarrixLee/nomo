//! Phone replies to Antigravity / OpenCode conversations from the helper's side: telling the phone about
//! new reply receipts (`cc-watchdog.ts` `publishReplyReceipts`) and the sweep's stranded-reply resume
//! (`sweep`'s call to `core/antigravity-inbox.ts` `sweepStrandedReplies`, `:3913-3926`). The inbox protocol
//! itself lives in `agents/antigravity/inbox.rs`.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::agents::antigravity::inbox::{self, ReplyDeps};
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonObject, parse_object, set_key, to_js_json};
use crate::crypto::SymmetricKey;
use crate::crypto::blob;
use crate::session::marker::{MessageId, hold_file_name, read_decision_hold_text};
use crate::session::record::Record;
use crate::session::{ConversationId, SessionId};

use super::envelope;
use super::nets::hold_prune::decision_hold_is_live;
use super::post;
use super::run::{Cycle, HelperEnv};

/// `decryptBlob` that must yield an object: the plaintext decoded as `TextDecoder` does, then parsed.
pub fn open_object(key: &SymmetricKey, sealed: &str) -> Option<JsonObject> {
    let plain = blob::open(key, sealed).ok()?;
    parse_object(&String::from_utf8_lossy(&plain))
}

/// `encryptBlob(key, object)`: the object's JSON text in its key order, sealed with a fresh IV.
pub fn seal_object(key: &SymmetricKey, object: &JsonObject) -> Option<String> {
    blob::seal(key, to_js_json(object).ok()?.as_bytes()).ok()
}

/// One `{event:"reply", …}` trace line of the stranded-reply net.
#[derive(Serialize)]
struct ReplyTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mids: Option<Vec<&'a str>>,
}

/// A phone reply stranded behind an `agy` that has since exited is resumed (`sweepStrandedReplies`), and a
/// resume whose agy died before its first step has its messages refused. When paired (`cx` given), the
/// new receipts are published at once: `w` (waking: no Cancel) or `x` must reach the phone now, not at the
/// resumed run's first hook.
pub async fn resume_stranded_replies(
    env: &HelperEnv,
    cx: Option<&mut Cycle<'_>>,
    dir: &Path,
    id: &SessionId,
    record: &Record,
) {
    let Some(conv) = ConversationId::parse(id.as_str()) else {
        return;
    };
    let stranded = inbox::sweep_stranded_replies(dir, &conv, record, ReplyDeps::real());
    let line = |result, reason, mids| ReplyTrace {
        event: "reply",
        session_id: id.as_str(),
        agent: "antigravity",
        result,
        reason,
        mids,
    };
    if stranded.resumed {
        env.trace(&line("resumed-stranded", None, None));
    }
    if !stranded.refused.is_empty() {
        let mids = stranded.refused.iter().map(MessageId::as_str).collect();
        env.trace(&line(
            "resume-died",
            Some("agy exited before its first step"),
            Some(mids),
        ));
    }
    if let Some(cx) = cx
        && (stranded.resumed || !stranded.refused.is_empty())
    {
        publish_reply_receipts(cx, id, dir).await;
    }
}

/// `publishReplyReceipts(config, sessionId, dir)`: reseal a session's stored blob with its current reply
/// receipts (the append-last `replies` key the phone's reply bubbles read), store it on the record (so
/// heartbeats and the LAN feed carry it too) and post it. Best-effort: the next hook frame carries the
/// receipts anyway. A hook that rewrote the record meanwhile wins: its frame already carries the receipts,
/// and this must not clobber it with an older blob. (Not a lock: the window left is the one write call;
/// the next hook frame repairs it.)
///
/// WHILE A PHONE APPROVAL IS HELD (NOM-96 field bug, session db13d6f8): both LAN feeds serve the `.hold`
/// marker's decisionPending card VERBATIM, not the record's blob, so receipts written only to the record
/// never reached the phone (bubble stuck on "Sending…"). The card itself is resealed with `replies` instead
/// (status stays decisionPending). And NOTHING is posted to the worker: the record's frame is a prio:0
/// `working` one, which the worker treats as "left the decision" and serves over the held card, i.e. it
/// would cost the purple hand. A worker-only phone sees the receipts at the hold's next frame.
pub async fn publish_reply_receipts(cx: &mut Cycle<'_>, id: &SessionId, dir: &Path) {
    let Some(conv) = ConversationId::parse(id.as_str()) else {
        return;
    };
    let config = cx.config;
    let now = cx.env.now();
    let record = Record::read(dir, id);
    let replies = Value::Object(inbox::replies_object(&inbox::read_receipts(
        dir, &conv, now,
    )));
    let held = decision_hold_is_live(dir, id, now);
    if held {
        reseal_held_card(dir, id, &config.e2e_key, &replies);
    }
    let Some(record) = record else { return };
    let Some(stored) = record.blob().filter(|b| !b.is_empty()) else {
        return;
    };
    let Some(mut plain) = open_object(&config.e2e_key, stored) else {
        return;
    };
    set_key(&mut plain, "replies", replies);
    let Some(sealed) = seal_object(&config.e2e_key, &plain) else {
        return;
    };
    let Some(latest) = Record::read(dir, id) else {
        return;
    };
    if latest.field("ts") != record.field("ts") || latest.field("blob") != record.field("blob") {
        return;
    }
    let mut next = record;
    next.set_value("blob", sealed.into());
    if next.write(dir, id).is_err() || held {
        return;
    }
    if let Some(frame) =
        envelope::heartbeat(id, &next, cx.env.now(), Some(&config.pairing_id), false)
    {
        post::post_event(cx, frame, post::POST_TIMEOUT).await;
    }
}

/// The held card resealed with `replies`. The holder may have released (or re-stamped) the marker
/// meanwhile: never resurrect or clobber it (written only when `blob`, `at` and `pid` are unchanged).
/// Best-effort: the hold's next frame carries the receipts.
fn reseal_held_card(dir: &Path, id: &SessionId, key: &SymmetricKey, replies: &Value) {
    let Some(first) = read_decision_hold_text(dir, id).and_then(|t| parse_object(&t)) else {
        return;
    };
    let Some(mut card) = first
        .get("blob")
        .and_then(Value::as_str)
        .and_then(|b| open_object(key, b))
    else {
        return;
    };
    // Cloned on purpose: the same receipts go into two blobs (this card and the record's).
    set_key(&mut card, "replies", replies.clone());
    let Some(sealed) = seal_object(key, &card) else {
        return;
    };
    let Some(mut latest) = read_decision_hold_text(dir, id).and_then(|t| parse_object(&t)) else {
        return;
    };
    if ["blob", "at", "pid"]
        .iter()
        .any(|k| latest.get(*k) != first.get(*k))
    {
        return;
    }
    set_key(&mut latest, "blob", sealed.into());
    if let Ok(text) = to_js_json(&latest) {
        // A failed write leaves the old card: the hold's next frame carries the receipts.
        drop(fsx::atomic_write(
            &dir.join(hold_file_name(id)),
            text.as_bytes(),
            Some(MODE_OWNER_ONLY),
        ));
    }
}
