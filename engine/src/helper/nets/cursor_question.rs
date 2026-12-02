//! The Cursor question tick (NOM-292): while Cursor's Questions panel is open, the session wears the yellow
//! hand ("Answer on your computer"); when it is answered or closed, the row goes back to working. New in the
//! Rust engine. The reading is `agents/cursor_question.rs`; this file only raises and clears.
//!
//! WHO ELSE WRITES THE ROW, and why this never fights them:
//!   - Cursor's hooks rebuild the record whole on every event, which drops this tick's `cursorQuestion`
//!     marker: the tick then clears nothing (the hook already said what is true), and raises again only
//!     if the question is still open.
//!   - A phone approval (NOM-289, purple) is the only state the phone can act on: while ANY `.hold`
//!     marker exists for the session the tick neither raises nor clears. A `prio:1` frame landing during a
//!     hold would replace its card (the debug-session-state "yellow where purple expected" clobber).
//!   - A frame of the session waiting in the outbox carries a newer state: the tick waits for it.
//!
//! DELIVERY: the record is written first (the LAN frames read it), owing the relay an update
//! (`updatePending`); the POST then settles that debt. A failed POST is retried by the sweep's
//! undelivered-update net under the shared back-off, never by this 300 ms tick.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::agents::cursor_question::{ASKING_DETAIL, QuestionWatch, Unavailable, cursor_version};
use crate::base::paths::process_env;
use crate::session::SessionId;
use crate::session::marker::read_decision_hold_text;
use crate::session::record::{FieldValue, Record};

use super::courier_owns_now;
use super::idle_reap::now_seconds;
use super::snapshot::{is_done_state, read_record_at, record_moved_since, write_record_at};
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// How often the tick runs while a Cursor session is live (Cursor saves the question ~0.23 s after it
/// appears). Not scaled by `NOMO_TIME_SCALE`: the point is the phone's latency, in real time.
pub const TICK: Duration = Duration::from_millis(300);

/// The record key that says "this needsAttention is the question tick's own".
const MARKER: &str = "cursorQuestion";

/// The same "drift"/"unavailable" reason is traced at most once per this long.
const TRACE_EVERY: Duration = Duration::from_secs(600);

/// The tick's state, owned by [`crate::helper::run::HelperState`].
#[derive(Debug)]
pub struct CursorQuestions {
    watch: QuestionWatch,
    /// The last sweep kept a Cursor session: only then does the tick run.
    pub live: bool,
    /// The last drift/unavailable line: a new reason is written at once, the same one every 10 min.
    traced: Option<(Unavailable, Instant)>,
    /// The one-time `result:"ok"` line (a real question parsed) was written by this process.
    ok_traced: bool,
}

impl CursorQuestions {
    pub fn new() -> Self {
        Self {
            watch: QuestionWatch::new(crate::activity::sqlite::cursor_state_db(&process_env)),
            live: false,
            traced: None,
            ok_traced: false,
        }
    }
}

impl Default for CursorQuestions {
    fn default() -> Self {
        Self::new()
    }
}

/// `{"event":"cursor-questions","result":…}`: `ok` once per process (a real question parsed), `drift` /
/// `unavailable` rate-limited (with `why`), `raised` / `cleared` per flip. `ok` and `drift` name Cursor's
/// version, so the daily trace check reads ok/drift per Cursor version.
#[derive(Debug, Default, Serialize)]
struct Trace<'a> {
    event: &'static str,
    result: &'static str,
    #[serde(rename = "cursorVersion", skip_serializing_if = "Option::is_none")]
    cursor_version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered: Option<bool>,
}

const EVENT: &str = "cursor-questions";

