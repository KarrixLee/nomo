//! Codex rollouts (`.jsonl` and `.jsonl.zst`) and the SQLite backfill for threads whose rollout is gone
//! (`parseCodexLine`, `codexTokenKey`, `readForkKeys`, `readCodex` in `core/activity.ts`).
//!
//! A forked rollout starts with a copy of its parent's token events under its own session id: those are
//! skipped while they match the parent's (`fork`/`skip` below). A subagent's tokens count under its
//! parent's session and its "turns" are not the person's.
//!
//! The Codex app also imports other agents' chats as rollouts, stamped with the import's time: their turns
//! and their zero-usage token events are no Codex work and never count. The file itself is not skipped,
//! because a person can go on with an imported chat.
//!
//! TOKENS come from two rows. Since 0.176 Codex writes a `token_usage_record` for every model request, and
//! still a `token_count` once the request's tools have run. A request is counted once, at its `token_count`
//! and under that row's id (the running total), with the record's numbers when there is one. So a rollout
//! read again, by this engine or an older one, or moved or compressed by Codex, never counts it twice. Only
//! a request whose record no `token_count` follows (compaction: that row has zero usage) counts by its
//! response id.

mod imports;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io;

use serde::Deserialize;

use super::js::{JsObj, JsPrim, num};
use super::scan::{
    Capped, Cursor, LineBuffers, Scan, for_each_line, list_files, scan_file, zstd_reader,
};
use super::sqlite::{ScanDb, SqlValue};
use super::state::{State, h12, push_json_str};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::agents::codex::rollout::is_import_turn;
use crate::agents::title::parse_iso_ms;
use crate::base::json::{LenientNumber, LenientStr, from_object_text, js_number_text};

/// A fork's parent rollout is read at most this far (decompressed); past it the fork counts in full. Real
/// rollouts are a few MB: this only bounds a corrupt or hostile `.zst`.
pub const FORK_PARENT_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Per-rollout parse state, persisted in the cursor so an incremental read mid-file still knows the
/// thread's model, whether it is a subagent (whose "turns" are not the person's), and, for a fork, the
/// thread it was forked from and whether its copied head is still being skipped. An older cursor entry
/// has none of the optional parts (a fork it was already part-way through then counts in full).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexFileState {
    pub sid: String,
    pub m: Option<String>,
    pub sub: bool,
    pub parent: Option<String>,
    pub fork: Option<String>,
    pub skip: bool,
    /// The last usage record, until its `token_count` row comes: a tool can run between the two for longer
    /// than the hour between two scans.
    pub rec: Option<UsageRecord>,
    /// The running total of the last `token_count` with usage. Codex repeats that row, also after the next
    /// request's record: only a new total is that request's row.
    pub total: Option<f64>,
}

/// One model request from a `token_usage_record`, as its event will count it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageRecord {
    /// The event id it counts under when no `token_count` follows: `cx:r:<response id>`.
    pub id: String,
    pub ts: f64,
    pub m: Option<String>,
    pub tokens: Tokens,
}

impl UsageRecord {
    /// `{"id", "ts", "i", "o", "cw", "cr", "r", "m"?}`.
    fn push_json(&self, out: &mut String) {
        out.push_str("{\"id\":");
        push_json_str(out, &self.id);
        let t = &self.tokens;
        for (key, n) in [
            ("ts", self.ts),
            ("i", t.i),
            ("o", t.o),
            ("cw", t.cw),
            ("cr", t.cr),
            ("r", t.r),
        ] {
            let _ = write!(out, ",\"{key}\":{}", js_number_text(n));
        }
        if let Some(m) = &self.m {
            out.push_str(",\"m\":");
            push_json_str(out, m);
        }
        out.push('}');
    }
}

impl CodexFileState {
    pub fn new(sid: &str) -> Self {
        CodexFileState {
            sid: sid.to_owned(),
            ..Self::default()
        }
    }

    /// The file is fed again from its first line: what waits or is compared with its last lines starts over.
    pub fn rewind(&mut self) {
        self.rec = None;
        self.total = None;
    }

    /// The session its events count under: a subagent's is its parent's.
    fn session(&self) -> &str {
        if self.sub {
            self.parent.as_deref().unwrap_or("")
        } else {
            &self.sid
        }
    }

    /// `{"sid", "fork"?, "skip"?:1, "sub"?:1, "parent"?, "m"?, "rec"?, "total"?}`: the order TypeScript writes
    /// for a rollout read from its first line (`session_meta` sets fork/skip then sub/parent, `turn_context`
    /// `m`), then the keys it never had.
    pub fn push_json(&self, out: &mut String) {
        out.push_str("{\"sid\":");
        push_json_str(out, &self.sid);
        if let Some(fork) = &self.fork {
            out.push_str(",\"fork\":");
            push_json_str(out, fork);
        }
        if self.skip {
            out.push_str(",\"skip\":1");
        }
        if self.sub {
            out.push_str(",\"sub\":1");
        }
        if let Some(parent) = &self.parent {
            out.push_str(",\"parent\":");
            push_json_str(out, parent);
        }
        if let Some(m) = &self.m {
            out.push_str(",\"m\":");
            push_json_str(out, m);
        }
        if let Some(rec) = &self.rec {
            out.push_str(",\"rec\":");
            rec.push_json(out);
        }
        if let Some(total) = self.total {
            let _ = write!(out, ",\"total\":{}", js_number_text(total));
        }
        out.push('}');
    }
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: LenientStr<'a>,
    #[serde(borrow, default)]
    timestamp: JsPrim<'a>,
    #[serde(borrow, default)]
    payload: JsObj<Payload<'a>>,
}

