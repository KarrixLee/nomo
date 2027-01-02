//! Muse Code's session logs: `<data>/muse/sessions/YYYY/MM/DD/<session>/session.jsonl`, and a subagent's under
//! `<session>/subagent/<child>/session.jsonl`, counted for the session it belongs to.
//!
//! ONE REQUEST IS WRITTEN UP TO THREE TIMES, so only these events carry tokens here:
//! - `model_completed`: a request of the session, or of a subagent in its own log.
//! - `goal_usage_attribution`, for the two uses that have no `model_completed`: a `provider` use asked by a
//!   `reminder` (Muse's own observer) and a `compaction` (measured with a real `session/compact`, which is
//!   `/compact`, on Muse Code 1.5.5: one such row, and the same counts once more in
//!   `context_compaction_installed`, which is not counted). Their model is not written. The main loop's and a
//!   workflow's `provider` rows repeat requests already counted, and every `tool` row seen
//!   has zero tokens (`reported: false`).
//! - `automated_review_completed`: the reviewer that answers a permission prompt by itself.
//!
//! `workflow_child_lifecycle` repeats a subagent's own log and is never counted.
//!
//! PRIVACY: prompts and answers are in the same file. Each line is searched for the names of these events, and
//! only a line that has one is parsed, into the fields below: a text in it is skipped over and never kept.

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::js::{JsObj, num};
use super::scan::{Cursor, Scan, list_files, scan_file};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::base::json::{LenientNumber, LenientStr, from_object_text};

const LOG_NAME: &str = "session.jsonl";

/// The lines that can count, as Muse writes them (no spaces). Inside a prompt or a tool's output these quotes
/// are escaped, so only a real field matches.
const NEEDLES: [&str; 5] = [
    "\"kind\":\"model_completed\"",
    "\"kind\":\"goal_usage_attribution\"",
    "\"kind\":\"automated_review_completed\"",
    "\"payload_type\":\"runtime.user_intent.accepted\"",
    "\"payload_type\":\"session.started\"",
];

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, default)]
    id: LenientStr<'a>,
    /// Epoch microseconds.
    #[serde(default)]
    recorded_at: LenientNumber,
    #[serde(borrow, default)]
    payload_type: LenientStr<'a>,
    #[serde(borrow, default)]
    payload: JsObj<Payload<'a>>,
}

#[derive(Deserialize, Default)]
struct Payload<'a> {
    #[serde(borrow, default)]
    event: JsObj<RunEvent<'a>>,
}

#[derive(Deserialize, Default)]
struct RunEvent<'a> {
    #[serde(borrow, default)]
    kind: LenientStr<'a>,
    /// `model_completed`: the model's id. `automated_review_completed`: an object holding it.
    #[serde(borrow, default)]
    model: Option<&'a RawValue>,
    #[serde(default)]
    usage: JsObj<Counts>,
    #[serde(borrow, default)]
    record: JsObj<Attribution<'a>>,
}

#[derive(Deserialize, Default)]
struct Attribution<'a> {
    #[serde(borrow, default)]
    usage_id: LenientStr<'a>,
    #[serde(borrow, default)]
    usage_family: LenientStr<'a>,
    #[serde(default)]
    quantity: JsObj<Counts>,
    #[serde(borrow, default)]
    owner: JsObj<Owner<'a>>,
}

#[derive(Deserialize, Default)]
struct Owner<'a> {
    #[serde(borrow, default)]
    requester_kind: LenientStr<'a>,
}

/// Every event's counts: `input_tokens` includes the cached ones, `output_tokens` the reasoning ones.
#[derive(Deserialize, Default)]
#[expect(clippy::struct_field_names, reason = "Muse's own field names")]
struct Counts {
    #[serde(default)]
    input_tokens: LenientNumber,
    #[serde(default)]
    output_tokens: LenientNumber,
    #[serde(default)]
    cached_tokens: LenientNumber,
    /// The review's name for `cached_tokens`.
    #[serde(default)]
    cached_input_tokens: LenientNumber,
    #[serde(default)]
    cache_write_tokens: LenientNumber,
    #[serde(default)]
    reasoning_tokens: LenientNumber,
}

