//! Read-only lookups in the agents' own SQLite databases: Cursor's chat name, Antigravity's conversation
//! title and run state, Devin's session title/model/folder and its interactive-rejection trace
//! (`sqliteOne`, `cursorChatTitle`, `antigravityChatTitle`, `antigravityRunStates`, `devinSessionMeta`,
//! `devinRejectedAt` in `core/adapter.ts`). The activity scanner (M8) opens its token databases through
//! the same [`open_read_only`] rules.
//!
//! Today's engine ran the system `sqlite3` binary for these (`-readonly`, a 300 ms timeout, a 64 KiB
//! output cap); this is the built-in SQLite (plan D2) with the same rules: opened read-only, never
//! created, no busy wait (the CLI sets none, so a locked file is an answer, not a stall), a 300 ms budget
//! for the query, the same output cap, and the same answer, `None`, for every failure. Values are bound
//! as parameters rather than spliced, but every id is still checked against the shape the SQL splice
//! needed, so exactly the same ids are looked up.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use crate::agents::title::{TITLE_MAX, truncate_on_word};
use crate::base::json::{LenientStr, from_object_text, js_number_text};
use crate::base::jsstr::{collapse_js_whitespace, js_to_number, js_trim, utf16_prefix};
use crate::base::paths::{EnvLookup, node};

/// The CLI's whole-run timeout, applied here to the query (`CURSOR_TITLE_TIMEOUT_MS`).
pub const QUERY_BUDGET: Duration = Duration::from_millis(300);
/// `maxBuffer` of the single-cell lookups: more output than this was a failure.
pub const ONE_CELL_OUTPUT_MAX: usize = 65_536;
/// `maxBuffer` of the run-state read (every row of a summaries DB).
pub const RUN_STATES_OUTPUT_MAX: usize = 1_048_576;

/// What a failed read-only open may fall back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Nothing: a failure is `None`. Cursor's `state.vscdb` can be hundreds of MB and must never be
    /// copied inside a hook.
    None,
    /// A WAL database whose `-shm` is absent cannot be opened read-only ("unable to open database file",
    /// Antigravity's CLI summaries DB between sessions, Devin's sessions.db while Devin holds it). Read a
    /// private COPY of the db and its `-wal` (no `-shm`: the copy rebuilds its index from the WAL), then,
    /// last, the original opened `immutable=1` (which skips the WAL, where an app Stop's IDLE lives,
    /// NOM-96). The original is never opened for writing.
    CopyThenImmutable,
}

#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("sqlite: output over the cap")]
    TooLarge,
}

/// Open `db` read-only the way the CLI's `-readonly` did: never creates the file, no busy wait, and an
/// interrupt once `budget` has passed (checked every 1,000 VM steps). URI names only when `uri` (the
/// immutable read).
///
/// # Errors
///
/// SQLite's open error.
pub fn open_read_only(db: &Path, budget: Duration, uri: bool) -> rusqlite::Result<Connection> {
    if !uri && wal_without_shm(db) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some("WAL database without -shm (read-only)".to_owned()),
        ));
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if uri {
        flags |= OpenFlags::SQLITE_OPEN_URI;
    }
    let mut conn = Connection::open_with_flags(db, flags)?;
    limit(&mut conn, budget)?;
    Ok(conn)
}

/// A WAL-mode database (header bytes 18 and 19 both 2) with no `-shm` beside it. The system `sqlite3
/// -readonly` the TypeScript engine ran refuses such a file ("unable to open database file"), where the
/// bundled library would read the main file and miss the WAL: refused here the same way, so Cursor gets
/// no title and Antigravity/Devin read their private copy (db + wal) as before.
fn wal_without_shm(db: &Path) -> bool {
    use std::io::Read as _;
    let mut header = [0u8; 20];
    let is_wal = std::fs::File::open(db)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok_and(|()| header.get(18..20) == Some(&[2, 2]));
    is_wal && !with_suffix(db, "-shm").exists()
}

/// A private copy is opened read-write (it is ours), as the CLI ran on it.
fn open_copy(db: &Path, budget: Duration) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    limit(&mut conn, budget)?;
    Ok(conn)
}

fn limit(conn: &mut Connection, budget: Duration) -> rusqlite::Result<()> {
    // rusqlite installs a 5 s busy handler by default; the CLI has none.
    conn.busy_timeout(Duration::ZERO)?;
    let deadline = Instant::now() + budget;
    conn.progress_handler(1000, Some(move || Instant::now() >= deadline))
}

/// A cell as the CLI's list mode printed it: text as is, integers in decimal, reals through `%!.15g`
/// (15 significant digits; every reader of a numeric cell takes its number), NULL as nothing.
fn cell_text(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(r) => {
            let rounded: f64 = format!("{r:.14e}").parse().unwrap_or(r);
            js_number_text(rounded)
        }
        ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
    }
}

