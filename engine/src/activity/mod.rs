//! Token and activity scanner: the daily per-agent counts behind the phone's heatmap and history
//! (`core/activity.ts`, `core/activity-devin.ts`, `core/activity-antigravity.ts`).
//!
//! # API
//!
//! - [`upload::run_cycle`] is one whole cycle, what the helper's hourly loop and `reset` run: load
//!   `activity-days.json` + `activity-cursor.json`, [`scan::scan_all`], [`state::State::freeze`], upload
//!   when due, save (days first, then the cursor). It is synchronous and does blocking file and SQLite
//!   I/O, so the helper runs it on `spawn_blocking`; the one network call goes through the `send` closure
//!   the caller passes (the helper's warm client, `reset`'s blocking one, a fake in tests).
//! - [`scan::scan_all`]`(&mut State, &mut Cursor, &Roots, now, checkpoint)` is the scan alone: it folds
//!   every new event into the state and moves the cursor. [`state::State::build_payload`] is the upload
//!   payload. Both are what the real-data differential and the memory measurement drive.
//! - [`upload::LoopState`] is the hourly kick / one-minute re-pair tick of `startActivityLoop`, as pure
//!   decisions; the helper owns the timers (M6).
//!
//! # Memory (NOM-224)
//!
//! The TypeScript helper peaked at 80–95 MB during this scan (steady ~25 MB): `parseState` turned the
//! 2 MB `activity-days.json` into JavaScript Sets of strings every cycle, and every candidate transcript
//! line was parsed into a full object tree. Here a dedupe hash is 9 bytes in an ordered set (never a
//! string), a frozen row is a few numbers, the state file is deserialized straight into those types
//! (no JSON tree), and a line is read into a borrowed struct of the few fields it needs after a substring
//! pre-filter has dropped every line that cannot count. Lines are streamed from disk (a `.jsonl.zst`
//! included), never a whole file in memory.
//!
//! PRIVACY: an event carries a timestamp, a session id, a kind, a model id and token counts, never prompt
//! or reply text (a user line's text is looked at only to tell a real prompt from a tool echo). What
//! leaves the computer: per day and agent session/turn counts, a 5-minute activity bitmap, per-model token
//! sums and the same sums per quarter hour, sealed with the pairing's key.

use std::borrow::Cow;

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod devin;
pub mod js;
pub mod muse;
pub mod opencode;
pub mod scan;
pub mod sqlite;
pub mod state;
pub mod upload;

/// The agents whose history is counted (the `a` of a day row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Agent {
    Claude,
    Codex,
    Opencode,
    Devin,
    Antigravity,
    Muse,
}

impl Agent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Opencode => "opencode",
            Agent::Devin => "devin",
            Agent::Antigravity => "antigravity",
            Agent::Muse => "muse",
        }
    }
}

/// A turn (a prompt the person typed) or an assistant reply carrying tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Turn,
    Assistant,
}

/// One event's tokens. `i` uncached input, `cr` cache read, `cw` cache write, `o` output EXCLUDING
/// reasoning, `r` reasoning (0 = none, omitted from the files); `o + r` is every output token for every
/// agent. JavaScript numbers, so sums stay exact the way TypeScript's do.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    pub i: f64,
    pub o: f64,
    pub cw: f64,
    pub cr: f64,
    pub r: f64,
}

/// Where an event's `ts` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    /// The event's own time.
    Own,
    /// Only the start of the thread or conversation it belongs to: good enough for its day, never for its
    /// quarter hour ([`state`], `q`).
    Guessed,
}

/// One event a reader found. `id` is stable across reads (the dedupe identity, hashed on the way in).
#[derive(Debug, Clone, PartialEq)]
pub struct Event<'a> {
    /// Epoch milliseconds.
    pub ts: f64,
    pub timing: Timing,
    pub agent: Agent,
    /// Empty when the event belongs to no counted session (a Codex subagent without a parent).
    pub session_id: Cow<'a, str>,
    pub kind: Kind,
    pub id: String,
    pub model: Option<Cow<'a, str>>,
    pub tokens: Option<Tokens>,
}