#[derive(Deserialize, Default)]
struct Payload<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: LenientStr<'a>,
    #[serde(borrow, default)]
    forked_from_id: LenientStr<'a>,
    #[serde(borrow, default)]
    source: JsObj<Source<'a>>,
    #[serde(borrow, default)]
    model: LenientStr<'a>,
    #[serde(borrow, default)]
    turn_id: JsPrim<'a>,
    #[serde(borrow, default)]
    info: JsObj<Info<'a>>,
    #[serde(borrow, default)]
    thread_id: LenientStr<'a>,
    #[serde(borrow, default)]
    response_id: LenientStr<'a>,
    #[serde(borrow, default)]
    usage: JsObj<Usage<'a>>,
}

#[derive(Deserialize, Default)]
struct Source<'a> {
    #[serde(borrow, default)]
    subagent: JsObj<Subagent<'a>>,
}

#[derive(Deserialize, Default)]
struct Subagent<'a> {
    #[serde(borrow, default)]
    thread_spawn: JsObj<Spawn<'a>>,
}

#[derive(Deserialize, Default)]
struct Spawn<'a> {
    #[serde(borrow, default)]
    parent_thread_id: LenientStr<'a>,
}

#[derive(Deserialize, Default)]
struct Info<'a> {
    #[serde(borrow, default)]
    last_token_usage: JsObj<Usage<'a>>,
    #[serde(borrow, default)]
    total_token_usage: JsObj<Total<'a>>,
}

#[derive(Deserialize, Default)]
#[expect(clippy::struct_field_names, reason = "the rollout's own field names")]
struct Usage<'a> {
    #[serde(borrow, default)]
    input_tokens: JsPrim<'a>,
    #[serde(borrow, default)]
    cached_input_tokens: JsPrim<'a>,
    #[serde(borrow, default)]
    output_tokens: JsPrim<'a>,
    #[serde(default)]
    reasoning_output_tokens: LenientNumber,
    #[serde(default)]
    cache_write_input_tokens: LenientNumber,
}

impl Usage<'_> {
    /// Input or output was used.
    fn any(&self) -> bool {
        self.input_tokens.num() + self.output_tokens.num() != 0.0
    }

    fn tokens(&self) -> Tokens {
        let cached = self.cached_input_tokens.num();
        let r = num(self.reasoning_output_tokens);
        Tokens {
            i: (self.input_tokens.num() - cached).max(0.0),
            o: (self.output_tokens.num() - r).max(0.0),
            cw: num(self.cache_write_input_tokens),
            cr: cached,
            r,
        }
    }
}

#[derive(Deserialize, Default)]
struct Total<'a> {
    #[serde(borrow, default)]
    total_tokens: JsPrim<'a>,
}

/// The longest response id or model name kept: both are copied into the cursor file, and real ones are far
/// shorter.
const NAME_MAX_BYTES: usize = 200;

/// `name`, unless it is longer than any real one.
fn short(name: &str) -> Option<&str> {
    (name.len() <= NAME_MAX_BYTES).then_some(name)
}

const UNDEFINED: JsPrim<'static> = JsPrim::Undefined;

/// `codexTokenKey(info)`: a `token_count` event's identity for fork matching, the cumulative total and this
/// turn's in/cached/out, each as `${value}` prints it.
fn token_key(info: Option<&Info<'_>>) -> String {
    let last = info.and_then(|i| i.last_token_usage.get());
    let total = info
        .and_then(|i| i.total_token_usage.get())
        .map_or(&UNDEFINED, |t| &t.total_tokens);
    let (input, cached, output) = last.map_or((&UNDEFINED, &UNDEFINED, &UNDEFINED), |l| {
        (&l.input_tokens, &l.cached_input_tokens, &l.output_tokens)
    });
    format!(
        "{}|{}|{}|{}",
        total.template(),
        input.template(),
        cached.template(),
        output.template()
    )
}

/// A rollout's `session_meta`: a fork names its parent (and starts skipping the copied head), a
/// subagent its parent thread.
fn session_meta(p: &Payload<'_>, st: &mut CodexFileState) {
    if let Some(fork) = p.forked_from_id.non_empty()
        && st.fork.is_none()
    {
        st.fork = Some(fork.to_owned());
        st.skip = true;
    }
    if let Some(src) = p.source.get()
        && p.source.truthy
        && src.subagent.truthy
    {
        st.sub = true;
        if let Some(parent) = src
            .subagent
            .get()
            .and_then(|s| s.thread_spawn.get())
            .and_then(|t| t.parent_thread_id.get())
        {
            st.parent = Some(parent.to_owned());
        }
    }
}