/// Every row's columns as the CLI's list output (`separator` between columns, a line per row), capped.
fn query_text(
    conn: &Connection,
    sql: &str,
    params: &[&str],
    separator: &str,
    cap: usize,
) -> Result<String, ReadError> {
    let mut stmt = conn.prepare(sql)?;
    let columns = stmt.column_count();
    let mut rows = stmt.query(rusqlite::params_from_iter(params.iter()))?;
    let mut out = String::new();
    while let Some(row) = rows.next()? {
        for i in 0..columns {
            if i > 0 {
                out.push_str(separator);
            }
            out.push_str(&cell_text(row.get_ref(i)?));
        }
        out.push('\n');
        if out.len() > cap {
            return Err(ReadError::TooLarge);
        }
    }
    Ok(out)
}

/// `file:<each path segment percent-encoded>?immutable=1`, as `encodeURIComponent` spelled it.
pub(crate) fn immutable_uri(db: &Path) -> PathBuf {
    let text = db.to_string_lossy();
    let encoded: Vec<String> = text.split('/').map(encode_uri_component).collect();
    PathBuf::from(format!("file:{}?immutable=1", encoded.join("/")))
}

/// JavaScript's `encodeURIComponent`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as UTF-8 `%XX`.
fn encode_uri_component(segment: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// A private directory under the system temp dir (`mkdtemp(tmpdir()/<prefix>XXXXXX)`, mode 0700),
/// removed with everything in it when dropped.
#[derive(Debug)]
struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    fn create(prefix: &str) -> std::io::Result<Self> {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        for _ in 0..8 {
            let mut bytes = [0u8; 6];
            getrandom::getrandom(&mut bytes)
                .map_err(|_| std::io::Error::other("no OS randomness"))?;
            let suffix: String = bytes
                .iter()
                .filter_map(|b| ALPHABET.get(usize::from(*b) % ALPHABET.len()))
                .map(|b| char::from(*b))
                .collect();
            let path = std::env::temp_dir().join(format!("{prefix}{suffix}"));
            match crate::base::fsx::create_dir_mode(&path, 0o700) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("no free temp dir name"))
    }

    /// Copy `db` and its `-wal` (never a `-shm`) in as `c.db` / `c.db-wal`; the copy's path.
    fn copy_in(&self, db: &Path) -> std::io::Result<PathBuf> {
        let target = self.0.join("c.db");
        std::fs::copy(db, &target)?;
        let wal = with_suffix(db, "-wal");
        if wal.exists() {
            std::fs::copy(&wal, with_suffix(&target, "-wal"))?;
        }
        Ok(target)
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        // Nothing to do on failure: the dir is private (0700) and the OS clears its temp dir.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The output of a one-cell query, whitespace-collapsed and trimmed; `None` on any failure, an empty
/// result, or a database file that does not exist (`sqliteOne`).
pub fn query_one_cell(db: &Path, sql: &str, params: &[&str], fallback: Fallback) -> Option<String> {
    if !db.exists() {
        return None;
    }
    let read = |conn: rusqlite::Result<Connection>| -> Result<String, ReadError> {
        query_text(&conn?, sql, params, "|", ONE_CELL_OUTPUT_MAX)
    };
    let out = match read(open_read_only(db, QUERY_BUDGET, false)) {
        Ok(out) => out,
        Err(_) if fallback == Fallback::None => return None,
        Err(_) => {
            let from_copy = PrivateTempDir::create("nomo-sql-")
                .and_then(|tmp| {
                    let copy = tmp.copy_in(db)?;
                    Ok((tmp, copy))
                })
                .ok()
                .and_then(|(_tmp, copy)| read(open_copy(&copy, QUERY_BUDGET)).ok());
            match from_copy {
                Some(out) => out,
                None => read(open_read_only(&immutable_uri(db), QUERY_BUDGET, true)).ok()?,
            }
        }
    };
    let collapsed = collapse_js_whitespace(&out);
    let cleaned = js_trim(&collapsed);
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// A one-cell title, capped like every generated title (`sqliteOneTitle`).
fn query_title(db: &Path, sql: &str, params: &[&str], fallback: Fallback) -> Option<String> {
    query_one_cell(db, sql, params, fallback).map(|t| truncate_on_word(&t, TITLE_MAX).into_owned())
}

/// `^[A-Za-z0-9_-]{1,128}$`: the ids the SQL splice accepted (no `.`, unlike the file-name rule).
pub fn sql_safe_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `^[A-Za-z0-9-]{1,128}$`: Antigravity's UUID-shaped ids.
fn agy_sql_safe_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `${process.env.HOME ?? ""}`.
fn home_or_empty(env: &impl EnvLookup) -> String {
    env("HOME").unwrap_or_default()
}

// ── Cursor ──────────────────────────────────────────────────────────────────────────────────────

/// Where the Cursor DESKTOP app keeps its global state (VS Code's user-data layout).
pub fn cursor_state_db(env: &impl EnvLookup) -> PathBuf {
    let home = home_or_empty(env);
    let data = if cfg!(target_os = "macos") {
        format!("{home}/Library/Application Support")
    } else {
        env("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| format!("{home}/.config"))
    };
    PathBuf::from(format!("{data}/Cursor/User/globalStorage/state.vscdb"))
}

/// The name Cursor gave a chat, or `None` (every caller then keeps the first-prompt title). Verified on
/// Cursor 3.24: table `cursorDiskKV`, key `composerData:<id>` where `<id>` IS the hooks'
/// `conversation_id`, a JSON value with a string `name`. One exact-key probe; only `name` leaves SQLite,
/// so the chat's content never enters this process. Never copied (see [`Fallback::None`]).
pub fn cursor_chat_title(session_id: &str, db: &Path) -> Option<String> {
    if !sql_safe_id(session_id) {
        return None;
    }
    let key = format!("composerData:{session_id}");
    query_title(
        db,
        "select case when json_type(cast(value as text),'$.name')='text' then json_extract(cast(value as text),'$.name') end from cursorDiskKV where key=?1",
        &[&key],
        Fallback::None,
    )
}

// ── Antigravity ─────────────────────────────────────────────────────────────────────────────────

/// Antigravity's per-surface data dirs: the desktop app/IDE writes `~/.gemini/antigravity`, the `agy` CLI
/// `~/.gemini/antigravity-cli`. Each holds its own `conversation_summaries.db` and `brain/<id>/…`.
pub fn antigravity_data_dirs(env: &impl EnvLookup) -> [String; 2] {
    let home = home_or_empty(env);
    [
        format!("{home}/.gemini/antigravity"),
        format!("{home}/.gemini/antigravity-cli"),
    ]
}

/// The data dir a conversation lives in, from its transcript path (`<dir>/brain/<id>/…`), only when that
/// is one of the two known dirs, so a stdin-supplied path never points a lookup anywhere else. Normalised
/// first: `<dir>/brain/../../../x` must not pass the prefix check and then read `x`.
pub fn antigravity_data_dir_for(
    transcript_path: Option<&str>,
    env: &impl EnvLookup,
) -> Option<String> {
    let path = transcript_path.filter(|p| node::is_absolute(p))?;
    let normalized = node::resolve("/", path);
    let i = normalized.find("/brain/").filter(|i| *i > 0)?;
    let dir = normalized.get(..i)?;
    antigravity_data_dirs(env)
        .into_iter()
        .find(|known| known == dir)
}

/// The summaries DBs to try: the transcript's own, else both.
pub fn antigravity_summaries_dbs(
    transcript_path: Option<&str>,
    env: &impl EnvLookup,
) -> Vec<PathBuf> {
    let dirs = match antigravity_data_dir_for(transcript_path, env) {
        Some(dir) => vec![dir],
        None => antigravity_data_dirs(env).to_vec(),
    };
    dirs.into_iter()
        .map(|d| PathBuf::from(format!("{d}/conversation_summaries.db")))
        .collect()
}

/// The title Antigravity gave a conversation (column `title`, there once the first turn completes), or
/// `None`. One primary-key probe per database; the first database with a title wins.
pub fn antigravity_chat_title(
    session_id: &str,
    transcript_path: Option<&str>,
    env: &impl EnvLookup,
) -> Option<String> {
    if !agy_sql_safe_id(session_id) {
        return None;
    }
    antigravity_summaries_dbs(transcript_path, env)
        .iter()
        .find_map(|db| {
            query_title(
                db,
                "select title from conversation_summaries where conversation_id=?1",
                &[session_id],
                Fallback::CopyThenImmutable,
            )
        })
}

/// One conversation's run state as Antigravity recorded it (`CASCADE_RUN_STATUS_IDLE` / `_RUNNING`).
/// Antigravity writes IDLE even when a turn ends with no hook event, which the helper's settle keys on.
#[derive(Debug, Clone, PartialEq)]
pub struct AntigravityRunState {
    pub status: String,
    /// Epoch ms; absent when unparseable or the column is missing.
    pub last_modified_ms: Option<f64>,
    pub last_user_input_ms: Option<f64>,
    /// The row's own `not_fully_idle`, only when it read exactly `0` or `1`.
    pub not_fully_idle: Option<bool>,
}

/// One summaries DB's rows, the file-stat key of the copy they came from, and when that key was last
/// confirmed current (`read_at` is never older than the read itself). The helper keeps one per database
/// path (two at most: the app's and the CLI's), so the cache is bounded by construction.
#[derive(Debug, Clone)]
pub struct RunStateSnapshot {
    key: String,
    pub read_at: f64,
    pub rows: HashMap<String, AntigravityRunState>,
}

/// `<mtimeMs>:<size>|<wal mtimeMs or ->:<wal size or ->`: the change detector that skips the copy.
fn stat_key(db: &Path) -> Option<String> {
    fn ms(m: &std::fs::Metadata) -> Option<String> {
        let d = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(js_number_text(d.as_secs_f64() * 1000.0))
    }
    let main = std::fs::metadata(db).ok()?;
    let wal = std::fs::metadata(with_suffix(db, "-wal")).ok();
    Some(format!(
        "{}:{}|{}:{}",
        ms(&main)?,
        main.len(),
        wal.as_ref().and_then(ms).unwrap_or_else(|| "-".to_owned()),
        wal.as_ref()
            .map_or_else(|| "-".to_owned(), |w| w.len().to_string()),
    ))
}

/// `coalesce(cast((julianday(col) - 2440587.5) * 86400000 as integer), '')`: a datetime column in ms.
fn ms_sql(col: &str) -> String {
    format!("coalesce(cast((julianday({col}) - 2440587.5) * 86400000 as integer), '')")
}

/// Every row of one summaries DB, read from a private temp copy of db + wal (the desktop app keeps its
/// latest status in the WAL while it holds the DB open; the original is never opened at all). `cached` is
/// the previous snapshot of the same DB: while neither file's mtime/size moved it comes back with
/// `read_at` refreshed and no copy is made.
pub fn antigravity_run_states(
    db: &Path,
    now: f64,
    cached: Option<RunStateSnapshot>,
) -> Option<RunStateSnapshot> {
    let key = stat_key(db)?;
    if let Some(mut snap) = cached.filter(|c| c.key == key) {
        snap.read_at = now;
        return Some(snap);
    }
    let tmp = PrivateTempDir::create("nomo-agy-").ok()?;
    let copy = tmp.copy_in(db).ok()?;
    let conn = open_copy(&copy, QUERY_BUDGET).ok()?;
    let query = |cols: &str| {
        let sql = format!(
            "select conversation_id, status, {}, {cols} from conversation_summaries",
            ms_sql("last_modified_time")
        );
        query_text(&conn, &sql, &[], "\t", RUN_STATES_OUTPUT_MAX)
    };
    // An older schema without the newer columns still yields status + time.
    let newer = format!("{}, not_fully_idle", ms_sql("last_user_input_time"));
    let out = query(&newer).or_else(|_| query("'', ''")).ok()?;
    let rows = run_state_rows(&out);
    Some(RunStateSnapshot {
        key,
        read_at: now,
        rows,
    })
}

/// The run-state query's output (tab-separated, a line per conversation) → rows by conversation id. The
/// values are the agent's data (untrusted); a line without an id is skipped.
pub fn run_state_rows(out: &str) -> HashMap<String, AntigravityRunState> {
    let mut rows = HashMap::new();
    for line in out.split('\n') {
        let mut cols = line.split('\t');
        let Some(id) = cols.next().filter(|id| !id.is_empty()) else {
            continue;
        };
        let status = cols.next().unwrap_or("").to_owned();
        let num = |v: Option<&str>| {
            v.filter(|s| !s.is_empty())
                .map(js_to_number)
                .filter(|n| n.is_finite())
        };
        let last_modified_ms = num(cols.next());
        let last_user_input_ms = num(cols.next());
        let not_fully_idle = match cols.next() {
            Some("0") => Some(false),
            Some("1") => Some(true),
            _ => None,
        };
        rows.insert(
            id.to_owned(),
            AntigravityRunState {
                status,
                last_modified_ms,
                last_user_input_ms,
                not_fully_idle,
            },
        );
    }
    rows
}

// ── Devin ───────────────────────────────────────────────────────────────────────────────────────

/// Devin's local session store: `sessions.id` IS the hooks' `session_id`. `HOME`, not `XDG_DATA_HOME`.
pub fn devin_sessions_db(env: &impl EnvLookup) -> PathBuf {
    PathBuf::from(format!(
        "{}/.local/share/devin/cli/sessions.db",
        home_or_empty(env)
    ))
}

/// Devin's own title / model / working directory for a session; each only when non-blank.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevinSessionMeta {
    pub title: Option<String>,
    pub model: Option<String>,
    pub cwd: Option<String>,
}

/// One read-only query of `sessions.db` (copy fallback: the DB lives in its WAL while Devin holds it).
/// Until its AI title lands Devin stores the first prompt cut at 77 chars + `...`, worse than our own
/// word-cut prompt title, so that placeholder is no title. Any failure is the empty meta.
pub fn devin_session_meta(session_id: &str, db: &Path) -> DevinSessionMeta {
    if !sql_safe_id(session_id) {
        return DevinSessionMeta::default();
    }
    query_one_cell(
        db,
        "select json_object('t',title,'m',model,'w',working_directory) from sessions where id=?1",
        &[session_id],
        Fallback::CopyThenImmutable,
    )
    .map_or_else(DevinSessionMeta::default, |cell| {
        devin_meta_from_cell(&cell)
    })
}

/// The `json_object('t',title,'m',model,'w',working_directory)` cell → the meta. The cell is the agent's
/// data (untrusted): parsed leniently, any malformed shape is the empty meta.
pub fn devin_meta_from_cell(cell: &str) -> DevinSessionMeta {
    fn s<'v>(v: &'v LenientStr<'_>) -> Option<&'v str> {
        v.get().map(js_trim).filter(|t| !t.is_empty())
    }
    #[derive(serde::Deserialize)]
    struct Row<'a> {
        #[serde(borrow, default)]
        t: LenientStr<'a>,
        #[serde(borrow, default)]
        m: LenientStr<'a>,
        #[serde(borrow, default)]
        w: LenientStr<'a>,
    }
    let mut scratch = None;
    let Some(row) = from_object_text::<Row<'_>>(cell, &mut scratch) else {
        return DevinSessionMeta::default();
    };
    let title = s(&row.t).filter(|t| !t.ends_with("..."));
    DevinSessionMeta {
        title: title.map(|t| truncate_on_word(&collapse_js_whitespace(t), TITLE_MAX).into_owned()),
        model: s(&row.m).map(|m| utf16_prefix(m, 80).into_owned()),
        cwd: s(&row.w).map(str::to_owned),
    }
}

/// When (epoch SECONDS) the user REJECTED a tool at Devin's own permission prompt, if that rejection is
/// still the head of the session's main chain (the turn ended there: Devin fires no Stop after it, field
/// case lumbar-accordion, devin 3000.12.17). Only the plain rejection text with `interactive: true`
/// counts: a hook's block is `interactive: false`, and after "…rejected by the user: <feedback>" the model
/// may reply. Any failure is `None`.
pub fn devin_rejected_at(session_id: &str, db: &Path) -> Option<f64> {
    if !sql_safe_id(session_id) {
        return None;
    }
    let cell = query_one_cell(
        db,
        "select m.created_at from sessions s join message_nodes m on m.session_id=s.id and m.node_id=s.main_chain_id \
         where s.id=?1 and json_extract(m.chat_message,'$.role')='tool' \
         and json_extract(m.chat_message,'$.content')='Tool execution was rejected by the user' \
         and json_extract(m.chat_message,'$.metadata.extensions.\"chisel/tool_failure\".reason.Rejected.interactive')=1",
        &[session_id],
        Fallback::CopyThenImmutable,
    )?;
    let at = js_to_number(&cell);
    at.is_finite().then_some(at)
}

// ── the activity scanner's databases ────────────────────────────────────────────────────────────

/// A cell as the TypeScript scanner's `bun:sqlite` returned it: an integer is a JavaScript number, text
/// is decoded with replacement characters, a blob is a `Uint8Array`.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    fn from_ref(v: ValueRef<'_>) -> SqlValue {
        match v {
            ValueRef::Null => SqlValue::Null,
            ValueRef::Integer(i) => SqlValue::Integer(i),
            ValueRef::Real(r) => SqlValue::Real(r),
            ValueRef::Text(t) => SqlValue::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => SqlValue::Blob(b.to_vec()),
        }
    }

    /// `x == null`.
    pub fn is_nullish(&self) -> bool {
        matches!(self, SqlValue::Null)
    }

    /// The JavaScript number an integer cell became.
    #[expect(
        clippy::cast_precision_loss,
        reason = "deliberate: bun:sqlite returns an integer cell as a JavaScript number (an f64)"
    )]
    fn int_as_js(i: i64) -> f64 {
        i as f64
    }

    /// `String(x)` / `${x}`.
    pub fn template(&self) -> Cow<'_, str> {
        match self {
            SqlValue::Null => Cow::Borrowed("null"),
            SqlValue::Integer(i) => Cow::Owned(js_number_text(Self::int_as_js(*i))),
            SqlValue::Real(r) => Cow::Owned(js_number_text(*r)),
            SqlValue::Text(t) => Cow::Borrowed(t),
            SqlValue::Blob(b) => {
                Cow::Owned(b.iter().map(u8::to_string).collect::<Vec<_>>().join(","))
            }
        }
    }

    /// `Number(x)`.
    pub fn to_number(&self) -> f64 {
        match self {
            SqlValue::Null => 0.0,
            SqlValue::Integer(i) => Self::int_as_js(*i),
            SqlValue::Real(r) => *r,
            SqlValue::Text(t) => js_to_number(t),
            SqlValue::Blob(_) => js_to_number(&self.template()),
        }
    }

    /// `typeof x === "number" ? x : NaN`.
    pub fn as_num(&self) -> Option<f64> {
        match self {
            SqlValue::Integer(i) => Some(Self::int_as_js(*i)),
            SqlValue::Real(r) => Some(*r),
            _ => None,
        }
    }

    /// The scanner's `num()`: a finite number above 0, else 0.
    pub fn num(&self) -> f64 {
        self.as_num()
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(0.0)
    }

    /// `typeof x === "string" ? x : undefined`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            SqlValue::Text(t) => Some(t),
            _ => None,
        }
    }

    /// JavaScript truthiness.
    pub fn truthy(&self) -> bool {
        match self {
            SqlValue::Null => false,
            SqlValue::Text(t) => !t.is_empty(),
            SqlValue::Integer(i) => *i != 0,
            SqlValue::Real(r) => *r != 0.0 && !r.is_nan(),
            SqlValue::Blob(_) => true,
        }
    }

    /// The value used directly as an event's session id: `addEvent` counts a session only when the id
    /// is truthy, so a falsy cell is no session (D52: a non-text id counts by its printed form).
    pub fn as_session(&self) -> Cow<'_, str> {
        if self.truthy() {
            self.template()
        } else {
            Cow::Borrowed("")
        }
    }
}