/// Where every reader starts (`Roots` / `defaultRoots`).
#[derive(Debug, Clone, Default)]
pub struct Roots {
    /// Every Claude Code `projects` dir that exists.
    pub claude: Vec<String>,
    /// `CODEX_HOME`.
    pub codex: String,
    /// OpenCode's `opencode.db`.
    pub opencode: Option<String>,
    /// Devin's `sessions.db`.
    pub devin: Option<String>,
    /// `~/.gemini`.
    pub antigravity: Option<String>,
    /// Muse Code's `sessions` folder.
    pub muse: Option<String>,
}

impl Roots {
    /// `defaultRoots`: the real places, from the environment. Home is `$HOME`, on Windows `%USERPROFILE%`
    /// ([`crate::base::paths::home_text`]).
    ///
    /// Windows (NOM-330): only the places checked on a real Windows PC are read; an agent whose Windows
    /// location is unverified (OpenCode, Devin, Muse Code) is skipped, never guessed at from its Unix layout.
    pub fn from_env(env: &impl crate::base::paths::EnvLookup) -> Self {
        let home = crate::base::paths::home_text(env);
        let data = crate::base::paths::data_home(env);
        let unix = cfg!(unix);
        Roots {
            claude: claude::claude_roots(env),
            codex: crate::base::paths::codex_home(env),
            opencode: unix.then(|| format!("{data}/opencode/opencode.db")),
            devin: unix.then(|| format!("{data}/devin/cli/sessions.db")),
            antigravity: Some(format!("{home}/.gemini")),
            muse: unix.then(|| format!("{data}/muse/sessions")),
        }
    }
}

#[cfg(test)]
mod vectors {
    //! The golden vectors generated from the TypeScript scanner (`spec/vectors/ledger-activity-*.json`).
    use super::antigravity::{Value as Pb, ag_model, decode};
    use super::claude::parse_claude_line;
    use super::codex::{CodexFileState, parse_codex_line};
    use super::state::{State, Zone};
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::{Value, json};

    fn event_json(ev: &Event<'_>) -> Value {
        let mut o = json!({
            "ts": ev.ts, "agent": ev.agent.as_str(), "sessionId": ev.session_id,
            "kind": if ev.kind == Kind::Turn { "turn" } else { "assistant" }, "id": ev.id,
        });
        if let Some(m) = &ev.model {
            o["model"] = json!(m);
        }
        if let Some(t) = &ev.tokens {
            let mut tk = json!({"i": t.i, "o": t.o, "cw": t.cw, "cr": t.cr});
            if t.r != 0.0 {
                tk["r"] = json!(t.r);
            }
            o["tokens"] = tk;
        }
        o
    }