/// `parseCodexLine`. `fork_keys(id)` is the token-key set of thread `id`'s rollout, or `None` when it
/// cannot be read (the fork then counts in full). A token event with no input and no output is no work and
/// is always dropped. While `skip` lasts, so is one matching the parent; the first that does not ends the
/// skip for good.
#[expect(clippy::implicit_hasher, reason = "one caller, the std hasher")]
pub fn parse_codex_line<'a, 'k>(
    line: &'a str,
    st: &'a mut CodexFileState,
    fork_keys: &dyn Fn(&str) -> Option<&'k HashSet<String>>,
) -> Option<Event<'a>> {
    if !line.contains("\"session_meta\"")
        && !line.contains("\"turn_context\"")
        && !line.contains("\"task_started\"")
        && !line.contains("\"token_count\"")
    {
        return None;
    }
    let mut scratch = None;
    let o = from_object_text::<Line<'_>>(line, &mut scratch)?;
    let p = o.payload.get()?;
    match o.ty.get() {
        Some("session_meta") => {
            session_meta(p, st);
            return None;
        }
        Some("turn_context") => {
            if let Some(m) = p.model.get() {
                st.m = short(m).map(str::to_owned);
            }
            return None;
        }
        Some("event_msg") => {}
        _ => return None,
    }
    // D52: only a string timestamp in the ECMAScript format is a time.
    let stamp = o.timestamp.as_str()?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact range"
    )]
    let ts = parse_iso_ms(stamp)? as f64;
    match p.ty.get() {
        Some("task_started") if !st.sub && !p.turn_id.as_str().is_some_and(is_import_turn) => {
            let st: &'a CodexFileState = st;
            let id = if p.turn_id.is_nullish() {
                format!("cx:t:{}:{stamp}", st.sid)
            } else {
                format!("cx:t:{}", p.turn_id.template())
            };
            Some(Event {
                ts,
                timing: Timing::Own,
                agent: Agent::Codex,
                session_id: Cow::Borrowed(&st.sid),
                kind: Kind::Turn,
                id,
                model: None,
                tokens: None,
            })
        }
        Some("token_count") => {
            let info = p.info.get();
            let last = info.map(|i| &i.last_token_usage);
            let total = info
                .and_then(|i| i.total_token_usage.get())
                .and_then(|t| t.total_tokens.as_num());
            let (Some(last), Some(total)) = (last.filter(|l| l.truthy), total) else {
                return None;
            };
            let usage = last.get();
            // An imported chat carries one such event, with only a running total: it would mark a session
            // and active time at the moment of the import.
            if !usage.is_some_and(Usage::any) {
                return None;
            }
            let repeated = st.total == Some(total);
            st.total = Some(total);
            if st.skip {
                let keys = st.fork.as_deref().and_then(fork_keys);
                if keys.is_some_and(|keys| keys.contains(&token_key(info))) {
                    return None;
                }
                st.skip = false;
            }
            // A repeat is the previous request's row: the waiting record's own is still to come.
            let recorded = if repeated { None } else { st.rec.take() };
            let st: &'a CodexFileState = st;
            Some(Event {
                ts,
                timing: Timing::Own,
                agent: Agent::Codex,
                session_id: Cow::Borrowed(st.session()),
                kind: Kind::Assistant,
                id: format!("cx:u:{}:{}", st.sid, js_number_text(total)),
                model: st.m.as_deref().map(Cow::Borrowed),
                tokens: recorded.map(|r| r.tokens).or(usage.map(Usage::tokens)),
            })
        }
        _ => None,
    }
}

/// The request of a usage record that turned out to have no `token_count` of its own: the next record, a new
/// turn or a zero-usage `token_count` came first. Call it with every line, before [`parse_codex_line`], which
/// takes the record for the `token_count` it belongs to. A record of another thread is not this file's.
pub fn unpaired_record(line: &str, st: &mut CodexFileState) -> Option<Event<'static>> {
    if !line.contains("\"token_usage_record\"")
        && (st.rec.is_none()
            || (!line.contains("\"task_started\"") && !line.contains("\"token_count\"")))
    {
        return None;
    }
    let mut scratch = None;
    let o = from_object_text::<Line<'_>>(line, &mut scratch)?;
    let p = o.payload.get()?;
    let unpaired = match (o.ty.get(), p.ty.get()) {
        (Some("token_usage_record"), _) => {
            let stamp = o.timestamp.as_str()?;
            #[expect(
                clippy::cast_precision_loss,
                reason = "epoch milliseconds are far inside f64's exact range"
            )]
            let ts = parse_iso_ms(stamp)? as f64;
            let usage = p.usage.get().filter(|u| u.any())?;
            if p.thread_id.get() != Some(st.sid.as_str()) {
                return None;
            }
            let id = p.response_id.non_empty().and_then(short).map_or_else(
                || format!("cx:r:{}:{stamp}", st.sid),
                |response| format!("cx:r:{response}"),
            );
            let before = st.rec.take().filter(|r| r.id != id);
            st.rec = Some(UsageRecord {
                id,
                ts,
                m: p.model
                    .get()
                    .and_then(short)
                    .map(str::to_owned)
                    .or_else(|| st.m.clone()),
                tokens: usage.tokens(),
            });
            before
        }
        (Some("event_msg"), Some("task_started")) => st.rec.take(),
        (Some("event_msg"), Some("token_count")) => {
            let last = p.info.get().map(|i| &i.last_token_usage);
            // Without usage at all it only tells the rate limits, and says nothing about the request.
            let zero = last.and_then(JsObj::get).is_some_and(|u| !u.any());
            if zero { st.rec.take() } else { None }
        }
        _ => None,
    }?;
    Some(Event {
        ts: unpaired.ts,
        timing: Timing::Own,
        agent: Agent::Codex,
        session_id: Cow::Owned(st.session().to_owned()),
        kind: Kind::Assistant,
        id: unpaired.id,
        model: unpaired.m.map(Cow::Owned),
        tokens: Some(unpaired.tokens),
    })
}