/// One of the scanner's token databases (Codex's `state_5.sqlite` / `thread_history_1.sqlite`,
/// OpenCode's `opencode.db`, Devin's `sessions.db`, Antigravity's conversation dbs), opened the way
/// `openReadOnly` in `core/activity.ts` did: read-only; with a `-wal` beside it only a plain read-only
/// open (`immutable=1` would read a stale snapshot as if complete); without one, read-only then
/// `immutable=1`; and when the read-only open of a WAL db fails (no `-shm` it may build, a read-only
/// folder: Antigravity's dbs often sit like that), a private copy of db + `-wal`, deleted on close. No
/// busy wait, like `bun:sqlite`, and no time budget, like the scanner's reads always had.
#[derive(Debug)]
pub struct ScanDb {
    conn: Connection,
    /// Dropped after `conn` (field order): the copy is removed once the connection is closed.
    _copy: Option<PrivateTempDir>,
}

impl ScanDb {
    /// `None` when the file does not exist or no open works.
    pub fn open(path: &str) -> Option<ScanDb> {
        let db = Path::new(path);
        if !db.exists() {
            return None;
        }
        let wal = with_suffix(db, "-wal").exists();
        let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if let Some(conn) = Self::checked(Connection::open_with_flags(db, ro)) {
            return Some(ScanDb { conn, _copy: None });
        }
        if !wal {
            let uri = immutable_uri(db);
            let conn = Self::checked(Connection::open_with_flags(
                &uri,
                ro | OpenFlags::SQLITE_OPEN_URI,
            ))?;
            return Some(ScanDb { conn, _copy: None });
        }
        let tmp = PrivateTempDir::create("nomo-ro-").ok()?;
        let copy = tmp.copy_in(db).ok()?;
        let conn = Self::checked(Connection::open_with_flags(
            &copy,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ))?;
        Some(ScanDb {
            conn,
            _copy: Some(tmp),
        })
    }