/// One tick: read which live Cursor chats have an open question, then raise or clear each row.
pub async fn tick(cx: &mut Cycle<'_>) {
    if !cx.state.cursor_questions.live {
        cx.state.cursor_questions.watch.idle();
        return;
    }
    let dir = cx.env.paths.sessions_dir();
    let rows: Vec<(SessionId, std::rc::Rc<Record>)> = cx
        .state
        .records
        .read_all(&dir)
        .into_iter()
        .filter(|(_, r)| {
            r.agent_literal() == Some("cursor") && !is_done_state(r) && !r.provisional()
        })
        .filter_map(|(name, r)| SessionId::parse(&name).map(|id| (id, r)))
        .collect();
    let live: Vec<SessionId> = rows.iter().map(|(id, _)| id.clone()).collect();
    let open = match cx.state.cursor_questions.watch.poll(&live) {
        Ok(reading) => {
            if reading.asked && !cx.state.cursor_questions.ok_traced {
                cx.state.cursor_questions.ok_traced = true;
                let version = cursor_version(&process_env);
                cx.env.trace(&Trace {
                    event: EVENT,
                    result: "ok",
                    cursor_version: Some(version.as_deref().unwrap_or("unknown")),
                    ..Trace::default()
                });
            }
            reading.open
        }
        // Cursor changed its storage: no hand is raised, and one this tick raised comes down.
        Err(why @ Unavailable::Drift(_)) => {
            note_unavailable(cx, why);
            Vec::new()
        }
        Err(why) => {
            note_unavailable(cx, why);
            return; // nothing known (missing, locked): raise nothing, clear nothing
        }
    };
    for (id, record) in rows {
        let asking = open.contains(&id);
        let raise = asking && record.last_event() != Some("needsAttention");
        let clear = !asking && record.flag(MARKER) && record.last_event() == Some("needsAttention");
        if !(raise || clear)
            || read_decision_hold_text(&dir, &id).is_some()
            || courier_owns_now(cx, &id)
        {
            continue;
        }
        let path = dir.join(format!("{}.json", id.as_str()));
        flip(cx, &path, &id, &record, raise).await;
    }
}

fn note_unavailable(cx: &mut Cycle<'_>, why: Unavailable) {
    let q = &mut cx.state.cursor_questions;
    if q.traced
        .is_some_and(|(last, at)| last == why && at.elapsed() < TRACE_EVERY)
    {
        return;
    }
    q.traced = Some((why, Instant::now()));
    let drift = matches!(why, Unavailable::Drift(_));
    let version = drift.then(|| cursor_version(&process_env));
    cx.env.trace(&Trace {
        event: EVENT,
        result: if drift { "drift" } else { "unavailable" },
        cursor_version: version.as_ref().map(|v| v.as_deref().unwrap_or("unknown")),
        why: Some(why.as_str()),
        ..Trace::default()
    });
}

/// Raise (`asking`) or clear one row: the record first, owing the relay, then the POST.
async fn flip(cx: &mut Cycle<'_>, path: &Path, id: &SessionId, snapshot: &Record, asking: bool) {
    let now = cx.env.now();
    let agent = envelope::record_agent(snapshot);
    let envelope = if asking {
        envelope::needs_attention(
            id,
            snapshot,
            agent,
            now,
            &cx.config.e2e_key,
            Some(now_seconds(now)),
            Some(ASKING_DETAIL),
            false,
            None,
            None,
            false,
        )
    } else {
        envelope::working(id, snapshot, agent, now, &cx.config.e2e_key, None, false)
    };
    let Some(envelope) = envelope else {
        return;
    };
    let Some(blob) = envelope.get("blob").and_then(Value::as_str) else {
        return;
    };
    // Never over a newer write: a hook that rewrote the record since the read owns it.
    let Some(mut next) = read_record_at(path).filter(|fresh| !record_moved_since(snapshot, fresh))
    else {
        return;
    };
    next.patch(&[
        ("ts", FieldValue::Int(now.0)),
        (
            "lastEvent",
            FieldValue::Text(if asking { "needsAttention" } else { "working" }),
        ),
        ("op", FieldValue::Text("update")),
        ("prio", FieldValue::Int(i64::from(asking))),
        ("sentDone", FieldValue::Bool(false)),
        ("blob", FieldValue::Text(blob)),
        ("pairingId", FieldValue::Text(cx.config.pairing_id.as_str())),
        ("attentionKind", FieldValue::Absent),
        (
            MARKER,
            if asking {
                FieldValue::Bool(true)
            } else {
                FieldValue::Absent
            },
        ),
        ("updatePending", FieldValue::Bool(true)),
    ]);
    if write_record_at(path, &next).is_err() {
        return;
    }
    let outcome = post::post_event(cx, envelope, post::POST_TIMEOUT).await.0;
    if outcome == PostOutcome::Delivered
        && let Some(mut fresh) = read_record_at(path).filter(|f| !record_moved_since(&next, f))
    {
        fresh.patch(&[("updatePending", FieldValue::Absent)]);
        // Failed: the debt stays and the undelivered-update net re-sends the same state.
        let _ = write_record_at(path, &fresh);
    }
    cx.env.trace(&Trace {
        event: EVENT,
        result: if asking { "raised" } else { "cleared" },
        session_id: Some(id.as_str()),
        delivered: Some(outcome == PostOutcome::Delivered),
        ..Trace::default()
    });
}