/// The requests without a row of their own (compactions) met while a rollout is read from the top, until it is
/// known whether an earlier read passed over them. An engine that did not know records did, and they stay out:
/// a file Codex moves or compresses must not change days already sent.
///
/// Each is decided by the next `token_count` row: when that row was counted before, the earlier read went past
/// the record too; when it is new, the record is new as well.
// ponytail: after the last row nothing tells. The record then goes with that row, so a compaction made since the
// last scan, in a file moved before the next one and with no request after it, is not counted.
#[derive(Default)]
struct Undecided {
    waiting: Vec<Event<'static>>,
    last_row: String,
    read_before: bool,
}

impl Undecided {
    /// The next row, and whether it counted. A repeat of the row before it (Codex repeats rows) says nothing.
    fn row(&mut self, id: String, counted: bool, state: &mut State) {
        if id != self.last_row {
            self.last_row = id;
            self.read_before = !counted;
            self.decide(state);
        }
    }

    fn decide(&mut self, state: &mut State) {
        for ev in self.waiting.drain(..) {
            if !self.read_before {
                state.add_event(&ev);
            }
        }
    }
}

/// Feed every line of one rollout to `take`, STREAMED: never the whole file in memory, never more than
/// `max_bytes` of decompressed text (then an error, after the lines before it).
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "TypeScript's `.endsWith(\".zst\")` was case-sensitive"
)]
fn each_rollout_line(
    path: &str,
    max_bytes: u64,
    bufs: &mut ForkBuffers,
    take: &mut dyn FnMut(&str),
) -> io::Result<()> {
    let file = std::fs::File::open(path)?;
    let ForkBuffers { lines, zstd } = bufs;
    if path.ends_with(".zst") {
        let text = Capped::new(zstd_reader(file, zstd), max_bytes);
        for_each_line(text, true, lines, take)?;
    } else {
        for_each_line(Capped::new(file, max_bytes), true, lines, take)?;
    }
    Ok(())
}

/// `readForkKeys`: the token-key set of one rollout ([`each_rollout_line`]), or `None` when it cannot be read
/// in full.
pub fn read_fork_keys(
    path: &str,
    max_bytes: u64,
    bufs: &mut ForkBuffers,
) -> Option<HashSet<String>> {
    #[derive(Deserialize)]
    struct ForkLine<'a> {
        #[serde(borrow, default)]
        payload: JsObj<ForkPayload<'a>>,
    }
    #[derive(Deserialize, Default)]
    struct ForkPayload<'a> {
        #[serde(borrow, default, rename = "type")]
        ty: LenientStr<'a>,
        #[serde(borrow, default)]
        info: JsObj<Info<'a>>,
    }
    let mut keys = HashSet::new();
    let mut take = |line: &str| {
        if !line.contains("\"token_count\"") {
            return;
        }
        let mut scratch = None;
        if let Some(o) = from_object_text::<ForkLine<'_>>(line, &mut scratch)
            && let Some(p) = o.payload.get()
            && p.ty.get() == Some("token_count")
            && p.info.truthy
        {
            keys.insert(token_key(p.info.get()));
        }
    };
    each_rollout_line(path, max_bytes, bufs, &mut take).ok()?;
    Some(keys)
}

/// The buffers fork-parent reads (and the import clean-up) reuse: their own, because a parent is read while
/// the fork's own file is mid-read with the scan's.
pub struct ForkBuffers {
    lines: LineBuffers,
    zstd: ruzstd::decoding::FrameDecoder,
}

impl Default for ForkBuffers {
    fn default() -> Self {
        ForkBuffers {
            lines: LineBuffers::default(),
            zstd: super::scan::zstd_decoder(),
        }
    }
}

impl std::fmt::Debug for ForkBuffers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ForkBuffers")
    }
}

/// `UUID_RE`: the thread id at the end of a rollout's name (`…<uuid>.jsonl` or `…<uuid>.jsonl.zst`).
fn rollout_uuid(path: &str) -> Option<&str> {
    let base = path.strip_suffix(".zst").unwrap_or(path);
    let stem = base.strip_suffix(".jsonl")?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    let shape = id.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
    });
    shape.then_some(id)
}

/// `/rollout-.*\.jsonl$/` or `/rollout-.*\.jsonl\.zst$/` (Rust always reads zstd, plan 5.6 D4); `.` is
/// any character but a line terminator.
fn is_rollout_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".jsonl")
        .or_else(|| name.strip_suffix(".jsonl.zst"))
    else {
        return false;
    };
    stem.match_indices("rollout-").any(|(at, _)| {
        stem.get(at + 8..)
            .is_some_and(|rest| !rest.contains(['\n', '\r', '\u{2028}', '\u{2029}']))
    })
}