    /// Numbers compared as numbers (an integral f64 and a JSON integer are the same value).
    fn same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
            }
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
            }
            _ => a == b,
        }
    }

    fn cx_json(st: &CodexFileState) -> Value {
        let mut out = String::new();
        st.push_json(&mut out);
        serde_json::from_str(&out).unwrap()
    }

    #[test]
    fn line_parsers() {
        for row in rows("ledger-activity-parse.json") {
            let name = str_at(&row, "/name");
            let line = str_at(&row, "/input/line");
            if name.starts_with("parseClaudeLine") {
                let got = parse_claude_line(line).map_or(Value::Null, |e| event_json(&e));
                assert!(same(&got, &row["expected"]), "{name}: {got}");
            } else {
                let sid = str_at(&row, "/input/state/sid");
                let mut st = CodexFileState::new(sid);
                let none = |_: &str| None;
                let got =
                    parse_codex_line(line, &mut st, &none).map_or(Value::Null, |e| event_json(&e));
                assert!(same(&got, &row["expected"]["event"]), "{name}: {got}");
                st.total = None; // TypeScript did not keep it
                assert!(same(&cx_json(&st), &row["expected"]["state"]), "{name}");
            }
        }
    }

    fn event_from(v: &Value) -> Event<'static> {
        let agent = match v["agent"].as_str().unwrap() {
            "claude" => Agent::Claude,
            "codex" => Agent::Codex,
            "opencode" => Agent::Opencode,
            "devin" => Agent::Devin,
            _ => Agent::Antigravity,
        };
        Event {
            ts: v["ts"].as_f64().unwrap(),
            timing: Timing::Own,
            agent,
            session_id: std::borrow::Cow::Owned(v["sessionId"].as_str().unwrap_or("").to_owned()),
            kind: if v["kind"] == "turn" {
                Kind::Turn
            } else {
                Kind::Assistant
            },
            id: v["id"].as_str().unwrap().to_owned(),
            model: v["model"]
                .as_str()
                .map(|m| std::borrow::Cow::Owned(m.to_owned())),
            tokens: v.get("tokens").map(|t| Tokens {
                i: t["i"].as_f64().unwrap(),
                o: t["o"].as_f64().unwrap(),
                cw: t["cw"].as_f64().unwrap(),
                cr: t["cr"].as_f64().unwrap(),
                r: t["r"].as_f64().unwrap_or(0.0),
            }),
        }
    }

    #[test]
    fn state_steps_and_parse() {
        for row in rows("ledger-activity-state.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            let expected = &row["expected"];
            if let Some(zone) = input["currentZone"].as_str() {
                let st = State::parse(str_at(input, "/text"), Zone::named(zone).unwrap());
                assert_eq!(
                    st.serialize(),
                    crate::base::json::to_js_json(expected).unwrap(),
                    "{name}"
                );
                continue;
            }
            let tz = Zone::named(str_at(input, "/tz")).unwrap();
            let mut st = input["state"]
                .as_str()
                .map_or_else(|| State::empty(tz.clone()), |t| State::parse(t, tz.clone()));
            let mut results = Vec::new();
            for step in input["steps"].as_array().unwrap() {
                match step["op"].as_str().unwrap() {
                    "event" => results.push(json!(st.add_event(&event_from(&step["event"])))),
                    "claudeLine" => results.push(
                        parse_claude_line(str_at(step, "/line"))
                            .map_or(Value::Null, |e| json!(st.add_event(&e))),
                    ),
                    "reload" => st = State::parse(&st.serialize(), tz.clone()),
                    "freeze" => st.freeze(step["now"].as_f64().unwrap()),
                    op => panic!("{name}: unknown op {op}"),
                }
            }
            assert_eq!(Value::Array(results), expected["results"], "{name}");
            // TypeScript never wrote the quarter hours: everything else is still its exact text.
            assert_eq!(
                st.without_quarters().serialize(),
                crate::base::json::to_js_json(&expected["state"]).unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn protobuf_and_model_names() {
        for row in rows("ledger-activity-antigravity.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            if name.starts_with("decode") {
                let bytes = crate::crypto::from_hex(str_at(input, "/bytesHex")).unwrap();
                let got = match decode(&bytes) {
                    Err(e) => json!({ "throws": e.to_string() }),
                    Ok(fields) => Value::Array(
                        fields
                            .iter()
                            .map(|(n, v)| match v {
                                Pb::Varint(x) => json!([n, x]),
                                Pb::Bytes(b) => json!([n, {"hex": crate::crypto::hex(b)}]),
                            })
                            .collect(),
                    ),
                };
                assert!(same(&got, &row["expected"]), "{name}: {got}");
            } else {
                let got = ag_model(input["label"].as_str(), input["enumId"].as_f64().unwrap());
                assert_eq!(
                    got.map_or(Value::Null, Value::from),
                    row["expected"],
                    "{name}"
                );
            }
        }
    }
}
