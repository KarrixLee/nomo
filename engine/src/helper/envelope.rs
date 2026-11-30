//! The clear v2 envelopes the helper builds itself (`cc-watchdog.ts` `buildEndEnvelope`,
//! `buildHeartbeatEnvelope`, `startedAtField`, `attentionKindField`). Each is an insertion-ordered object:
//! the key order is the byte contract (facts part 6, "Envelope schema").

use serde_json::Value;

use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::base::json::{JsonObject, js_number_text};
use crate::session::SessionId;
use crate::session::record::Record;

fn head(id: &SessionId, op: Value, prio: Value, ts: UnixMillis) -> JsonObject {
    let mut obj = JsonObject::new();
    obj.insert("v".to_owned(), 2.into());
    obj.insert("sessionId".to_owned(), id.as_str().into());
    obj.insert("op".to_owned(), op);
    obj.insert("prio".to_owned(), prio);
    obj.insert("ts".to_owned(), ts.0.into());
    obj
}

/// `startedAtField`: the cached true start (`sessionStartedAt`, a finite number), verbatim.
pub fn started_at(record: &Record) -> Option<Value> {
    record
        .field("sessionStartedAt")
        .filter(|v| v.as_f64().is_some_and(f64::is_finite))
        .cloned()
}

/// `attentionKindField(record, held)`: only on a live `update`/prio:1 frame whose record carries the
/// `userInput` mark, and never while a remote-approval hold is live.
pub fn attention_kind(record: &Record, held: bool) -> Option<&'static str> {
    let op_update =
        record.field("op").is_none_or(Value::is_null) || record.text_field("op") == Some("update");
    (!held
        && op_update
        && record.number_field("prio") == Some(1.0)
        && record.text_field("attentionKind") == Some("userInput"))
    .then_some("userInput")
}

/// `buildEndEnvelope(id, now, record?, at?)`: a blob-less `op:end` (the relay's hard delete), with the
/// record's cached start when known and, for the idle-done retire, the frozen real-last-event `at`
/// (epoch SECONDS).
pub fn end(
    id: &SessionId,
    now: UnixMillis,
    record: Option<&Record>,
    at: Option<f64>,
) -> JsonObject {
    let mut obj = head(id, "end".into(), 0.into(), now);
    if let Some(started) = record.and_then(started_at) {
        obj.insert("startedAt".to_owned(), started);
    }
    if let Some(at) = at.filter(|a| a.is_finite()) {
        obj.insert("at".to_owned(), js_number(at));
    }
    obj
}

/// `buildHeartbeatEnvelope(id, record, now, currentPairingId, held)`: the record's stored blob VERBATIM
/// under its last op/prio (`op ?? "update"`, `prio ?? 0`). `None` without a blob, or when the record's
/// `pairingId` is not the current pairing's (KEY-ROTATION GUARD: an old-key blob the phone can never open).
pub fn heartbeat(
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
    current_pairing: Option<&PairingId>,
    held: bool,
) -> Option<JsonObject> {
    let blob = record.blob().filter(|b| !b.is_empty())?;
    if let Some(pairing) = current_pairing
        && record.pairing_id() != Some(pairing.as_str())
    {
        return None;
    }
    let op = nullish_or(record.field("op"), "update".into());
    let prio = nullish_or(record.field("prio"), 0.into());
    let mut obj = head(id, op, prio, now);
    obj.insert("blob".to_owned(), blob.into());
    if let Some(started) = started_at(record) {
        obj.insert("startedAt".to_owned(), started);
    }
    if let Some(kind) = attention_kind(record, held) {
        obj.insert("attentionKind".to_owned(), kind.into());
    }
    Some(obj)
}

/// `value ?? fallback`: `null` and absence take the fallback; anything else is kept verbatim.
fn nullish_or(value: Option<&Value>, fallback: Value) -> Value {
    value.filter(|v| !v.is_null()).cloned().unwrap_or(fallback)
}

/// A JavaScript number as JSON: integers without `.0`.
fn js_number(n: f64) -> Value {
    serde_json::from_str(&js_number_text(n)).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;

    fn id() -> SessionId {
        SessionId::parse("s1").unwrap()
    }

    #[test]
    fn end_and_heartbeat_key_order() {
        let rec = Record::parse(
            r#"{"op":"update","prio":1,"blob":"B","pairingId":"p","sessionStartedAt":5,"attentionKind":"userInput"}"#,
        )
        .unwrap();
        assert_eq!(
            to_js_json(&end(&id(), UnixMillis(9), Some(&rec), Some(3.0))).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"end","prio":0,"ts":9,"startedAt":5,"at":3}"#
        );
        assert_eq!(
            to_js_json(&end(&id(), UnixMillis(9), None, None)).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"end","prio":0,"ts":9}"#
        );
        let hb = heartbeat(&id(), &rec, UnixMillis(9), None, false).unwrap();
        assert_eq!(
            to_js_json(&hb).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"update","prio":1,"ts":9,"blob":"B","startedAt":5,"attentionKind":"userInput"}"#
        );
        let held = heartbeat(&id(), &rec, UnixMillis(9), None, true).unwrap();
        assert!(!held.contains_key("attentionKind"));
        let other = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert!(heartbeat(&id(), &rec, UnixMillis(9), Some(&other), false).is_none());
    }
}