impl Counts {
    /// `None` when nothing was used (Muse's built-in test model writes a `model_completed` of zeros).
    fn tokens(&self) -> Option<Tokens> {
        let count = |n: LenientNumber| num(n).max(0.0);
        let cr = count(self.cached_tokens).max(count(self.cached_input_tokens));
        let r = count(self.reasoning_tokens);
        let t = Tokens {
            i: (count(self.input_tokens) - cr).max(0.0),
            o: (count(self.output_tokens) - r).max(0.0),
            cw: count(self.cache_write_tokens),
            cr,
            r,
        };
        (t.i + t.o + t.cw + t.cr + t.r > 0.0).then_some(t)
    }
}

/// The model's id, from either shape of `model`.
fn model_id(raw: &RawValue) -> Option<String> {
    #[derive(Deserialize)]
    struct Model<'a> {
        #[serde(borrow, default)]
        model_id: LenientStr<'a>,
    }
    let mut scratch = None;
    if let Some(m) = from_object_text::<Model<'_>>(raw.get(), &mut scratch) {
        return m.model_id.non_empty().map(str::to_owned);
    }
    serde_json::from_str::<LenientStr<'_>>(raw.get())
        .ok()?
        .non_empty()
        .map(str::to_owned)
}

/// Where a log's events belong.
#[derive(Debug, Clone, Copy)]
pub struct Log<'a> {
    /// The session's folder name; a subagent's is its parent's.
    pub session: &'a str,
    /// A subagent is prompted by its parent, never by the person: no turns.
    pub subagent: bool,
}

impl<'a> Log<'a> {
    /// From a path under the `sessions` folder: `YYYY/MM/DD/<session>/…/session.jsonl`.
    fn of(rel: &'a str) -> Option<Self> {
        let mut parts = rel.trim_start_matches('/').split('/').skip(3);
        let session = parts.next()?;
        let inner = parts.next()?;
        Some(Log {
            session,
            subagent: inner != LOG_NAME,
        })
    }
}

/// One line's event, or nothing. `started`: whether the log's first `session.started` was read, kept by the
/// caller between lines. A fork's log opens with copies of the original's prompts under new ids, before its
/// own `session.started`: those were counted in the original. No token record was ever seen there (Muse Code
/// 1.5.5), and one that is would be such a copy too.
pub fn parse_muse_line<'a>(line: &str, log: Log<'a>, started: &mut bool) -> Option<Event<'a>> {
    if !NEEDLES.iter().any(|n| line.contains(n)) {
        return None;
    }
    let mut scratch = None;
    let o = from_object_text::<Line<'_>>(line, &mut scratch)?;
    if o.payload_type.get() == Some("session.started") {
        *started = true;
        return None;
    }
    let ts = (o.recorded_at.0? / 1000.0).floor();
    let id = o.id.non_empty()?;
    let event = |kind, id, model: Option<String>, tokens| Event {
        ts,
        timing: Timing::Own,
        agent: Agent::Muse,
        session_id: Cow::Borrowed(log.session),
        kind,
        id,
        model: model.map(Cow::Owned),
        tokens,
    };
    if o.payload_type.get() == Some("runtime.user_intent.accepted") {
        return (*started && !log.subagent)
            .then(|| event(Kind::Turn, format!("muse:{id}"), None, None));
    }
    if !*started && !log.subagent {
        return None;
    }
    let run = o.payload.get()?.event.get()?;
    match run.kind.get()? {
        "model_completed" | "automated_review_completed" => {
            let tokens = run.usage.get()?.tokens()?;
            let model = run.model.and_then(model_id);
            Some(event(
                Kind::Assistant,
                format!("muse:{id}"),
                model,
                Some(tokens),
            ))
        }
        "goal_usage_attribution" => {
            let record = run.record.get()?;
            let counted = match record.usage_family.get()? {
                "compaction" => true,
                "provider" => record.owner.get()?.requester_kind.get() == Some("reminder"),
                _ => false,
            };
            if !counted {
                return None;
            }
            let tokens = record.quantity.get()?.tokens()?;
            let usage = record.usage_id.non_empty()?;
            Some(event(
                Kind::Assistant,
                format!("muse:u:{usage}"),
                None,
                Some(tokens),
            ))
        }
        _ => None,
    }
}

