//! OpenCode's SQLite store (`readOpenCode` in `core/activity.ts`).
//!
//! OpenCode 2.4+ writes messages to `session_message` (role in the `type` column, model at `data.model.id`;
//! sessions in `session_v2`), older builds to `message` (`data.role`, `data.modelID`; sessions in
//! `session`). A db can hold both, with many messages in both under the same id: same `oc:` id, so they
//! count once. Each table is read on its own: a build may lack either one.
// ponytail: OpenCode's pre-SQLite storage/message/*.json history is skipped (migrated into the db).

use std::borrow::Cow;

use serde::Deserialize;

use super::js::{JsObj, JsPrim, num};
use super::scan::Scan;
use super::sqlite::{ScanDb, SqlValue};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::base::json::{LenientNumber, LenientStr, from_json_text};

#[derive(Deserialize, Default)]
struct Data<'a> {
    #[serde(borrow, default)]
    role: LenientStr<'a>,
    #[serde(borrow, default, rename = "modelID")]
    model_id: LenientStr<'a>,
    #[serde(borrow, default)]
    model: JsObj<Model<'a>>,
    #[serde(borrow, default)]
    time: JsObj<Time<'a>>,
    #[serde(default)]
    tokens: JsObj<TokenCounts>,
}

#[derive(Deserialize, Default)]
struct Model<'a> {
    #[serde(borrow, default)]
    id: LenientStr<'a>,
}

#[derive(Deserialize, Default)]
struct Time<'a> {
    #[serde(borrow, default)]
    completed: JsPrim<'a>,
}

#[derive(Deserialize, Default)]
struct TokenCounts {
    #[serde(default)]
    input: LenientNumber,
    #[serde(default)]
    output: LenientNumber,
    #[serde(default)]
    reasoning: LenientNumber,
    #[serde(default)]
    cache: JsObj<Cache>,
}

#[derive(Deserialize, Default)]
struct Cache {
    #[serde(default)]
    read: LenientNumber,
    #[serde(default)]
    write: LenientNumber,
}

const LEGACY: &str = "select m.id, m.session_id, m.time_created, m.data, s.parent_id from message m left join session s on s.id = m.session_id where m.time_created >= ?";
const V2: &str = "select m.id, m.session_id, m.time_created, m.type, m.data, s.parent_id from session_message m left join session_v2 s on s.id = m.session_id where m.time_created >= ? and m.type in ('user', 'assistant')";

/// `readOpenCode`: turns (a user message in a top-level session) and completed assistant replies, since
/// `since_ms` (milliseconds, the column's unit).
pub fn read_opencode(db_path: &str, scan: &mut Scan<'_>, since_ms: f64) {
    let Some(db) = ScanDb::open(db_path) else {
        return;
    };
    let _ = db.rows(LEGACY, since_ms, &mut |row| {
        if let [id, sid, time, data, parent] = row
            && let Some(ev) = message_event(id, sid, time, None, data, parent)
        {
            scan.sink(&ev);
        }
    });
    let _ = db.rows(V2, since_ms, &mut |row| {
        if let [id, sid, time, ty, data, parent] = row
            && let Some(ev) = message_event(id, sid, time, Some(ty), data, parent)
        {
            scan.sink(&ev);
        }
    });
}

/// One message row of either table as an event (`v2_type` is the v2 table's `type` column); `None`
/// for a row that counts nothing. The `data` cell is OpenCode's JSON, parsed with `JSON.parse` rules.
pub fn message_event<'v>(
    id: &SqlValue,
    session: &'v SqlValue,
    time: &SqlValue,
    v2_type: Option<&SqlValue>,
    data: &SqlValue,
    parent: &'v SqlValue,
) -> Option<Event<'v>> {
    let text = data.template();
    let mut scratch = None;
    // `JSON.parse(r.data)`: a row whose data is not JSON is skipped; JSON that is no object has no fields.
    let o = from_json_text::<JsObj<Data<'_>>>(&text, &mut scratch)?;
    let o = o.get();
    let role = match v2_type {
        Some(ty) => ty.as_str(),
        None => o.and_then(|d| d.role.get()),
    };
    let session_id = if parent.is_nullish() {
        session.as_session()
    } else {
        parent.as_session()
    };
    let parent_truthy = parent.truthy();
    let ts = time.to_number();
    let oc_id = format!("oc:{}", id.template());
    if role == Some("user") && !parent_truthy {
        return Some(Event {
            ts,
            timing: Timing::Own,
            agent: Agent::Opencode,
            session_id,
            kind: Kind::Turn,
            id: oc_id,
            model: None,
            tokens: None,
        });
    }
    let d = o?;
    if role != Some("assistant")
        || !d.time.get().is_some_and(|t| t.completed.truthy())
        || !d.tokens.truthy
    {
        return None;
    }
    let k = d.tokens.get();
    let cache = k.and_then(|k| k.cache.get());
    let model = if v2_type.is_some() {
        d.model.get().and_then(|m| m.id.get())
    } else {
        d.model_id.get()
    };
    Some(Event {
        ts,
        timing: Timing::Own,
        agent: Agent::Opencode,
        session_id,
        kind: Kind::Assistant,
        id: oc_id,
        model: model.map(|m| Cow::Owned(m.to_owned())),
        tokens: Some(Tokens {
            i: k.map_or(0.0, |k| num(k.input)),
            o: k.map_or(0.0, |k| num(k.output)),
            cw: cache.map_or(0.0, |c| num(c.write)),
            cr: cache.map_or(0.0, |c| num(c.read)),
            r: k.map_or(0.0, |k| num(k.reasoning)),
        }),
    })
}