/// `readCodex`: every rollout under `sessions/` and `archived_sessions/`, then the SQLite backfill.
pub fn read_codex(home: &str, cursor: &mut Cursor, scan: &mut Scan<'_>, since_ms: f64) {
    let mut files = list_files(&format!("{home}/sessions"), is_rollout_name);
    files.extend(list_files(
        &format!("{home}/archived_sessions"),
        is_rollout_name,
    ));
    imports::clean(&files, scan);
    let by_id: HashMap<&str, &str> = files
        .iter()
        .filter_map(|f| rollout_uuid(f).map(|id| (id, f.as_str())))
        .collect();
    // Parent key sets, read only when a fork is met (rare) and once per scan, streamed. A fork names its
    // parent on its first line (session_meta), and a mid-file resume already knows it from the cursor.
    let mut parents: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    let mut fork_bufs = ForkBuffers::default();
    let load_parent = |parents: &mut HashMap<String, Option<HashSet<String>>>,
                       bufs: &mut ForkBuffers,
                       id: &str| {
        if !parents.contains_key(id) {
            let keys = by_id
                .get(id)
                .and_then(|f| read_fork_keys(f, FORK_PARENT_MAX_BYTES, bufs));
            parents.insert(id.to_owned(), keys);
        }
    };
    for f in &files {
        if scan.stopping() {
            return;
        }
        let sid = rollout_uuid(f).unwrap_or(f.as_str());
        if let Some(known) = cursor
            .get(f.as_str())
            .and_then(|e| e.cx.as_ref())
            .and_then(|cx| cx.fork.as_deref())
        {
            let known = known.to_owned();
            load_parent(&mut parents, &mut fork_bufs, &known);
        }
        // D4: a thread already counted as `cx:th:<id>` (a TypeScript backfill made while its rollout was
        // unreadable) keeps that row; its rollout's token events would count it twice.
        let backfilled = scan
            .state
            .hot_holds(Agent::Codex, &h12(&format!("cx:th:{sid}")));
        let state = &mut *scan.state;
        let mut undecided = Undecided::default();
        let read = scan_file(f, cursor, &mut scan.bufs, &mut |line, e| {
            let cx = e.cx.get_or_insert_with(|| CodexFileState::new(sid));
            if let Some(ev) = unpaired_record(line, cx)
                && !backfilled
            {
                // The offset is where this read began: only one from the top can meet rows counted before.
                if e.offset == 0.0 {
                    undecided.waiting.push(ev);
                } else {
                    state.add_event(&ev);
                }
            }
            {
                let lookup = |id: &str| parents.get(id).and_then(Option::as_ref);
                if let Some(ev) = parse_codex_line(line, cx, &lookup)
                    && !(backfilled && ev.kind == Kind::Assistant)
                {
                    let counted = state.add_event(&ev);
                    if ev.kind == Kind::Assistant {
                        undecided.row(ev.id, counted, state);
                    }
                }
            }
            if let Some(fork) = cx.fork.as_deref()
                && !parents.contains_key(fork)
            {
                let fork = fork.to_owned();
                load_parent(&mut parents, &mut fork_bufs, &fork);
            }
        });
        if let Ok(n) = read {
            undecided.decide(state);
            scan.progress(n, cursor);
        }
        scan.saw(f.clone());
    }
    backfill(home, scan, since_ms);
}

/// BACKFILL for threads whose rollout cannot be read (deleted or moved): one token event per thread
/// (`tokens_used` is a lifetime total, filed under input, the only split the table keeps) plus its turns
/// (`cx:t` ids, shared with the rollout path, so dedupe covers them). A rollout read EARLIER and gone now
/// already counted its tokens under `cx:u` ids; `tokens_used` equals its last cumulative total, so a hot
/// row holding `cx:u:<id>:<tokens_used>` means it is counted. A thread that used no tokens (an imported chat
/// nobody went on with) adds no event of its own, and imported turns never count.
// ponytail: a rollout read only PART-way before it became unreadable still double-counts that part.
fn backfill(home: &str, scan: &mut Scan<'_>, since_ms: f64) {
    let Some(state_db) = ScanDb::open(&format!("{home}/state_5.sqlite")) else {
        return;
    };
    let since_secs = (since_ms / 1000.0).floor();
    let mut orphans: HashMap<SqlKey, bool> = HashMap::new(); // thread id → is a subagent
    let threads = state_db.rows(
        "select id, rollout_path, created_at, tokens_used, model, source from threads where created_at >= ?",
        since_secs,
        &mut |row: &[SqlValue]| {
            let [id, rollout_path, created_at, tokens_used, model, source] = row else {
                return;
            };
            let path = if rollout_path.is_nullish() {
                String::new()
            } else {
                rollout_path.template().into_owned()
            };
            let base = path.strip_suffix(".zst").unwrap_or(&path);
            if exists(base) || exists(&format!("{base}.zst")) {
                return;
            }
            let sub = !source.is_nullish() && source.template().contains("subagent");
            if let Some(key) = SqlKey::of(id) {
                orphans.insert(key, sub);
            }
            if tokens_used.num() == 0.0 {
                return;
            }
            let id_text = id.template();
            if scan
                .state
                .hot_holds(Agent::Codex, &h12(&format!("cx:u:{id_text}:{}", tokens_used.template())))
            {
                return;
            }
            scan.sink(&Event {
                ts: created_at.to_number() * 1000.0,
                timing: Timing::Guessed, // the thread's start; its tokens are one lifetime total
                agent: Agent::Codex,
                session_id: if sub { Cow::Borrowed("") } else { id.as_session() },
                kind: Kind::Assistant,
                id: format!("cx:th:{id_text}"),
                model: (!model.is_nullish()).then(|| model.template()),
                tokens: Some(Tokens {
                    i: tokens_used.num(),
                    ..Tokens::default()
                }),
            });
        },
    );
    drop(state_db);
    if threads.is_err() || orphans.is_empty() {
        return;
    }
    let Some(hist) = ScanDb::open(&format!("{home}/thread_history_1.sqlite")) else {
        return;
    };
    let _ = hist.rows(
        "select thread_id, turn_id, started_at from thread_turns where started_at >= ?",
        since_secs,
        &mut |row: &[SqlValue]| {
            let [thread_id, turn_id, started_at] = row else {
                return;
            };
            if SqlKey::of(thread_id).and_then(|k| orphans.get(&k)) != Some(&false) {
                return;
            }
            let turn = turn_id.template();
            if is_import_turn(&turn) {
                return;
            }
            scan.sink(&Event {
                ts: started_at.to_number() * 1000.0,
                timing: Timing::Own,
                agent: Agent::Codex,
                session_id: thread_id.as_session(),
                kind: Kind::Turn,
                id: format!("cx:t:{turn}"),
                model: None,
                tokens: None,
            });
        },
    );
}