/// Every session log under `root`, each read from where the last scan stopped. A log that is a link is skipped:
/// Muse writes none, and its target would be counted twice or lie outside `root`.
pub fn read_muse(root: &str, cursor: &mut Cursor, scan: &mut Scan<'_>) {
    for f in list_files(root, |n| n.ends_with("/session.jsonl")) {
        if scan.stopping() {
            return;
        }
        let Some(log) = f.strip_prefix(root).and_then(Log::of) else {
            continue;
        };
        if !std::fs::symlink_metadata(&f).is_ok_and(|m| m.is_file()) {
            continue;
        }
        let state = &mut *scan.state;
        let scanned = scan_file(&f, cursor, &mut scan.bufs, &mut |line, entry| {
            if let Some(ev) = parse_muse_line(line, log, &mut entry.started) {
                state.add_event(&ev);
            }
        });
        if let Ok(n) = scanned {
            scan.progress(n, cursor);
        }
        scan.saw(f);
    }
}

#[cfg(test)]
mod tests {
    use super::super::scan::{parse_cursor, serialize_cursor};
    use super::super::state::{State, Zone};
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::io::Write as _;
    use std::sync::atomic::AtomicBool;

    /// 2027-01-01T12:00:00Z, in microseconds.
    const NOON_US: u64 = 1_798_804_800_000_000;
    const MAIN: Log<'_> = Log {
        session: "s",
        subagent: false,
    };

    /// One log line, invented (the fields and their order are Muse Code 1.5.5's).
    fn line(id: &str, at_us: u64, payload_type: &str, payload: &str) -> String {
        format!(
            r#"{{"schema_version":1,"id":"{id}","stream":{{"kind":"session"}},"sequence":1,"recorded_at":{at_us},"record_type":"event","payload_type":"{payload_type}","payload_schema_version":1,"payload":{payload}}}"#
        )
    }

    fn run(id: &str, event: &str) -> String {
        line(
            id,
            NOON_US,
            "runtime.session",
            &format!(r#"{{"kind":"run","run_id":"r","event":{event}}}"#),
        )
    }

    fn started(id: &str) -> String {
        line(id, NOON_US, "session.started", "{}")
    }

    fn prompt(id: &str) -> String {
        line(
            id,
            NOON_US,
            "runtime.user_intent.accepted",
            r#"{"text":"paint the shed blue"}"#,
        )
    }

    fn completed(id: &str, input: u32, cached: u32, output: u32, reasoning: u32) -> String {
        run(
            id,
            &format!(
                r#"{{"kind":"model_completed","model":"muse-test-1","usage":{{"input_tokens":{input},"output_tokens":{output},"cached_tokens":{cached},"cache_write_tokens":0,"cache_read_tokens":{cached},"reasoning_tokens":{reasoning}}},"duration_ms":9}}"#
            ),
        )
    }

    fn attributed(id: &str, usage_id: &str, family: &str, requester: &str) -> String {
        run(
            id,
            &format!(
                r#"{{"kind":"goal_usage_attribution","record":{{"usage_id":"{usage_id}","usage_family":"{family}","quantity":{{"reported":true,"input_tokens":50,"output_tokens":8,"cached_tokens":20,"reasoning_tokens":3}},"owner":{{"requester_kind":"{requester}"}}}}}}"#
            ),
        )
    }

    fn reviewed(id: &str, usage: &str) -> String {
        line(
            id,
            NOON_US,
            "runtime.session",
            &format!(
                r#"{{"kind":"approval","event":{{"kind":"automated_review_completed","model":{{"provider_id":"p","model_id":"muse-review-1","reasoning_effort":"low"}},"usage":{usage}}}}}"#
            ),
        )
    }

    fn parse(text: &str) -> Option<Event<'static>> {
        parse_muse_line(text, MAIN, &mut true)
    }

    fn tokens(i: f64, o: f64, cr: f64, r: f64) -> Tokens {
        Tokens {
            i,
            o,
            cw: 0.0,
            cr,
            r,
        }
    }

    #[test]
    fn each_kind_that_counts() {
        let ev = parse(&completed("a", 100, 60, 30, 10)).unwrap();
        assert_eq!(
            (ev.id.as_str(), ev.kind, ev.model.as_deref()),
            ("muse:a", Kind::Assistant, Some("muse-test-1"))
        );
        assert_eq!(ev.tokens, Some(tokens(40.0, 20.0, 60.0, 10.0)));
        assert!((ev.ts - 1_798_804_800_000.0).abs() < f64::EPSILON);

        let ev = parse(&attributed("b", "usage-1", "provider", "reminder")).unwrap();
        assert_eq!((ev.id.as_str(), ev.model), ("muse:u:usage-1", None));
        assert_eq!(ev.tokens, Some(tokens(30.0, 5.0, 20.0, 3.0)));

        let ev = parse(&attributed("b", "usage-2", "compaction", "main")).unwrap();
        assert_eq!((ev.id.as_str(), ev.model), ("muse:u:usage-2", None));
        assert_eq!(ev.tokens, Some(tokens(30.0, 5.0, 20.0, 3.0)));

        let usage = r#"{"input_tokens":70,"cached_input_tokens":50,"non_cached_input_tokens":20,"output_tokens":9,"reasoning_tokens":4,"total_tokens":79}"#;
        let ev = parse(&reviewed("c", usage)).unwrap();
        assert_eq!(
            (ev.id.as_str(), ev.model.as_deref()),
            ("muse:c", Some("muse-review-1"))
        );
        assert_eq!(ev.tokens, Some(tokens(20.0, 5.0, 50.0, 4.0)));

        let ev = parse(&prompt("d")).unwrap();
        assert_eq!((ev.id.as_str(), ev.kind), ("muse:d", Kind::Turn));
        assert_eq!(ev.tokens, None);
    }

    #[test]
    fn repeats_and_empty_or_broken_lines_count_nothing() {
        let lifecycle = r#"{"kind":"workflow_child_lifecycle","status":"usage","usage":{"input_tokens":9,"output_tokens":9}}"#;
        let whole = completed("x", 1, 0, 1, 0);
        for text in [
            attributed("a", "u", "provider", "main"),
            attributed("a", "u", "provider", "workflow"),
            attributed("a", "u", "tool", "main"),
            attributed("a", "", "compaction", "main"),
            attributed("a", "", "provider", "reminder"),
            run("a", lifecycle),
            run(
                "a",
                r#"{"kind":"context_compaction_installed","summarizer_usage":{"input_tokens":50,"output_tokens":8,"cached_tokens":20,"reasoning_tokens":3}}"#,
            ),
            reviewed("a", "null"),
            completed("a", 0, 0, 0, 0),
            completed("", 5, 0, 5, 0),
            run("a", r#"{"kind":"model_completed","usage":7}"#),
            // A prompt that quotes a log line: its quotes are escaped, and its own type is another.
            line(
                "a",
                NOON_US,
                "runtime.retained_fact",
                r#"{"text":"\"kind\":\"model_completed\"","event":{"kind":"note"}}"#,
            ),
            whole.get(..whole.len() - 9).unwrap().to_owned(),
            whole.replace(&NOON_US.to_string(), "\"noon\""),
            format!("[{whole}]"),
            "\"kind\":\"model_completed\"".to_owned(),
            String::new(),
        ] {
            assert_eq!(parse(&text), None, "{text}");
        }
        // Odd numbers never go below zero.
        let ev = parse(&completed("a", 10, 90, 1, 4)).unwrap();
        assert_eq!(ev.tokens, Some(tokens(0.0, 0.0, 90.0, 4.0)));
    }

    #[test]
    fn a_log_belongs_to_its_session_folder() {
        let of = |rel| Log::of(rel).map(|l| (l.session, l.subagent));
        assert_eq!(of("/2027/01/01/s1/session.jsonl"), Some(("s1", false)));
        assert_eq!(
            of("/2027/01/01/s1/subagent/c/session.jsonl"),
            Some(("s1", true))
        );
        assert_eq!(
            of("/2027/01/01/s1/subagent/c/subagent/d/session.jsonl"),
            Some(("s1", true))
        );
        assert_eq!(of("/2027/session.jsonl"), None);
    }

    /// The one day a scan leaves: sessions, turns, and `[i, o, cr, r]` per model.
    type DayCounts = (i64, i64, Vec<(String, [f64; 4])>);

    /// A Muse data folder, and what a helper keeps between scans (both files, as text).
    struct Fixture {
        dir: TestDir,
        state: String,
        cursor: String,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            Fixture {
                dir: TestDir::new(name),
                state: String::new(),
                cursor: String::new(),
            }
        }

        fn path(&self, log: &str) -> std::path::PathBuf {
            self.dir
                .path()
                .join("2027/01/01")
                .join(log)
                .join("session.jsonl")
        }

        fn append(&self, log: &str, text: &str) {
            let path = self.path(log);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }

        fn log(&self, log: &str, lines: &[String]) {
            self.append(log, &(lines.join("\n") + "\n"));
        }

        /// One scan, from the saved files and back to them.
        fn scan(&mut self) -> DayCounts {
            let mut state = State::parse(&self.state, Zone::named("UTC").unwrap());
            let mut cursor = parse_cursor(&self.cursor);
            let never = AtomicBool::new(false);
            let mut checkpoint = |_: &State, _: &Cursor| {};
            let mut scan = Scan::new(&mut state, &never, &mut checkpoint);
            read_muse(
                &self.dir.path().display().to_string(),
                &mut cursor,
                &mut scan,
            );
            self.state = state.serialize();
            self.cursor = serialize_cursor(&cursor);
            assert!(state.len() <= 1, "one day, one agent");
            state.rows().next().map_or((0, 0, vec![]), |row| {
                assert_eq!(row.a, "muse");
                let models = row
                    .u
                    .iter()
                    .map(|(m, t)| (m.clone(), [t.i, t.o, t.cr, t.r.unwrap_or(0.0)]))
                    .collect();
                (row.s, row.t, models)
            })
        }
    }

    fn only(s: i64, t: i64, counts: [f64; 4]) -> DayCounts {
        (s, t, vec![("muse-test-1".to_owned(), counts)])
    }

    /// A subagent's requests count once, for the parent's session, and its prompt is no turn of the
    /// person's; the copies in the parent's log are skipped.
    #[test]
    fn a_subagent_counts_for_its_parent_once() {
        let mut fx = Fixture::new("muse-subagent");
        fx.log(
            "s1",
            &[
                started("1"),
                prompt("2"),
                completed("3", 10, 0, 2, 0),
                attributed("4", "u4", "provider", "main"),
                attributed("5", "u5", "provider", "workflow"),
            ],
        );
        fx.log(
            "s1/subagent/c1",
            &[started("6"), prompt("7"), completed("8", 5, 1, 3, 1)],
        );
        assert_eq!(fx.scan(), only(1, 1, [14.0, 4.0, 1.0, 1.0]));
        assert_eq!(fx.scan(), only(1, 1, [14.0, 4.0, 1.0, 1.0]), "nothing new");
    }

    /// A record says when it was made, so every token has its quarter hour. The files of a build without them go
    /// on: nothing is lost or counted twice, and what is new gets its own.
    #[test]
    fn tokens_have_their_quarter_hour_also_after_an_update() {
        let quarters = |text: &str| {
            let state = State::parse(text, Zone::named("UTC").unwrap());
            let row = state.rows().next().unwrap();
            let sums: Vec<_> = row.hot.as_ref().unwrap().q.values().copied().collect();
            (row.quarters_add_up(), sums)
        };
        let mut fx = Fixture::new("muse-quarters");
        fx.log(
            "s1",
            &[started("1"), prompt("2"), completed("3", 10, 0, 2, 0)],
        );
        assert_eq!(fx.scan(), only(1, 1, [10.0, 2.0, 0.0, 0.0]));
        assert_eq!(
            quarters(&fx.state),
            (true, vec![tokens(10.0, 2.0, 0.0, 0.0)])
        );

        let before = State::parse(&fx.state, Zone::named("UTC").unwrap()).without_quarters();
        fx.state = before.serialize();
        assert!(!fx.state.contains(r#""q":"#), "{}", fx.state);
        assert_eq!(fx.scan(), only(1, 1, [10.0, 2.0, 0.0, 0.0]), "nothing new");
        fx.log("s1", &[completed("4", 5, 0, 1, 0)]);
        assert_eq!(fx.scan(), only(1, 1, [15.0, 3.0, 0.0, 0.0]));
        assert_eq!(
            quarters(&fx.state),
            (false, vec![tokens(5.0, 1.0, 0.0, 0.0)])
        );
    }

    /// A fork's log opens with copies of the original's records (new ids), then its own `session.started`.
    #[test]
    fn a_forks_copied_records_count_nothing() {
        let mut fx = Fixture::new("muse-fork");
        fx.log(
            "s1",
            &[started("1"), prompt("2"), completed("3", 10, 0, 2, 0)],
        );
        let fork = r#"{"kind":"session.fork.turn","turn":1}"#.to_owned();
        fx.log("s2", &[fork, prompt("2b"), completed("3b", 10, 0, 2, 0)]);
        assert_eq!(fx.scan(), only(1, 1, [10.0, 2.0, 0.0, 0.0]));
        fx.log(
            "s2",
            &[started("4"), prompt("5"), completed("6", 7, 0, 1, 0)],
        );
        assert_eq!(fx.scan(), only(2, 2, [17.0, 3.0, 0.0, 0.0]));
    }

    /// A resumed session appends to its log, with one more `session.started`. Only the new part is read, and
    /// the log is still known to have started: its next prompt is a turn.
    #[test]
    fn a_resumed_log_is_read_from_where_the_last_scan_stopped() {
        let mut fx = Fixture::new("muse-resume");
        fx.log("s1", &[started("1"), prompt("2")]);
        assert_eq!(fx.scan(), (1, 1, vec![]));
        assert!(fx.cursor.contains("\"started\":true"), "{}", fx.cursor);
        fx.log("s1", &[prompt("3"), started("4"), prompt("5")]);
        fx.log("s1", &[completed("6", 4, 0, 4, 0)]);
        assert_eq!(fx.scan(), only(1, 3, [4.0, 4.0, 0.0, 0.0]));
    }

    /// A line still being written waits; a broken one is skipped alone; a file cut short or replaced is read
    /// again from the top and counts nothing twice.
    #[test]
    fn partial_broken_and_truncated_files() {
        let mut fx = Fixture::new("muse-broken");
        let whole = completed("3", 10, 0, 2, 0);
        let (half, rest) = whole.split_at(whole.len() / 2);
        fx.log("s1", &[started("1"), prompt("2"), "{broken".to_owned()]);
        fx.append("s1", half);
        assert_eq!(fx.scan(), (1, 1, vec![]), "half a line");
        fx.append("s1", &format!("{rest}\n"));
        assert_eq!(fx.scan(), only(1, 1, [10.0, 2.0, 0.0, 0.0]));

        let path = fx.path("s1");
        std::fs::write(&path, started("1") + "\n" + &prompt("2") + "\n").unwrap();
        assert_eq!(fx.scan(), only(1, 1, [10.0, 2.0, 0.0, 0.0]), "cut short");
        fx.log("s1", &[whole, prompt("9")]);
        assert_eq!(fx.scan(), only(1, 2, [10.0, 2.0, 0.0, 0.0]), "no repeat");
        std::fs::write(&path, [0xff, 0xfe, b'\n']).unwrap();
        assert_eq!(fx.scan(), only(1, 2, [10.0, 2.0, 0.0, 0.0]));
    }

    #[cfg(unix)]
    #[test]
    fn a_log_that_is_a_link_is_skipped() {
        let mut fx = Fixture::new("muse-link");
        fx.log("s1", &[started("1"), completed("2", 10, 0, 2, 0)]);
        let link = fx.path("s2");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(fx.path("s1"), link).unwrap();
        assert_eq!(fx.scan(), only(1, 0, [10.0, 2.0, 0.0, 0.0]));
    }

    #[test]
    fn a_missing_folder_is_no_activity() {
        let mut fx = Fixture::new("muse-none");
        assert_eq!(fx.scan(), (0, 0, vec![]));
    }

    /// The day is the computer's local one, from microseconds.
    #[test]
    fn the_day_is_local() {
        let mut state = State::empty(Zone::named("Asia/Tokyo").unwrap());
        let late = completed("a", 1, 0, 1, 0).replace(
            &NOON_US.to_string(),
            &(NOON_US + 4 * 3_600_000_000).to_string(),
        );
        state.add_event(&parse(&late).unwrap());
        assert_eq!(
            state.rows().map(|r| r.d.as_str()).collect::<Vec<_>>(),
            ["2027-01-02"]
        );
    }
}
