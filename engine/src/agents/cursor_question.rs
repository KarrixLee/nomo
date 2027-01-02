//! Is Cursor's Questions panel open? Read-only polling of Cursor's own state database (NOM-292). New in
//! the Rust engine; no TypeScript original.
//!
//! WHY A DATABASE AND NOT A HOOK (Cursor 3.33.7, NOM-289 comment of 3 Dec): Cursor's `ask_question` tool
//! sends the question straight to its UI and fires no hook at all. Its agent transcript gets the question
//! only after it is answered. Its global `state.vscdb` (table `cursorDiskKV`) stores the open question about
//! 0.23 s after it appears, and flips it the moment it is answered or closed.
//!
//! THE RECORD: each tool call of a chat is the value of a key `bubbleId:<chat id>:<bubble id>/t:call-<…>`,
//! a JSON object whose `toolFormerData` holds `name` (`"ask_question"`), the tool call's `status` and an
//! `additionalData.status`. An open question read `completed` in one and `pending` in the other, so
//! PENDING WINS: any `pending` status means open. Answered reads `submitted`, closed `cancelled` (plus
//! `userDecision:"rejected"`).
//!
//! COST: only the chats Nomo already tracks as live are read, through the table's primary-key index (the
//! range `bubbleId:<id>:` ..< `bubbleId:<id>;`, never a scan). The key list is read from the index alone;
//! a value is read once, except a record that mentions `ask_question`, which is read again on each change.
//! Nothing is read while neither the database nor its `-wal` changed.
//!
//! FAIL SILENT: a missing, locked or corrupt database, a missing table or an unreadable record all mean
//! "no question known". The database is opened read-only (never created, no busy wait, a per-poll time
//! budget), so this module never writes a byte of Cursor's.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension as _};
use serde::Deserialize;

use crate::activity::sqlite::{immutable_uri, open_read_only};
use crate::base::json::{LenientStr, LenientTrue, from_object_text};
use crate::session::SessionId;

/// What the phone shows on the row while the panel is open (the blob's free-text `detail`). Plain words,
/// never the question itself: that is the user's content and stays on the computer.
pub const ASKING_DETAIL: &str = "Answer on your computer";

/// Read again after this long even if the gate saw no change: a file system with a coarse clock can
/// give two writes in a row the same size and modification time.
const RECHECK: Duration = Duration::from_secs(5);

/// One poll's whole SQLite budget (an index range read takes ~0.02 ms; this only stops a pathology).
const POLL_BUDGET: Duration = Duration::from_millis(50);

/// The key range of one chat's entries: `bubbleId:<id>:` up to (not including) `bubbleId:<id>;` (`;` is
/// the byte after `:`), which SQLite answers from the primary-key index.
pub fn session_range(id: &str) -> (String, String) {
    (format!("bubbleId:{id}:"), format!("bubbleId:{id};"))
}

/// The tool-call statuses Cursor 3.33.7 writes (`toolFormerData.status`, from its own bundle).
const TOOL_STATUSES: [&str; 7] = [
    "loading",
    "pending",
    "running",
    "completed",
    "error",
    "cancelled",
    "aborted",
];
/// The Questions panel's own states (`additionalData.status` of an `askQuestionToolCall`).
const PANEL_STATUSES: [&str; 4] = ["pending", "submitted", "cancelled", "skipped"];

/// How Cursor's storage no longer looks like what this module reads (the drift detector's `why`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drift {
    /// The database opened but has no `cursorDiskKV` table.
    NoTable,
    /// A desktop chat (`composerData:<id>`) has had no `bubbleId:<id>:` entry for 30 s.
    Keys,
    /// A tool-call record is not a JSON object.
    NotJson,
    /// A tool-call record lacks `toolFormerData`, its `name` or its `toolCallId`.
    Fields,
    /// An `ask_question` with no status, or one outside the known set.
    Status,
}

impl Drift {
    pub const fn as_str(self) -> &'static str {
        match self {
            Drift::NoTable => "no-table",
            Drift::Keys => "keys",
            Drift::NotJson => "not-json",
            Drift::Fields => "fields",
            Drift::Status => "status",
        }
    }
}

/// What one tool-call record says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCall {
    /// A well-formed `ask_question`: read again on every change.
    Question { pending: bool },
    /// A well-formed record of any other tool: it can never become a question, so it is not read again.
    Other,
    /// Not the shape this module reads.
    Drift(Drift),
}

