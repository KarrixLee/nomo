//! OpenCode's SQLite store (`readOpenCode` in `core/activity.ts`).
//!
//! OpenCode 2.4+ writes messages to `session_message` (role in the `type` column, model at `data.model.id`;
//! sessions in `session_v2`), older builds to `message` (`data.role`, `data.modelID`; sessions in
//! `session`). A db can hold both, with many messages in both under the same id: same `oc:` id, so they
//! count once. Each table is read on its own: a build may lack either one.
//!
//! FORKS: a forked session holds copies of its original's messages under new ids, with the times they had
//! (`projectFork` in `packages/core/src/session/projector.ts`, 2.4.1 to 2.6.7). The session itself is dated
//! when it was forked, and a session's own messages never come before it, so an older message is a copy and
//! is not counted. Copies counted before this rule stay in their rows.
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

/// Added to both queries: no message from before its session (a session row without a time hides nothing).
const NOT_COPIED: &str = " and (s.time_created is null or m.time_created >= s.time_created)";

/// `sql` without the copies in forked sessions, when `sessions` has the column that tells them.
fn without_copies<'q>(db: &ScanDb, sql: &'q str, sessions: &str) -> Cow<'q, str> {
    let mut dated = false;
    let column =
        format!("select 1 from pragma_table_info('{sessions}') where name = 'time_created'");
    let _ = db.rows(&column, f64::NAN, &mut |_| dated = true);
    if dated {
        Cow::Owned(format!("{sql}{NOT_COPIED}"))
    } else {
        Cow::Borrowed(sql)
    }
}

/// `readOpenCode`: turns (a user message in a top-level session) and completed assistant replies, since
/// `since_ms` (milliseconds, the column's unit).
pub fn read_opencode(db_path: &str, scan: &mut Scan<'_>, since_ms: f64) {
    let Some(db) = ScanDb::open(db_path) else {
        return;
    };
    let _ = db.rows(
        &without_copies(&db, LEGACY, "session"),
        since_ms,
        &mut |row| {
            if let [id, sid, time, data, parent] = row
                && let Some(ev) = message_event(id, sid, time, None, data, parent)
            {
                scan.sink(&ev);
            }
        },
    );
    let _ = db.rows(
        &without_copies(&db, V2, "session_v2"),
        since_ms,
        &mut |row| {
            if let [id, sid, time, ty, data, parent] = row
                && let Some(ev) = message_event(id, sid, time, Some(ty), data, parent)
            {
                scan.sink(&ev);
            }
        },
    );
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::activity::scan::Cursor;
    use crate::activity::state::{State, Zone};
    use crate::base::fsx::testdir::TestDir;

    fn counted(db: &str) -> (i64, i64, f64) {
        let mut state = State::empty(Zone::named("UTC").unwrap());
        let stop = AtomicBool::new(false);
        let mut checkpoint = |_: &State, _: &Cursor| {};
        read_opencode(db, &mut Scan::new(&mut state, &stop, &mut checkpoint), 0.0);
        let input = state.rows().flat_map(|r| &r.u).map(|(_, m)| m.i);
        let input: f64 = input.sum();
        let (s, t) = state.rows().fold((0, 0), |(s, t), r| (s + r.s, t + r.t));
        (s, t, input)
    }

    /// A fork's copied messages keep their times and get new ids: only what came after the fork counts.
    #[test]
    fn a_forked_session_counts_only_its_own_messages() {
        let dir = TestDir::new("opencode-fork");
        let path = dir.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        for (messages, sessions, extra) in [
            ("message", "session", ""),
            ("session_message", "session_v2", ", type text"),
        ] {
            let tables = format!(
                "create table {sessions} (id text, parent_id text, time_created integer);
                 create table {messages} (id text, session_id text, time_created integer, data text{extra});
                 insert into {sessions} values ('{sessions}-a', null, 1000), ('{sessions}-fork', null, 5000);"
            );
            conn.execute_batch(&tables).unwrap();
            for (id, session, at, input) in [
                ("1", "a", 1000, None),
                ("2", "a", 1001, Some(100)),
                ("f1", "fork", 1000, None),
                ("f2", "fork", 1001, Some(100)),
                ("3", "fork", 5000, None),
                ("4", "fork", 5001, Some(7)),
            ] {
                let role = if input.is_some() { "assistant" } else { "user" };
                let data = format!(
                    r#"{{"role":"{role}","time":{{"completed":1}},"tokens":{{"input":{}}}}}"#,
                    input.unwrap_or(0)
                );
                let ty = if extra.is_empty() {
                    String::new()
                } else {
                    format!(", '{role}'")
                };
                conn.execute_batch(&format!(
                    "insert into {messages} values ('{messages}-{id}', '{sessions}-{session}', {at}, '{data}'{ty});"
                ))
                .unwrap();
            }
        }
        assert_eq!(counted(path.to_str().unwrap()), (4, 4, 214.0));

        // A database without the session's time counts every message, as before.
        let old = dir.path().join("old.db");
        rusqlite::Connection::open(&old)
            .unwrap()
            .execute_batch(
                r#"create table session (id text, parent_id text);
                   create table message (id text, session_id text, time_created integer, data text);
                   insert into session values ('a', null);
                   insert into message values ('1', 'a', 1, '{"role":"user"}');"#,
            )
            .unwrap();
        assert_eq!(counted(old.to_str().unwrap()), (1, 1, 0.0));
    }
}
