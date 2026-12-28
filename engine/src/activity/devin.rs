//! Devin CLI's SQLite store (`core/activity-devin.ts`). Only ids, times, model ids and token counts are
//! selected (`json_extract` in SQL), never message text.
//!
//! - Tokens: assistant rows, `chat_message.$.metadata.metrics` (NOT the `metadata` column). Devin's
//!   `input_tokens` already excludes cache reads, so i/cr/cw/o map 1:1; there is no reasoning split.
//! - Devin stores retries, replays and compaction copies as sibling rows with the same `request_id` and
//!   identical metrics + original timestamps, so an assistant event is `dv:<request_id>`. User prompts are
//!   copied the same way (same `message_id`), so a turn is `dv:u:<message_id>`. Rows are read oldest
//!   first (`row_id`) and only the first copy is emitted, so each run picks the same copy: idempotent.
//! - Model: `$.metadata.generation_model`, else `sessions.model` unless it is the "adaptive" routing mode.
//! - Time: assistant = `$.metadata.started_generation_at` (ISO), else `$.metadata.created_at`; a turn
//!   = `message_nodes.created_at`. Unix times in this db are SECONDS. Hidden sessions are skipped.
//! - `transcripts/*.json` are ignored: they cover only some sessions and their `prompt_tokens` include cache.

use std::borrow::Cow;
use std::collections::HashSet;

use super::scan::Scan;
use super::sqlite::{ScanDb, SqlValue};
use super::state::{Hash9, h12};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::agents::title::parse_iso_ms;

const SQL: &str = "select n.row_id, n.session_id, n.created_at, s.model as sm,
  json_extract(n.chat_message, '$.role') as role, json_extract(n.chat_message, '$.message_id') as mid, json_extract(n.chat_message, '$.metadata.is_user_input') as inp,
  json_extract(n.chat_message, '$.metadata.request_id') as req, json_extract(n.chat_message, '$.metadata.generation_model') as gm,
  json_extract(n.chat_message, '$.metadata.started_generation_at') as sg, json_extract(n.chat_message, '$.metadata.created_at') as ca,
  json_extract(n.chat_message, '$.metadata.metrics.input_tokens') as i, json_extract(n.chat_message, '$.metadata.metrics.output_tokens') as o,
  json_extract(n.chat_message, '$.metadata.metrics.cache_read_tokens') as cr, json_extract(n.chat_message, '$.metadata.metrics.cache_creation_tokens') as cw
from message_nodes n join sessions s on s.id = n.session_id
where s.hidden = 0 and n.created_at >= ?
  and (case when json_valid(n.chat_message) then json_extract(n.chat_message, '$.role') end) in ('user', 'assistant')
order by n.row_id";

/// `Date.parse(x ?? "")`: D52, only a string in the ECMAScript format is a time.
fn iso(v: &SqlValue) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact range"
    )]
    let ms = v
        .as_str()
        .and_then(parse_iso_ms)
        .map_or(f64::NAN, |ms| ms as f64);
    ms
}

/// `readDevin`: turns and per-request token events since `since_ms` (bounded by the row's insert time in
/// SECONDS: a replayed copy is newer, never older). A missing or locked db, or a changed schema, emits
/// nothing.
pub fn read_devin(db_path: &str, scan: &mut Scan<'_>, since_ms: f64) {
    let Some(db) = ScanDb::open(db_path) else {
        return;
    };
    // The first copy of each id wins; the set holds the ids' 9-byte hashes, not the strings.
    let mut seen: HashSet<Hash9> = HashSet::new();
    let _ = db.rows(SQL, (since_ms / 1000.0).floor(), &mut |row| {
        if let Some(ev) = row_event(row, &mut seen) {
            scan.sink(&ev);
        }
    });
}

/// One row of the query as an event (the first copy of each id wins; `seen` holds the ids' hashes).
/// `None` for a row that counts nothing or repeats an id.
pub fn row_event<'r, S: std::hash::BuildHasher>(
    row: &'r [SqlValue],
    seen: &mut HashSet<Hash9, S>,
) -> Option<Event<'r>> {
    let [
        row_id,
        session,
        created_at,
        sm,
        role,
        mid,
        inp,
        req,
        gm,
        sg,
        ca,
        i,
        o,
        cr,
        cw,
    ] = row
    else {
        return None;
    };
    let session_id = session.template();
    if role.as_str() == Some("user") {
        if inp.as_num() != Some(1.0) {
            return None;
        }
        let id = if mid.is_nullish() {
            format!("dv:u:{session_id}:{}", row_id.template())
        } else {
            format!("dv:u:{}", mid.template())
        };
        if !seen.insert(h12(&id)) {
            return None;
        }
        return Some(Event {
            ts: created_at.to_number() * 1000.0,
            timing: Timing::Own,
            agent: Agent::Devin,
            session_id,
            kind: Kind::Turn,
            id,
            model: None,
            tokens: None,
        });
    }
    let req = req.as_str().filter(|r| !r.is_empty())?;
    if i.is_nullish() && o.is_nullish() {
        return None; // pending: no metrics yet
    }
    let id = format!("dv:{req}");
    let hash = h12(&id);
    if seen.contains(&hash) {
        return None;
    }
    // `Date.parse(sg) || Date.parse(ca)`: NaN and 0 both fall through.
    let first = iso(sg);
    let ts = if first.is_nan() || first == 0.0 {
        iso(ca)
    } else {
        first
    };
    if !ts.is_finite() {
        return None;
    }
    seen.insert(hash);
    let model = gm
        .as_str()
        .filter(|m| !m.is_empty())
        .or_else(|| sm.as_str().filter(|m| !m.is_empty() && *m != "adaptive"));
    Some(Event {
        ts,
        timing: Timing::Own,
        agent: Agent::Devin,
        session_id,
        kind: Kind::Assistant,
        model: model.map(|m| Cow::Owned(m.to_owned())),
        tokens: Some(Tokens {
            i: i.num(),
            o: o.num(),
            cw: cw.num(),
            cr: cr.num(),
            r: 0.0,
        }),
        id,
    })
}