#[derive(Deserialize)]
struct Bubble<'a> {
    #[serde(borrow, default, rename = "toolFormerData")]
    tool: Option<ToolFormer<'a>>,
}

#[derive(Deserialize)]
struct ToolFormer<'a> {
    #[serde(borrow, default)]
    name: LenientStr<'a>,
    #[serde(borrow, default, rename = "toolCallId")]
    tool_call_id: LenientStr<'a>,
    #[serde(borrow, default)]
    status: LenientStr<'a>,
    #[serde(borrow, default, rename = "additionalData")]
    additional: Option<Additional<'a>>,
    /// The tool's arguments: a JSON string on disk (an object in Cursor's memory; both are read).
    #[serde(borrow, default)]
    params: Option<&'a serde_json::value::RawValue>,
}

#[derive(Default, Deserialize)]
struct Params {
    #[serde(default, rename = "runAsync")]
    run_async: LenientTrue,
}

/// `params.runAsync === true`: an ASYNC question, which the agent does not wait for (it keeps working,
/// its hooks keep firing). Anything unreadable reads as a blocking question.
fn runs_async(params: Option<&serde_json::value::RawValue>) -> bool {
    let Some(raw) = params else {
        return false;
    };
    let mut scratch = None;
    let parsed = match serde_json::from_str::<String>(raw.get()) {
        Ok(text) => from_object_text::<Params>(&text, &mut None).map(|p| p.run_async.0),
        Err(_) => from_object_text::<Params>(raw.get(), &mut scratch).map(|p| p.run_async.0),
    };
    parsed.unwrap_or(false)
}

#[derive(Deserialize)]
struct Additional<'a> {
    #[serde(borrow, default)]
    status: LenientStr<'a>,
}

/// Classify one tool-call record's text. A question is open when either status is `pending` (pending wins
/// over every other status: the open record read `completed` for the call and `pending` for the panel).
pub fn classify(value: &str) -> ToolCall {
    if !value.trim_start().starts_with('{') {
        return ToolCall::Drift(Drift::NotJson);
    }
    let mut scratch = None;
    let Some(tool) = from_object_text::<Bubble<'_>>(value, &mut scratch).and_then(|b| b.tool)
    else {
        return ToolCall::Drift(Drift::Fields);
    };
    let (Some(name), Some(_)) = (tool.name.non_empty(), tool.tool_call_id.non_empty()) else {
        return ToolCall::Drift(Drift::Fields);
    };
    if name != "ask_question" {
        return ToolCall::Other;
    }
    // No recognisable status is the same drift as an unknown one.
    let Some(status) = tool.status.get() else {
        return ToolCall::Drift(Drift::Status);
    };
    let panel = tool.additional.as_ref().and_then(|a| a.status.get());
    if !TOOL_STATUSES.contains(&status) || panel.is_some_and(|p| !PANEL_STATUSES.contains(&p)) {
        return ToolCall::Drift(Drift::Status);
    }
    // Only a BLOCKING question raises the hand: an async one leaves the agent working, and its hooks
    // resetting the row every 15 s against a re-raise would flicker and cost a POST each time.
    ToolCall::Question {
        pending: (status == "pending" || panel == Some("pending")) && !runs_async(tool.params),
    }
}

/// Why no answer could be read (one rate-limited trace line names it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// No `state.vscdb` (no Cursor desktop app, or it never ran).
    Missing,
    /// Locked, corrupt, not a database, a WAL without `-shm`, over the budget.
    Unreadable,
    /// Readable, but not what this module reads: Cursor changed its storage.
    Drift(Drift),
}

impl Unavailable {
    pub const fn as_str(self) -> &'static str {
        match self {
            Unavailable::Missing => "missing",
            Unavailable::Unreadable => "unreadable",
            Unavailable::Drift(d) => d.as_str(),
        }
    }

    fn of(error: &rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::SqliteFailure(_, Some(message))
                if message.starts_with("no such table") =>
            {
                Unavailable::Drift(Drift::NoTable)
            }
            _ => Unavailable::Unreadable,
        }
    }
}