    /// No busy handler (rusqlite installs 5 s by default; `bun:sqlite` has none), then `select 1`.
    fn checked(conn: rusqlite::Result<Connection>) -> Option<Connection> {
        let conn = conn.ok()?;
        conn.busy_timeout(Duration::ZERO).ok()?;
        conn.query_row("select 1", [], |_| Ok(())).ok()?;
        Some(conn)
    }

    /// Run `sql` with one numeric parameter (or none, `param` NaN) and hand each row to `each`, streamed.
    ///
    /// # Errors
    ///
    /// SQLite's error (no such table, a corrupt page part-way: the rows before it were handed over, D54).
    pub fn rows(
        &self,
        sql: &str,
        param: f64,
        each: &mut dyn FnMut(&[SqlValue]),
    ) -> rusqlite::Result<()> {
        let mut stmt = self.conn.prepare(sql)?;
        let columns = stmt.column_count();
        let mut rows = if param.is_nan() {
            stmt.query([])?
        } else if let Some(i) = crate::base::jsstr::js_exact_integer(param) {
            stmt.query([i])?
        } else {
            stmt.query([param])?
        };
        let mut cells = Vec::with_capacity(columns);
        while let Some(row) = rows.next()? {
            cells.clear();
            for i in 0..columns {
                cells.push(SqlValue::from_ref(row.get_ref(i)?));
            }
            each(&cells);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn make_db(path: &Path, sql: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let c = Connection::open(path).unwrap();
        c.execute_batch(sql).unwrap();
    }

    #[test]
    fn cursor_title_is_read_only_exact_and_capped() {
        let dir = TestDir::new("sqlcursor");
        let db = dir.path().join("state.vscdb");
        assert_eq!(cursor_chat_title("c1", &db), None, "missing db");
        assert!(!db.exists(), "a missing db is never created");
        let long = "word ".repeat(30);
        make_db(
            &db,
            &format!(
                "create table cursorDiskKV (key text unique on conflict replace, value blob);
                 insert into cursorDiskKV values ('composerData:c1', '{{\"name\":\"Flaky  retry\\n fix\",\"text\":\"secret\"}}');
                 insert into cursorDiskKV values ('composerData:c2', '{{\"name\":5}}');
                 insert into cursorDiskKV values ('composerData:c3', 'not json');
                 insert into cursorDiskKV values ('composerData:c4', '{{\"name\":\"{long}\"}}');
                 insert into cursorDiskKV values ('composerData:c5', '{{\"name\":\"   \"}}');"
            ),
        );
        let before = std::fs::read(&db).unwrap();
        assert_eq!(
            cursor_chat_title("c1", &db).as_deref(),
            Some("Flaky retry fix")
        );
        assert_eq!(cursor_chat_title("c2", &db), None, "non-string name");
        assert_eq!(cursor_chat_title("c3", &db), None, "malformed JSON");
        assert_eq!(cursor_chat_title("c5", &db), None, "blank name");
        assert_eq!(
            cursor_chat_title("c4", &db).map(|t| crate::base::jsstr::utf16_len(&t)),
            Some(80)
        );
        assert_eq!(cursor_chat_title("x' or '1'='1", &db), None, "hostile id");
        assert_eq!(
            cursor_chat_title("a.b", &db),
            None,
            "a dot is file-safe, not SQL-safe"
        );
        assert_eq!(std::fs::read(&db).unwrap(), before, "read-only");
    }

    #[cfg(unix)] // Windows: a private 0700 copy folder, not built yet
    #[test]
    fn wal_without_shm_reads_the_copy_and_leaves_the_original() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new("sqlagy");
        let home = dir.path().to_string_lossy().into_owned();
        let env = move |k: &str| (k == "HOME").then(|| home.clone());
        let data = dir.path().join(".gemini/antigravity-cli");
        let src = dir.path().join("src.db");
        let c = Connection::open(&src).unwrap();
        c.execute_batch(
            "pragma journal_mode=wal; pragma wal_autocheckpoint=0;
             create table conversation_summaries (conversation_id text primary key, title text not null default '', status text not null default '', last_modified_time datetime not null);
             pragma wal_checkpoint(truncate);
             insert into conversation_summaries values ('0f1e-2d', 'Sum  the parts', 'CASCADE_RUN_STATUS_IDLE', '2026-11-30 01:02:03+00:00');",
        )
        .unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let db = data.join("conversation_summaries.db");
        std::fs::copy(&src, &db).unwrap();
        std::fs::copy(with_suffix(&src, "-wal"), with_suffix(&db, "-wal")).unwrap();
        drop(c);
        let snapshot = || {
            (
                std::fs::read(&db).unwrap(),
                std::fs::read(with_suffix(&db, "-wal")).unwrap(),
            )
        };
        let before = snapshot();
        let transcript = format!("{}/brain/0f1e-2d/t.jsonl", data.display());

        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555)).unwrap();
        let title = antigravity_chat_title("0f1e-2d", Some(&transcript), &env);
        let snap = antigravity_run_states(&db, 5.0, None);
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(title.as_deref(), Some("Sum the parts"));
        let snap = snap.unwrap();
        let row = &snap.rows["0f1e-2d"];
        assert_eq!(row.status, "CASCADE_RUN_STATUS_IDLE");
        assert_eq!(row.last_modified_ms, Some(1_796_000_523_000.0));
        assert_eq!(
            (row.last_user_input_ms, row.not_fully_idle),
            (None, None),
            "older schema"
        );
        assert_eq!(snapshot(), before);
        assert!(!with_suffix(&db, "-shm").exists());
        // Unchanged files: the cached rows, read_at refreshed, no copy.
        let again = antigravity_run_states(&db, 9.0, Some(snap)).unwrap();
        assert_eq!(again.read_at, 9.0);
        assert_eq!(
            antigravity_chat_title("0f1e.2d", Some(&transcript), &env),
            None
        );
    }

    #[test]
    fn data_dir_comes_only_from_a_known_transcript_path() {
        let env = |k: &str| (k == "HOME").then(|| "/Users/me".to_owned());
        let known = "/Users/me/.gemini/antigravity-cli";
        assert_eq!(
            antigravity_data_dir_for(Some(&format!("{known}/brain/x/t.jsonl")), &env).as_deref(),
            Some(known)
        );
        for bad in [
            "/Users/me/.gemini/antigravity-cli/brain/../../../../etc/brain/x",
            "relative/brain/x",
            "/elsewhere/brain/x",
            "/Users/me/.gemini/antigravity-cli/x",
        ] {
            assert_eq!(antigravity_data_dir_for(Some(bad), &env), None, "{bad}");
        }
        assert_eq!(antigravity_summaries_dbs(None, &env).len(), 2);
    }

    #[test]
    fn devin_meta_and_rejection() {
        let dir = TestDir::new("sqldevin");
        let db = dir.path().join("sessions.db");
        make_db(
            &db,
            "create table sessions (id text primary key, working_directory text, model text, title text, main_chain_id integer);
             create table message_nodes (session_id text, node_id integer, chat_message text, created_at integer);
             insert into sessions values ('brave-otter', '/tmp/w', ' swe-2 ', 'Create hello.txt fi...', 7);
             insert into sessions values ('calm-fox', '  ', '', 'Create  hello.txt file', 7);
             insert into message_nodes values ('brave-otter', 7, '{\"role\":\"tool\",\"content\":\"Tool execution was rejected by the user\",\"metadata\":{\"extensions\":{\"chisel/tool_failure\":{\"reason\":{\"Rejected\":{\"interactive\":true}}}}}}', 1795960990);
             insert into message_nodes values ('calm-fox', 7, '{\"role\":\"tool\",\"content\":\"Tool execution was rejected by the user\",\"metadata\":{\"extensions\":{\"chisel/tool_failure\":{\"reason\":{\"Rejected\":{\"interactive\":false}}}}}}', 1795960990);",
        );
        assert_eq!(
            devin_session_meta("brave-otter", &db),
            DevinSessionMeta {
                title: None,
                model: Some("swe-2".into()),
                cwd: Some("/tmp/w".into())
            }
        );
        assert_eq!(
            devin_session_meta("calm-fox", &db),
            DevinSessionMeta {
                title: Some("Create hello.txt file".into()),
                model: None,
                cwd: None
            }
        );
        assert_eq!(devin_session_meta("x'--", &db), DevinSessionMeta::default());
        assert_eq!(devin_rejected_at("brave-otter", &db), Some(1_795_960_990.0));
        assert_eq!(devin_rejected_at("calm-fox", &db), None);
    }

    /// The open check reaches the private-copy fallback (NOM-265 review item, refuted): preparing even
    /// `select 1` loads the schema, which reads page 1 under a read lock, so a database the plain read-only
    /// open cannot read fails the check there. Here a writer holds the WAL database in exclusive locking
    /// mode, so every other reader is `SQLITE_BUSY`; only the copy of db + `-wal` can yield the rows.
    #[cfg(unix)] // Windows: a private 0700 copy folder, not built yet
    #[test]
    fn a_wal_db_the_read_only_open_cannot_read_is_read_through_the_private_copy() {
        let dir = TestDir::new("sqlwalbusy");
        let db = dir.path().join("w.db");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "pragma locking_mode=exclusive; pragma journal_mode=wal; pragma wal_autocheckpoint=0;
                 create table t (x); insert into t values (1), (2), (3), (4);",
            )
            .unwrap();
        assert!(with_suffix(&db, "-wal").exists());
        // The plain read-only open fails right at its check: `select 1` loads the schema.
        let plain = Connection::open_with_flags(
            &db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        plain.busy_timeout(Duration::ZERO).unwrap();
        let check = plain.query_row("select 1", [], |_| Ok(()));
        assert!(
            matches!(&check, Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::DatabaseBusy),
            "{check:?}"
        );
        drop(plain);
        let scan = ScanDb::open(db.to_str().unwrap());
        let mut seen = Vec::new();
        let read = scan.as_ref().map(|scan| {
            scan.rows("select x from t order by x", f64::NAN, &mut |row| {
                seen.push(row[0].template().into_owned());
            })
        });
        drop(scan);
        drop(writer);
        assert!(matches!(read, Some(Ok(()))), "{read:?}");
        assert_eq!(seen, ["1", "2", "3", "4"]);
    }

    #[test]
    fn uri_and_cells_match_the_cli() {
        assert_eq!(
            immutable_uri(Path::new("/a b/c%d/é.db")),
            PathBuf::from("file:/a%20b/c%25d/%C3%A9.db?immutable=1")
        );
        assert_eq!(
            cell_text(ValueRef::Real(1_795_960_992.123_456_7)),
            "1795960992.12346"
        );
        assert_eq!(cell_text(ValueRef::Real(2.0)), "2");
        assert_eq!(cell_text(ValueRef::Integer(-5)), "-5");
        assert_eq!(cell_text(ValueRef::Null), "");
    }
}