/// `existsSync`: the path exists (through links); the empty path never does.
fn exists(path: &str) -> bool {
    !path.is_empty() && std::fs::metadata(path).is_ok()
}

/// A SQLite value as a JavaScript `Map` key (`SameValueZero`): a text id and an integer id differ; a blob
/// (a `Uint8Array`, compared by identity) never matches, so it is no key at all.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SqlKey {
    Null,
    Num(u64),
    Text(String),
}

impl SqlKey {
    fn of(v: &SqlValue) -> Option<SqlKey> {
        Some(match v {
            SqlValue::Null => SqlKey::Null,
            SqlValue::Integer(_) | SqlValue::Real(_) => {
                let n = v.to_number();
                SqlKey::Num(if n == 0.0 { 0 } else { n.to_bits() })
            }
            SqlValue::Text(t) => SqlKey::Text(t.clone()),
            SqlValue::Blob(_) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    fn line(ty: &str, payload: &str) -> String {
        format!(r#"{{"timestamp":"2026-11-03T01:00:00.000Z","type":"{ty}","payload":{payload}}}"#)
    }

    #[test]
    fn tokens_are_uncached_and_without_reasoning() {
        let mut st = CodexFileState::new(ID);
        let none = |_: &str| None;
        assert!(
            parse_codex_line(
                &line("turn_context", r#"{"model":"gpt-5"}"#),
                &mut st,
                &none
            )
            .is_none()
        );
        let tc = line(
            "event_msg",
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":130},"last_token_usage":{"input_tokens":100,"cached_input_tokens":40,"output_tokens":30,"reasoning_output_tokens":10}}}"#,
        );
        let ev = parse_codex_line(&tc, &mut st, &none).unwrap();
        assert_eq!(ev.id, format!("cx:u:{ID}:130"));
        assert_eq!(ev.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            ev.tokens,
            Some(Tokens {
                i: 60.0,
                o: 20.0,
                cw: 0.0,
                cr: 40.0,
                r: 10.0
            })
        );
    }

    #[test]
    fn a_fork_skips_its_copied_head_until_its_first_own_event() {
        let mut st = CodexFileState::new(ID);
        let parent: HashSet<String> = ["100|80|0|20".to_owned()].into();
        let keys = |_: &str| Some(&parent);
        parse_codex_line(
            &line("session_meta", r#"{"forked_from_id":"p"}"#),
            &mut st,
            &keys,
        );
        assert!(st.skip);
        let tc = |total: u32, i: u32, o: u32| {
            line(
                "event_msg",
                &format!(
                    r#"{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":{i},"cached_input_tokens":0,"output_tokens":{o}}}}}}}"#
                ),
            )
        };
        assert!(
            parse_codex_line(&tc(100, 80, 20), &mut st, &keys).is_none(),
            "copied"
        );
        assert!(
            parse_codex_line(&tc(100, 0, 0), &mut st, &keys).is_none(),
            "zero usage"
        );
        assert!(
            parse_codex_line(&tc(185, 30, 5), &mut st, &keys).is_some(),
            "its own"
        );
        assert!(!st.skip);
        assert!(
            parse_codex_line(&tc(100, 80, 20), &mut st, &keys).is_some(),
            "the skip never resumes"
        );
    }

    #[test]
    fn a_subagent_counts_under_its_parent_and_adds_no_turn() {
        let mut st = CodexFileState::new(ID);
        let none = |_: &str| None;
        parse_codex_line(
            &line(
                "session_meta",
                r#"{"source":{"subagent":{"thread_spawn":{"parent_thread_id":"P"}}}}"#,
            ),
            &mut st,
            &none,
        );
        assert!(st.sub);
        assert!(
            parse_codex_line(
                &line("event_msg", r#"{"type":"task_started","turn_id":"t"}"#),
                &mut st,
                &none
            )
            .is_none()
        );
        let tc = line(
            "event_msg",
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":5},"last_token_usage":{"input_tokens":4,"output_tokens":1}}}"#,
        );
        let ev = parse_codex_line(&tc, &mut st, &none).unwrap();
        assert_eq!(ev.session_id, "P");
        let not_an_object = line(
            "event_msg",
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":6},"last_token_usage":5}}"#,
        );
        assert!(
            parse_codex_line(&not_an_object, &mut st, &none).is_none(),
            "a truthy non-object usage has no counts"
        );
    }

    /// A chat the Codex app imported from another agent: its turns and its zero-usage token event count for
    /// nothing, and what the person then does in the same file counts.
    #[test]
    fn an_imported_chat_counts_only_what_was_added_in_codex() {
        let mut st = CodexFileState::new(ID);
        let none = |_: &str| None;
        for payload in [
            r#"{"type":"task_started","turn_id":"external-import-turn-1"}"#,
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":900},"last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0,"total_tokens":900}}}"#,
        ] {
            let imported = line("event_msg", payload);
            assert!(
                parse_codex_line(&imported, &mut st, &none).is_none(),
                "{payload}"
            );
        }
        for payload in [
            r#"{"type":"task_started","turn_id":"own-turn"}"#,
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":930},"last_token_usage":{"input_tokens":20,"output_tokens":10}}}"#,
        ] {
            let own = line("event_msg", payload);
            assert!(
                parse_codex_line(&own, &mut st, &none).is_some(),
                "{payload}"
            );
        }
    }

    fn record(response: &str, input: u32, output: u32) -> String {
        line(
            "token_usage_record",
            &format!(
                r#"{{"thread_id":"{ID}","response_id":"{response}","model":"gpt-6","usage":{{"input_tokens":{input},"cached_input_tokens":0,"output_tokens":{output},"reasoning_output_tokens":0}}}}"#
            ),
        )
    }

    fn count(total: u32, input: u32, output: u32) -> String {
        line(
            "event_msg",
            &format!(
                r#"{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}"#
            ),
        )
    }

    /// The events of `lines` as the scan takes them: the id and input of each.
    fn events(st: &mut CodexFileState, lines: &[String]) -> Vec<(String, f64)> {
        let none = |_: &str| None;
        let mut out = Vec::new();
        for l in lines {
            let unpaired = unpaired_record(l, st);
            out.extend(unpaired.map(|e| (e.id, e.tokens.unwrap().i)));
            let row = parse_codex_line(l, st, &none);
            out.extend(row.map(|e| (e.id, e.tokens.map_or(0.0, |t| t.i))));
        }
        out
    }

    #[test]
    fn a_request_counts_once_and_a_compaction_by_its_record() {
        let turn = line("event_msg", r#"{"type":"task_started","turn_id":"t"}"#);
        let rate_limits = line("event_msg", r#"{"type":"token_count","info":null}"#);
        let row = |total: u32| format!("cx:u:{ID}:{total}");
        let mut st = CodexFileState::new(ID);
        let lines = [
            count(10, 9, 1), // before Codex wrote records
            record("a", 20, 1),
            rate_limits,
            count(31, 20, 1),
            count(31, 20, 1), // repeated
            record("compaction", 500, 5),
            count(31, 0, 0),
            record("b", 40, 1),
            count(72, 40, 1),
            record("cut-off", 60, 1), // the turn ended before its row
            turn,
        ];
        let want = [
            (row(10), 9.0),
            (row(31), 20.0),
            (row(31), 20.0), // the same id: a duplicate for the state
            ("cx:r:compaction".to_owned(), 500.0),
            (row(72), 40.0),
            ("cx:r:cut-off".to_owned(), 60.0),
            ("cx:t:t".to_owned(), 0.0),
        ];
        assert_eq!(events(&mut st, &lines), want);
        assert_eq!(st.rec, None);

        // Another thread's record is not this file's, and its row counts by itself.
        let copied = record("c", 7, 1).replace(ID, "22222222-2222-4222-8222-222222222222");
        assert_eq!(
            events(&mut st, &[copied, count(80, 7, 1)]),
            [(row(80), 7.0)]
        );
    }

    /// Codex repeats the last row after the next request's record too: the record waits on for its own row.
    #[test]
    fn a_repeated_row_does_not_take_the_next_requests_record() {
        let mut st = CodexFileState::new(ID);
        let turn = line("event_msg", r#"{"type":"task_started","turn_id":"t"}"#);
        let lines = [
            record("a", 20, 1),
            count(21, 20, 1),
            record("b", 40, 1),
            count(21, 20, 1), // repeated
            count(62, 39, 1), // b's row; the record's numbers count
            record("cut-off", 60, 1),
            count(62, 39, 1), // repeated
            turn,
        ];
        let row = |total: u32| format!("cx:u:{ID}:{total}");
        let want = [
            (row(21), 20.0),
            (row(21), 20.0), // the same id: a duplicate for the state
            (row(62), 40.0),
            (row(62), 39.0),
            ("cx:r:cut-off".to_owned(), 60.0),
            ("cx:t:t".to_owned(), 0.0),
        ];
        assert_eq!(events(&mut st, &lines), want);
    }

    /// An id or a model name longer than any real one is not kept: the cursor file holds both.
    #[test]
    fn overlong_names_never_reach_the_cursor() {
        let long = "x".repeat(NAME_MAX_BYTES + 1);
        let mut st = CodexFileState::new(ID);
        let context = |model: &str| line("turn_context", &format!(r#"{{"model":"{model}"}}"#));
        events(&mut st, &[context("gpt-5"), record(&long, 20, 1)]);
        let rec = st.rec.as_ref().unwrap();
        assert_eq!(rec.id, format!("cx:r:{ID}:2026-11-03T01:00:00.000Z"));
        let renamed = record("a", 20, 1).replace("gpt-6", &long);
        events(&mut st, &[renamed]);
        assert_eq!(st.rec.as_ref().unwrap().m.as_deref(), Some("gpt-5"));
        events(&mut st, &[context(&long)]);
        assert_eq!(st.m, None);
    }

    #[test]
    fn a_record_waits_for_its_row_across_two_scans() {
        use super::super::scan::{CursorEntry, parse_cursor, serialize_cursor};
        let mut st = CodexFileState::new(ID);
        events(&mut st, &[count(1, 1, 0)]);
        assert_eq!(events(&mut st, &[record("a", 20, 1)]).len(), 0);
        assert!(st.rec.is_some() && st.total == Some(1.0));
        let entry = CursorEntry {
            cx: Some(st),
            offset: 1.0,
            ino: super::super::scan::Ino::Exact(1),
            ..CursorEntry::default()
        };
        let cursor = Cursor::from_iter([("f".to_owned(), entry)]);
        let mut read = parse_cursor(&serialize_cursor(&cursor));
        assert_eq!(read, cursor);
        let mut st = read.swap_remove("f").unwrap().cx.unwrap();
        assert_eq!(
            events(&mut st, &[count(21, 20, 1)]),
            [(format!("cx:u:{ID}:21"), 20.0)]
        );
        assert_eq!(st.rec, None);
    }

    #[test]
    fn names_and_ids() {
        assert!(is_rollout_name("2026/01/01/rollout-x.jsonl"));
        assert!(is_rollout_name("rollout-.jsonl.zst"));
        assert!(!is_rollout_name("rollout.jsonl"));
        assert_eq!(
            rollout_uuid(&format!("/a/rollout-1-{ID}.jsonl.zst")),
            Some(ID)
        );
        assert_eq!(rollout_uuid("/a/rollout-1-XYZ.jsonl"), None);
        assert_eq!(token_key(None), "undefined|undefined|undefined|undefined");
    }

    /// AD-127 (NOM-235 L4): a fork's parent is read STREAMED and at most `FORK_PARENT_MAX_BYTES`
    /// (256 MB) of decompressed text; one byte past the cap the parent is unreadable (`None`), on the
    /// plain and the `.zst` path alike, and a fork whose parent keys are unreadable counts in full (the
    /// missing-parent fallback): its copied head is not skipped.
    #[test]
    fn a_fork_parent_past_the_cap_is_unreadable_and_the_fork_counts_in_full() {
        assert_eq!(FORK_PARENT_MAX_BYTES, 256 * 1024 * 1024);
        let dir = crate::base::fsx::testdir::TestDir::new("fork-cap");
        let copied = line(
            "event_msg",
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":100},"last_token_usage":{"input_tokens":80,"cached_input_tokens":0,"output_tokens":20}}}"#,
        );
        let text = format!("{}\n{copied}\n", line("session_meta", "{}"));
        let len = u64::try_from(text.len()).unwrap();
        // A zstd frame holding `text` as one raw block: single segment, a 2-byte content size (stored as
        // size - 256), no checksum.
        let mut zst = vec![0x28, 0xb5, 0x2f, 0xfd, 0x60];
        zst.extend_from_slice(&u16::try_from(len - 256).unwrap().to_le_bytes());
        let block = 1 | (u32::try_from(len).unwrap() << 3);
        zst.extend_from_slice(&block.to_le_bytes()[..3]);
        zst.extend_from_slice(text.as_bytes());
        let plain = dir.path().join("parent.jsonl");
        let packed = dir.path().join("parent.jsonl.zst");
        std::fs::write(&plain, &text).unwrap();
        std::fs::write(&packed, &zst).unwrap();
        let mut bufs = ForkBuffers::default();
        for path in [&plain, &packed] {
            let path = path.to_str().unwrap();
            let keys = read_fork_keys(path, len, &mut bufs).unwrap();
            assert_eq!(keys, HashSet::from(["100|80|0|20".to_owned()]), "{path}");
            assert_eq!(read_fork_keys(path, len - 1, &mut bufs), None, "{path}");
        }

        // The parent counted as unreadable: the fork's copy of the parent's event counts.
        let mut st = CodexFileState::new(ID);
        let unreadable = |_: &str| None;
        parse_codex_line(
            &line("session_meta", r#"{"forked_from_id":"p"}"#),
            &mut st,
            &unreadable,
        );
        assert!(st.skip);
        assert!(parse_codex_line(&copied, &mut st, &unreadable).is_some());
        assert!(!st.skip);
    }
}