/// Cursor's version for the drift trace: `CFBundleShortVersionString` of the macOS app (XML plist, as
/// Cursor ships it), under its old name or the new installs' "Grok Build". `None` elsewhere or when
/// unreadable.
pub fn cursor_version(env: &impl crate::base::paths::EnvLookup) -> Option<String> {
    let home = env("HOME").unwrap_or_default();
    [
        "/Applications/Cursor.app".to_owned(),
        format!("{home}/Applications/Cursor.app"),
        "/Applications/Grok Build.app".to_owned(),
        format!("{home}/Applications/Grok Build.app"),
    ]
    .iter()
    .find_map(|app| crate::base::version::bundle_version(Path::new(app)))
}

/// A file's size and modification time: the poll's change gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

/// The database and its `-wal`. Every commit Cursor makes lands in the `-wal` (the database is in WAL
/// mode), and a checkpoint touches the database: an unchanged pair means nothing to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Gate {
    db: Stamp,
    wal: Option<Stamp>,
}

/// One live chat's reading.
#[derive(Debug, Default)]
struct Chat {
    /// Tool-call keys already read that can never become a question. BOUND: the chat's own tool calls;
    /// dropped with the chat when it leaves the live set.
    settled: HashSet<Box<str>>,
    /// Drift seen in a settled record: it is not read again, so the verdict is kept with the chat.
    settled_drift: Option<Drift>,
    /// Since when this desktop chat has shown no entry at all ([`Drift::Keys`] after 30 s).
    no_entries_since: Option<Instant>,
    /// The latest read.
    pending: bool,
    asked: bool,
    drift: Option<Drift>,
}

/// How long a desktop chat may show no entry before that is drift (a brand-new chat's first entry lands
/// a moment after its prompt hook).
const NO_ENTRIES_GRACE: Duration = Duration::from_secs(30);

/// What one poll found across the live chats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// The chats with an open question.
    pub open: Vec<SessionId>,
    /// At least one well-formed `ask_question` record was read (open or not).
    pub asked: bool,
}

/// The helper's watch over Cursor's database. BOUND: one entry per live Cursor chat ([`Self::poll`]
/// drops every other), and one connection, held only while a Cursor chat is live.
#[derive(Debug)]
pub struct QuestionWatch {
    db: PathBuf,
    conn: Option<Connection>,
    /// The gate as of the last complete read, and when that read ran; `None` forces a read.
    gate: Option<(Gate, Instant)>,
    chats: HashMap<SessionId, Chat>,
}

impl QuestionWatch {
    pub fn new(db: PathBuf) -> Self {
        Self {
            db,
            conn: None,
            gate: None,
            chats: HashMap::new(),
        }
    }

    /// Nothing live: close the connection and forget every chat.
    pub fn idle(&mut self) {
        self.conn = None;
        self.gate = None;
        self.chats.clear();
    }

    /// Which of the `live` chats have an open question right now. An error means "no question known"; a
    /// [`Unavailable::Drift`] in any chat means no chat's answer is trusted. The connection is dropped on
    /// a read error and reopened next time.
    ///
    /// # Errors
    ///
    /// [`Unavailable`]: why nothing could be read.
    pub fn poll(&mut self, live: &[SessionId]) -> Result<Reading, Unavailable> {
        self.chats.retain(|id, _| live.contains(id));
        if live.is_empty() {
            self.idle();
            return Ok(Reading {
                open: Vec::new(),
                asked: false,
            });
        }
        let Some(db) = Stamp::of(&self.db) else {
            self.idle();
            return Err(Unavailable::Missing);
        };
        let gate = Gate {
            db,
            wal: Stamp::of(&with_suffix(&self.db, "-wal")),
        };
        let unchanged = self
            .gate
            .is_some_and(|(g, at)| g == gate && at.elapsed() < RECHECK)
            && live.iter().all(|id| self.chats.contains_key(id));
        if !unchanged {
            let started = Instant::now();
            if let Err(error) = self.read(live) {
                self.conn = None;
                self.gate = None;
                return Err(Unavailable::of(&error));
            }
            // Stamped BEFORE the read: a write that landed during it is read again next time.
            self.gate = Some((gate, started));
        }
        let chats = live
            .iter()
            .filter_map(|id| self.chats.get(id).map(|c| (id, c)));
        if let Some(drift) = chats.clone().find_map(|(_, c)| c.drift) {
            return Err(Unavailable::Drift(drift));
        }
        Ok(Reading {
            open: chats
                .clone()
                .filter(|(_, c)| c.pending)
                .map(|(id, _)| id.clone())
                .collect(),
            asked: chats.clone().any(|(_, c)| c.asked),
        })
    }

    fn read(&mut self, live: &[SessionId]) -> rusqlite::Result<()> {
        if self.conn.is_none() {
            self.conn = Some(open_read_only(&self.db, POLL_BUDGET, false)?);
        }
        let Some(conn) = &mut self.conn else {
            return Ok(());
        };
        // A fresh deadline for this poll (the open's own handler counted from the open).
        let deadline = Instant::now() + POLL_BUDGET;
        conn.progress_handler(1000, Some(move || Instant::now() >= deadline))?;
        let conn = &*conn;
        for id in live {
            read_chat(conn, id.as_str(), self.chats.entry(id.clone()).or_default())?;
        }
        Ok(())
    }
}

/// One chat: its tool-call keys from the index, then each value not yet settled.
fn read_chat(conn: &Connection, id: &str, chat: &mut Chat) -> rusqlite::Result<()> {
    let (from, to) = session_range(id);
    let mut keys = conn.prepare(
        "select key from cursorDiskKV where key >= ?1 and key < ?2 and instr(key, '/t:') > 0",
    )?;
    let mut value = conn.prepare("select value from cursorDiskKV where key = ?1")?;
    let mut rows = keys.query([from.as_str(), to.as_str()])?;
    let (mut pending, mut asked, mut drift, mut any) = (false, false, None, false);
    while let Some(row) = rows.next()? {
        any = true;
        let ValueRef::Text(key) = row.get_ref(0)? else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(key) else {
            continue;
        };
        if chat.settled.contains(key) {
            continue;
        }
        let call = value
            .query_row([key], |r| {
                Ok(match r.get_ref(0)? {
                    ValueRef::Text(b) | ValueRef::Blob(b) => {
                        std::str::from_utf8(b).map_or(ToolCall::Drift(Drift::NotJson), classify)
                    }
                    _ => ToolCall::Drift(Drift::NotJson),
                })
            })
            .optional()?;
        match call {
            // Deleted between the two reads: nothing to say about it.
            None => {}
            Some(ToolCall::Question { pending: p }) => {
                pending |= p;
                asked = true;
            }
            Some(ToolCall::Other) => {
                chat.settled.insert(key.into());
            }
            // An `ask_question` with a status we do not know: read again, like any question.
            Some(ToolCall::Drift(Drift::Status)) => {
                drift.get_or_insert(Drift::Status);
            }
            // Settled too, so a changed format costs one read per record; the verdict stays with the chat.
            Some(ToolCall::Drift(d)) => {
                chat.settled.insert(key.into());
                chat.settled_drift.get_or_insert(d);
            }
        }
    }
    chat.no_entries_since = if any || has_entries(conn, &from, &to)? || !is_desktop_chat(conn, id)?
    {
        None
    } else {
        Some(chat.no_entries_since.unwrap_or_else(Instant::now))
    };
    let keys_drift = chat
        .no_entries_since
        .is_some_and(|since| since.elapsed() >= NO_ENTRIES_GRACE)
        .then_some(Drift::Keys);
    chat.pending = pending;
    chat.asked = asked;
    chat.drift = drift.or(chat.settled_drift).or(keys_drift);
    Ok(())
}

fn has_entries(conn: &Connection, from: &str, to: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "select exists(select 1 from cursorDiskKV where key >= ?1 and key < ?2)",
        [from, to],
        |r| r.get(0),
    )
}

fn is_desktop_chat(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "select exists(select 1 from cursorDiskKV where key = ?1)",
        [format!("composerData:{id}")],
        |r| r.get(0),
    )
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// What `status cursor` says about question detection: `Ok` = watching. Read-only: one schema check
/// (with Cursor closed, its WAL folded back and no `-shm`, the main file is read `immutable=1`, which takes
/// no lock and writes nothing), then the drift detector over `live` when Cursor is open.
///
/// # Errors
///
/// [`Unavailable`]: why questions cannot be watched.
pub fn probe(db: &Path, live: &[SessionId]) -> Result<(), Unavailable> {
    if !db.exists() {
        return Err(Unavailable::Missing);
    }
    let has_table = |conn: Connection| {
        conn.query_row(
            "select exists(select 1 from sqlite_master where type = 'table' and name = 'cursorDiskKV')",
            [],
            |r| r.get::<_, bool>(0),
        )
    };
    let read = open_read_only(db, POLL_BUDGET, false)
        .and_then(has_table)
        .or_else(|_| open_read_only(&immutable_uri(db), POLL_BUDGET, true).and_then(has_table));
    match read {
        Ok(true) => {}
        Ok(false) => return Err(Unavailable::Drift(Drift::NoTable)),
        Err(_) => return Err(Unavailable::Unreadable),
    }
    match QuestionWatch::new(db.to_path_buf()).poll(live) {
        // The schema read fine; a plain read-only open refused (Cursor closed): nothing has drifted.
        Ok(_) | Err(Unavailable::Unreadable) => Ok(()),
        Err(other) => Err(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// Hand-written, shaped like Cursor 3.33.7's tool-call records (the fields this module reads, plus
    /// noise). `status` / `additional` `None` leave the key out.
    fn record(status: Option<&str>, additional: Option<&str>, extra: &str) -> String {
        let status = status.map_or(String::new(), |s| format!(r#","status":"{s}""#));
        let additional = additional.map_or(String::new(), |s| {
            format!(r#","additionalData":{{"status":"{s}"}}"#)
        });
        format!(
            r#"{{"_v":3,"type":2,"text":"","createdAt":"2026-12-03T04:27:46.500Z","toolFormerData":{{"tool":51,"toolCallId":"call-1","name":"ask_question"{status},"params":"{{\"questions\":[{{\"prompt\":\"Pick one\"}}]}}"{additional}{extra}}}}}"#
        )
    }
    fn tool(name: &str) -> String {
        record(Some("completed"), None, "").replace("ask_question", name)
    }
    const OPEN: ToolCall = ToolCall::Question { pending: true };
    const CLOSED: ToolCall = ToolCall::Question { pending: false };

    #[test]
    fn a_pending_question_is_open_and_pending_wins_over_every_other_status() {
        assert_eq!(classify(&record(Some("pending"), None, "")), OPEN);
        // The real open record: the call `completed`, the panel `pending`.
        assert_eq!(
            classify(&record(Some("completed"), Some("pending"), "")),
            OPEN
        );
        assert_eq!(
            classify(&record(Some("pending"), Some("cancelled"), "")),
            OPEN
        );
    }

    #[test]
    fn an_async_question_never_raises() {
        let asynced =
            |r: String| r.replace(r#"\"questions\""#, r#"\"runAsync\":true,\"questions\""#);
        assert_eq!(
            classify(&asynced(record(Some("completed"), Some("pending"), ""))),
            CLOSED
        );
        assert_eq!(
            classify(&asynced(record(Some("pending"), None, ""))),
            CLOSED
        );
        // As an object (Cursor's in-memory shape) too; `runAsync:false` or junk stays blocking.
        let object = |p: &str| {
            record(Some("pending"), None, "").replacen(
                r#""params":"{\"questions\":[{\"prompt\":\"Pick one\"}]}""#,
                &format!(r#""params":{p}"#),
                1,
            )
        };
        assert_eq!(classify(&object(r#"{"runAsync":true}"#)), CLOSED);
        assert_eq!(classify(&object(r#"{"runAsync":false}"#)), OPEN);
        assert_eq!(classify(&object(r#""not json""#)), OPEN);
        assert_eq!(classify(&object("7")), OPEN);
    }

    #[test]
    fn answered_skipped_and_closed_questions_are_not_open() {
        assert_eq!(
            classify(&record(Some("completed"), Some("submitted"), "")),
            CLOSED
        );
        assert_eq!(
            classify(&record(Some("completed"), Some("skipped"), "")),
            CLOSED
        );
        assert_eq!(
            classify(&record(
                Some("completed"),
                Some("cancelled"),
                r#","userDecision":"rejected""#
            )),
            CLOSED
        );
        assert_eq!(classify(&record(Some("loading"), None, "")), CLOSED);
    }

    #[test]
    fn other_tools_are_never_a_question() {
        assert_eq!(classify(&tool("run_terminal_command_v2")), ToolCall::Other);
        // A tool whose output merely mentions the question tool is not one.
        assert_eq!(
            classify(
                &tool("ripgrep_raw_search").replace("Pick one", "\\\"ask_question\\\" pending")
            ),
            ToolCall::Other
        );
        // Another tool's status is not checked against the question's vocabulary.
        assert_eq!(
            classify(&tool("read_file_v2").replace("completed", "brand-new")),
            ToolCall::Other
        );
    }

    #[test]
    fn each_drift_reason() {
        let drift = |text: &str| classify(text);
        assert_eq!(drift("not json"), ToolCall::Drift(Drift::NotJson));
        assert_eq!(drift(""), ToolCall::Drift(Drift::NotJson));
        assert_eq!(
            drift(r#"{"_v":4,"tool":{"name":"ask_question"}}"#),
            ToolCall::Drift(Drift::Fields)
        );
        assert_eq!(
            drift(r#"{"toolFormerData":"ask_question"}"#),
            ToolCall::Drift(Drift::Fields)
        );
        assert_eq!(
            drift(&record(Some("pending"), None, "").replace("\"name\"", "\"tool_name\"")),
            ToolCall::Drift(Drift::Fields)
        );
        assert_eq!(
            drift(&record(Some("pending"), None, "").replace("toolCallId", "callId")),
            ToolCall::Drift(Drift::Fields)
        );
        assert_eq!(
            drift("{\"toolFormerData\":{\"name\":\"x\""),
            ToolCall::Drift(Drift::Fields)
        );
        assert_eq!(
            drift(&record(None, Some("pending"), "")),
            ToolCall::Drift(Drift::Status),
            "no status at all"
        );
        assert_eq!(
            drift(&record(Some("waiting"), None, "")),
            ToolCall::Drift(Drift::Status)
        );
        assert_eq!(
            drift(&record(Some("completed"), Some("awaiting"), "")),
            ToolCall::Drift(Drift::Status)
        );
        assert_eq!(
            drift(&record(Some("pending"), Some("answered"), "")),
            ToolCall::Drift(Drift::Status),
            "never a hand on an unknown shape"
        );
    }

    #[test]
    fn the_key_range_is_exactly_one_chat() {
        let (from, to) = session_range("18f94298-edc3");
        assert_eq!(from, "bubbleId:18f94298-edc3:");
        assert_eq!(to, "bubbleId:18f94298-edc3;");
        let inside = "bubbleId:18f94298-edc3:b1/t:call-1\nfc_x_0";
        assert!(inside >= from.as_str() && inside < to.as_str());
        for outside in [
            "bubbleId:18f94298-edc3",
            "bubbleId:18f94298-edc3-9:b1/t:call-1",
            "bubbleId:18f94298-edc4:b1/t:call-1",
            "composerData:18f94298-edc3",
        ] {
            assert!(
                !(outside >= from.as_str() && outside < to.as_str()),
                "{outside}"
            );
        }
    }

    fn id(s: &str) -> SessionId {
        SessionId::parse(s).unwrap()
    }

    fn put(db: &Path, key: &str, value: &str) {
        let conn = Connection::open(db).unwrap();
        conn.execute(
            "create table if not exists cursorDiskKV (key text unique on conflict replace, value blob)",
            [],
        )
        .unwrap();
        conn.execute("insert into cursorDiskKV values (?1, ?2)", [key, value])
            .unwrap();
    }
    fn key(chat: &str, call: &str) -> String {
        format!("bubbleId:{chat}:b1/t:call-{call}\nfc_{call}_0")
    }
    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with `poll`'s Result directly"
    )]
    fn reading(open: &[&str], asked: bool) -> Result<Reading, Unavailable> {
        Ok(Reading {
            open: open.iter().map(|s| id(s)).collect(),
            asked,
        })
    }

    #[test]
    fn the_watch_reads_only_live_chats_and_follows_each_flip() {
        let dir = TestDir::new("cq");
        let db = dir.path().join("state.vscdb");
        put(
            &db,
            &key("live", "1"),
            &record(Some("completed"), Some("pending"), ""),
        );
        put(&db, &key("other", "2"), &record(Some("pending"), None, ""));
        put(&db, &key("live", "3"), &tool("read_file_v2"));
        put(&db, "bubbleId:live:b2", &record(Some("pending"), None, "")); // not a tool-call key
        let mut watch = QuestionWatch::new(db.clone());
        assert_eq!(watch.poll(&[id("live")]), reading(&["live"], true));
        assert_eq!(
            watch.chats[&id("live")].settled.len(),
            1,
            "the read_file call is settled"
        );
        // (The gate is reset by hand: a coarse file clock may stamp two quick writes alike.)
        put(
            &db,
            &key("live", "1"),
            &record(Some("completed"), Some("submitted"), ""),
        );
        watch.gate = None;
        assert_eq!(watch.poll(&[id("live")]), reading(&[], true));
        put(&db, &key("live", "4"), &record(Some("pending"), None, ""));
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("live"), id("other")]),
            reading(&["live", "other"], true)
        );
        assert_eq!(watch.poll(&[]), reading(&[], false));
        assert!(watch.conn.is_none() && watch.chats.is_empty());
    }

    #[test]
    fn no_question_yet_is_not_drift_and_drift_in_any_chat_silences_all() {
        let dir = TestDir::new("cq-drift");
        let db = dir.path().join("state.vscdb");
        put(&db, &key("quiet", "1"), &tool("run_terminal_command_v2"));
        let mut watch = QuestionWatch::new(db.clone());
        assert_eq!(
            watch.poll(&[id("quiet")]),
            reading(&[], false),
            "tools but no question: no drift"
        );
        assert_eq!(
            watch.poll(&[id("nothing")]),
            reading(&[], false),
            "a CLI chat with no entries"
        );
        put(&db, &key("open", "2"), &record(Some("pending"), None, ""));
        put(&db, &key("odd", "3"), &record(Some("waiting"), None, ""));
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("open"), id("odd")]),
            Err(Unavailable::Drift(Drift::Status))
        );
        // A settled record's drift sticks with its chat (it is not read again).
        put(&db, &key("open", "4"), r#"{"bubbleV5":{"tool":"x"}}"#);
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("open")]),
            Err(Unavailable::Drift(Drift::Fields))
        );
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("open")]),
            Err(Unavailable::Drift(Drift::Fields))
        );
        assert_eq!(watch.chats[&id("open")].settled.len(), 1);
    }

    #[test]
    fn a_desktop_chat_with_no_entries_for_30s_is_key_drift() {
        let dir = TestDir::new("cq-keys");
        let db = dir.path().join("state.vscdb");
        put(&db, "composerData:desk", r#"{"name":"x"}"#);
        put(&db, "bubbleV2:desk:b1", &record(Some("pending"), None, ""));
        let mut watch = QuestionWatch::new(db.clone());
        assert_eq!(
            watch.poll(&[id("desk")]),
            reading(&[], false),
            "inside the grace"
        );
        let chat = watch.chats.get_mut(&id("desk")).unwrap();
        chat.no_entries_since = Instant::now().checked_sub(NO_ENTRIES_GRACE);
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("desk")]),
            Err(Unavailable::Drift(Drift::Keys))
        );
        put(&db, "bubbleId:desk:b1", "{}");
        watch.gate = None;
        assert_eq!(
            watch.poll(&[id("desk")]),
            reading(&[], false),
            "an entry under the known key ends it"
        );
    }

    #[test]
    fn missing_garbage_and_a_missing_table() {
        let dir = TestDir::new("cq-bad");
        let db = dir.path().join("state.vscdb");
        let live = [id("live")];
        let mut watch = QuestionWatch::new(db.clone());
        assert_eq!(watch.poll(&live), Err(Unavailable::Missing));
        assert_eq!(probe(&db, &live), Err(Unavailable::Missing));
        std::fs::write(&db, b"this is not a database at all, not even close....").unwrap();
        assert_eq!(watch.poll(&live), Err(Unavailable::Unreadable));
        assert_eq!(probe(&db, &live), Err(Unavailable::Unreadable));
        std::fs::remove_file(&db).unwrap();
        Connection::open(&db)
            .unwrap()
            .execute("create table cursorDiskKV2 (k)", [])
            .unwrap();
        assert_eq!(watch.poll(&live), Err(Unavailable::Drift(Drift::NoTable)));
        assert_eq!(probe(&db, &[]), Err(Unavailable::Drift(Drift::NoTable)));
        put(&db, &key("live", "1"), &record(Some("pending"), None, ""));
        assert_eq!(
            watch.poll(&live),
            reading(&["live"], true),
            "recovers once readable"
        );
        assert_eq!(probe(&db, &live), Ok(()));
        put(
            &db,
            &key("live", "2"),
            &record(Some("pending"), Some("new-state"), ""),
        );
        assert_eq!(probe(&db, &live), Err(Unavailable::Drift(Drift::Status)));
    }

    #[test]
    fn an_unchanged_database_is_not_read_again() {
        let dir = TestDir::new("cq-gate");
        let db = dir.path().join("state.vscdb");
        put(&db, &key("live", "1"), &record(Some("pending"), None, ""));
        let mut watch = QuestionWatch::new(db.clone());
        assert_eq!(watch.poll(&[id("live")]), reading(&["live"], true));
        // Closed behind the watch's back with the size and mtime put back: the gate holds the old answer.
        let stamp = std::fs::metadata(&db).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "update cursorDiskKV set value = ?1",
            [record(Some("cancelled"), None, "").as_str()],
        )
        .unwrap();
        drop(conn);
        assert_eq!(std::fs::metadata(&db).unwrap().len(), stamp.len());
        std::fs::File::options()
            .write(true)
            .open(&db)
            .unwrap()
            .set_modified(stamp.modified().unwrap())
            .unwrap();
        assert_eq!(watch.poll(&[id("live")]), reading(&["live"], true));
        watch.gate = None;
        assert_eq!(watch.poll(&[id("live")]), reading(&[], true));
    }

    #[cfg(unix)] // Windows: the Cursor app's macOS/Linux install layout, not built yet
    #[test]
    fn the_version_comes_from_the_apps_plist() {
        let dir = TestDir::new("cq-ver");
        let home = dir.path().to_string_lossy().into_owned();
        let env = |k: &str| (k == "HOME").then(|| home.clone());
        let plist = dir
            .path()
            .join("Applications/Cursor.app/Contents/Info.plist");
        std::fs::create_dir_all(plist.parent().unwrap()).unwrap();
        std::fs::write(
            &plist,
            "<dict>\n\t<key>CFBundleShortVersionString</key>\n\t<string>3.33.7</string>\n</dict>",
        )
        .unwrap();
        let installed = ["/Applications/Cursor.app", "/Applications/Grok Build.app"];
        if !installed.iter().any(|app| Path::new(app).exists()) {
            assert_eq!(cursor_version(&env).as_deref(), Some("3.33.7"));
            std::fs::write(
                &plist,
                "<key>CFBundleShortVersionString</key><string>$(rm -rf)</string>",
            )
            .unwrap();
            assert_eq!(cursor_version(&env), None);

            let renamed = dir.path().join("Applications/Grok Build.app/Contents");
            std::fs::create_dir_all(&renamed).unwrap();
            std::fs::write(
                renamed.join("Info.plist"),
                "<key>CFBundleShortVersionString</key><string>3.36.4</string>",
            )
            .unwrap();
            assert_eq!(cursor_version(&env).as_deref(), Some("3.36.4"));
        }
    }

    /// The drift check against a REAL Cursor database (read-only), for a new Cursor version:
    /// `NOMO_CQ_DB=<…/state.vscdb> NOMO_CQ_IDS=<chat id>,<chat id> cargo test real_cursor -- --ignored`.
    #[test]
    #[ignore = "needs a real Cursor database (NOMO_CQ_DB, NOMO_CQ_IDS)"]
    #[expect(
        clippy::print_stderr,
        reason = "a manual check: the verdict is its output"
    )]
    fn real_cursor_database_has_not_drifted() {
        let (Some(db), Some(ids)) = (
            crate::base::paths::process_env("NOMO_CQ_DB"),
            crate::base::paths::process_env("NOMO_CQ_IDS"),
        ) else {
            return;
        };
        let live: Vec<SessionId> = ids.split(',').map(id).collect();
        let result = QuestionWatch::new(PathBuf::from(&db)).poll(&live);
        let version = cursor_version(&crate::base::paths::process_env);
        eprintln!(
            "cursor {version:?}: {result:?}; probe {:?}",
            probe(Path::new(&db), &live)
        );
        assert!(result.is_ok_and(|r| r.asked), "drift, or no question read");
    }
}
