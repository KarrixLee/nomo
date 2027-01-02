//! The scan driver: incremental file reading behind `activity-cursor.json`, the recursive listing, and
//! one pass over every agent (`scanFile`, `listFiles`, `scanAll` in `core/activity.ts`).
//!
//! The cursor only saves work: correctness never depends on it (dedupe absorbs a re-read). Rows are saved
//! BEFORE the cursor, so a crash between the two leaves the cursor behind.

use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use indexmap::IndexMap;
use serde::Deserialize;

use super::codex::{CodexFileState, UsageRecord};
use super::js::{JsObj, JsPrim, js_eq, num};
use super::state::{State, push_json_str};
use super::{Agent, Event, Roots, Tokens};
use crate::base::fsx;
use crate::base::json::{LenientNumber, LenientStr, from_object_text, js_number_text};
use crate::base::jsstr::js_exact_integer;

/// Read size of one chunk of a transcript (TypeScript read 2 MiB at a time; the size changes nothing
/// but memory).
const CHUNK: usize = 256 * 1024;
/// A long first backfill saves its progress this often, so a helper exit mid-way keeps it.
pub const SAVE_EVERY_BYTES: u64 = 256 * 1024 * 1024;
/// D53: one line longer than this cannot be a real event and is skipped unread (TypeScript held it in
/// memory whole, without limit). Claude Code's largest lines (a big tool result) are a few MB.
pub const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
/// D95: a `.jsonl.zst` rollout is decoded to at most this many bytes. Past it the file feeds nothing, as a
/// corrupt one does. Real rollouts are a few MB; this bounds a hostile or corrupt one (a few KB of zstd can
/// decode to gigabytes), as the fork-parent read already was (`codex::FORK_PARENT_MAX_BYTES`, the same cap).
pub const MAX_ZST_DECODED_BYTES: u64 = 256 * 1024 * 1024;
/// D95: the largest zstd window a frame may ask the decoder to reserve. ruzstd's default is 128 MiB, which
/// one hostile frame header could claim. Measured over the 273 real Codex rollouts on the owner's Mac
/// (2026-12-02): the largest window is 2 MiB (zstd's default level, window log 21). 8 MiB is 4x that and
/// still covers zstd levels up to 19 (window log 23). A frame asking for more feeds nothing.
pub const MAX_ZST_WINDOW_BYTES: u64 = 8 * 1024 * 1024;

/// The zstd frame decoder every scan and fork-parent read uses, with the window cap set.
pub fn zstd_decoder() -> ruzstd::decoding::FrameDecoder {
    let mut decoder = ruzstd::decoding::FrameDecoder::new();
    decoder.set_max_window_size(MAX_ZST_WINDOW_BYTES);
    decoder
}
/// D53: a recursive listing that reaches this many directories or entries is treated like any other
/// listing failure (no files), instead of walking on (it never follows a link, D95, so no loop reaches it).
const MAX_LIST_DIRS: usize = 200_000;
const MAX_LIST_ENTRIES: usize = 2_000_000;

// ── the cursor ──────────────────────────────────────────────────────────────────────────────────

/// One file's place: `{ino, inoExact?, offset, cx?}`, or an Antigravity db's `{ino, inoExact?, offset: 0,
/// fp}`, or a Muse Code log's with `started`. `offset` is a JavaScript number; the file id is [`Ino`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CursorEntry {
    pub ino: Ino,
    pub offset: f64,
    pub cx: Option<CodexFileState>,
    pub fp: Option<String>,
    /// A Muse Code log whose first `session.started` was read ([`super::muse`]).
    pub started: bool,
}

/// Which file a cursor entry describes (the inode, or the Windows file index), which tells a replaced file
/// from an appended one.
///
/// THE FILE HOLDS IT TWICE (NOM-353). `inoExact` is the id as a decimal string, exact to 64 bits: NTFS ids
/// are often above 2^53 (the sequence number sits in the top 16 bits), where a JavaScript number, as `ino`
/// was, rounds two nearby files into one. `ino` stays the number older readers compare (the 2.5.6 engine,
/// the TypeScript one): an engine that rolls back, or auto-updates from an older build, still finds every
/// file it already read, instead of re-counting everything once. Both ignore `inoExact`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ino {
    /// From `inoExact`, or seen this scan: the id itself.
    Exact(u64),
    /// Only a numeric `ino` (written by an older engine): the id as [`legacy_ino`] spelled it.
    Legacy(f64),
}

impl Default for Ino {
    /// No id: matches no file (`NaN` equals nothing).
    fn default() -> Self {
        Self::Legacy(f64::NAN)
    }
}

impl Ino {
    /// Whether this is the file whose id is `id`. A legacy entry matches when its number is the one an
    /// older engine would have written for `id`: the format change alone never makes a file look new.
    pub fn is(self, id: u64) -> bool {
        match self {
            Self::Exact(exact) => exact == id,
            Self::Legacy(n) => js_eq(n, legacy_ino(id)),
        }
    }
}

/// The `ino` number older engines (2.5.6 and earlier) wrote for a file id, and that this one keeps writing
/// for them: the id as a JavaScript double. On Windows the low 53 bits, as the 2.5.8 test builds before
/// NOM-353 kept them (the record number stayed exact); no older Windows reader exists outside them.
#[expect(
    clippy::cast_precision_loss,
    reason = "deliberate: the number older readers compare, rounded as they rounded it"
)]
pub fn legacy_ino(id: u64) -> f64 {
    #[cfg(windows)]
    let id = id & ((1 << 53) - 1);
    id as f64
}

/// `activity-cursor.json`: path → entry, in the file's order (new paths appended).
pub type Cursor = IndexMap<String, CursorEntry>;

#[derive(Deserialize, Default)]
struct FileEntry<'a> {
    #[serde(borrow, default)]
    ino: JsPrim<'a>,
    #[serde(borrow, default, rename = "inoExact")]
    ino_exact: LenientStr<'a>,
    #[serde(borrow, default)]
    offset: JsPrim<'a>,
    #[serde(borrow, default)]
    cx: JsObj<FileCx<'a>>,
    #[serde(borrow, default)]
    fp: LenientStr<'a>,
    #[serde(borrow, default)]
    started: JsPrim<'a>,
}

#[derive(Deserialize, Default)]
struct FileCx<'a> {
    #[serde(borrow, default)]
    sid: LenientStr<'a>,
    #[serde(borrow, default)]
    m: LenientStr<'a>,
    #[serde(borrow, default)]
    sub: JsPrim<'a>,
    #[serde(borrow, default)]
    parent: LenientStr<'a>,
    #[serde(borrow, default)]
    fork: LenientStr<'a>,
    #[serde(borrow, default)]
    skip: JsPrim<'a>,
    #[serde(borrow, default)]
    rec: JsObj<FileRecord<'a>>,
    #[serde(default)]
    total: LenientNumber,
}

#[derive(Deserialize, Default)]
struct FileRecord<'a> {
    #[serde(borrow, default)]
    id: LenientStr<'a>,
    #[serde(borrow, default)]
    m: LenientStr<'a>,
    #[serde(default)]
    ts: LenientNumber,
    #[serde(default)]
    i: LenientNumber,
    #[serde(default)]
    o: LenientNumber,
    #[serde(default)]
    cw: LenientNumber,
    #[serde(default)]
    cr: LenientNumber,
    #[serde(default)]
    r: LenientNumber,
}

impl FileRecord<'_> {
    /// `None` without an id or a time.
    fn into_record(self) -> Option<UsageRecord> {
        Some(UsageRecord {
            id: self.id.non_empty()?.to_owned(),
            ts: self.ts.0?,
            m: self.m.get().map(str::to_owned),
            tokens: Tokens {
                i: num(self.i),
                o: num(self.o),
                cw: num(self.cw),
                cr: num(self.cr),
                r: num(self.r),
            },
        })
    }
}

/// `JSON.parse(text) ?? {}`; anything unreadable is the empty cursor (D50: so is a non-object one, and
/// an entry that is not an object or a `cx` without a string `sid` is dropped).
pub fn parse_cursor(text: &str) -> Cursor {
    #[derive(Deserialize)]
    struct Entries<'a>(#[serde(borrow)] IndexMapEntries<'a>);
    let mut scratch = None;
    let Some(Entries(IndexMapEntries(entries))) =
        from_object_text::<Entries<'_>>(text, &mut scratch)
    else {
        return Cursor::new();
    };
    let mut cursor = Cursor::with_capacity(entries.len());
    for (path, e) in entries {
        let Some(e) = e.obj else { continue };
        let num = |p: &JsPrim<'_>| p.as_num().unwrap_or(f64::NAN);
        let cx = e.cx.obj.and_then(|cx| {
            let sid = cx.sid.get()?.to_owned();
            let own = |s: &LenientStr<'_>| s.get().map(str::to_owned);
            Some(CodexFileState {
                sid,
                m: own(&cx.m),
                sub: cx.sub.truthy(),
                parent: own(&cx.parent),
                fork: own(&cx.fork),
                skip: cx.skip.truthy(),
                rec: cx.rec.obj.and_then(FileRecord::into_record),
                total: cx.total.0,
            })
        });
        cursor.insert(
            path,
            CursorEntry {
                ino: e
                    .ino_exact
                    .get()
                    .and_then(|s| s.parse().ok())
                    .map_or_else(|| Ino::Legacy(num(&e.ino)), Ino::Exact),
                offset: num(&e.offset),
                cx,
                fp: e.fp.get().map(str::to_owned),
                started: e.started.truthy(),
            },
        );
    }
    cursor
}

/// Object entries in document order (a repeated key keeps its first slot and takes the last value).
struct IndexMapEntries<'a>(IndexMap<String, JsObj<FileEntry<'a>>>);

impl<'de: 'a, 'a> Deserialize<'de> for IndexMapEntries<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for V<'a> {
            type Value = IndexMapEntries<'a>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut out = IndexMap::new();
                while let Some((k, v)) =
                    map.next_entry::<LenientStr<'de>, JsObj<FileEntry<'a>>>()?
                {
                    if let Some(k) = k.0 {
                        out.insert(k.into_owned(), v);
                    }
                }
                Ok(IndexMapEntries(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

/// `JSON.stringify(cursor)`.
pub fn serialize_cursor(cursor: &Cursor) -> String {
    let mut out = String::with_capacity(cursor.len() * 160);
    out.push('{');
    for (n, (path, e)) in cursor.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        push_json_str(&mut out, path);
        out.push_str(":{\"ino\":");
        match e.ino {
            Ino::Exact(id) => {
                let _ = write!(
                    out,
                    "{},\"inoExact\":\"{id}\"",
                    js_number_text(legacy_ino(id))
                );
            }
            Ino::Legacy(n) => out.push_str(&js_number_text(n)),
        }
        out.push_str(",\"offset\":");
        out.push_str(&js_number_text(e.offset));
        if let Some(cx) = &e.cx {
            out.push_str(",\"cx\":");
            cx.push_json(&mut out);
        }
        if let Some(fp) = &e.fp {
            out.push_str(",\"fp\":");
            push_json_str(&mut out, fp);
        }
        if e.started {
            out.push_str(",\"started\":true");
        }
        out.push('}');
    }
    out.push('}');
    out
}

// ── one scan ────────────────────────────────────────────────────────────────────────────────────

/// What one scan carries between readers: the state events fold into, the paths seen (every cursor entry
/// not seen is dropped at the end), and the checkpoint every [`SAVE_EVERY_BYTES`].
pub struct Scan<'s> {
    pub state: &'s mut State,
    /// Set when the helper is stopping: the readers stop at the next file (what was read is kept).
    stop: &'s AtomicBool,
    /// Reused by every file this scan reads.
    pub bufs: Buffers,
    seen: HashSet<String>,
    since_save: u64,
    checkpoint: &'s mut dyn FnMut(&State, &Cursor),
}

impl std::fmt::Debug for Scan<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scan")
            .field("seen", &self.seen.len())
            .finish_non_exhaustive()
    }
}

impl<'s> Scan<'s> {
    pub fn new(
        state: &'s mut State,
        stop: &'s AtomicBool,
        checkpoint: &'s mut dyn FnMut(&State, &Cursor),
    ) -> Self {
        Scan {
            state,
            stop,
            bufs: Buffers::default(),
            seen: HashSet::new(),
            since_save: 0,
            checkpoint,
        }
    }

    pub fn sink(&mut self, ev: &Event<'_>) {
        self.state.add_event(ev);
    }

    /// The helper is stopping: a reader returns before its next file.
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Mark a path as seen this scan (its cursor entry survives).
    pub fn saw(&mut self, path: String) {
        self.seen.insert(path);
    }

    /// `n` more bytes read; a checkpoint every [`SAVE_EVERY_BYTES`].
    pub fn progress(&mut self, n: u64, cursor: &Cursor) {
        self.since_save += n;
        if self.since_save >= SAVE_EVERY_BYTES {
            self.since_save = 0;
            (self.checkpoint)(self.state, cursor);
        }
    }
}

/// `scanAll`: every agent into `state`, moving `cursor`. Each reader stands alone: one failing never
/// stops the others. The SQLite readers re-query only the hot window once their agent has any row.
/// `stop` (the helper exiting) ends the scan at the next file; the cursor entries of the files not
/// reached are kept, so the next scan picks up where this one stopped.
pub fn scan_all(
    state: &mut State,
    cursor: &mut Cursor,
    roots: &Roots,
    now: f64,
    stop: &AtomicBool,
    checkpoint: &mut dyn FnMut(&State, &Cursor),
) {
    state.scan_started(now);
    let mut scan = Scan::new(state, stop, checkpoint);
    let since = |scan: &Scan<'_>, agent: Agent| {
        if scan.state.has_agent(agent) {
            now - super::state::HOT_DAYS * super::state::DAY_MS
        } else {
            0.0
        }
    };
    super::claude::read_claude(&roots.claude, cursor, &mut scan);
    let codex_since = since(&scan, Agent::Codex);
    super::codex::read_codex(&roots.codex, cursor, &mut scan, codex_since);
    let opencode_since = since(&scan, Agent::Opencode);
    if let Some(opencode) = &roots.opencode {
        super::opencode::read_opencode(opencode, &mut scan, opencode_since);
    }
    if let Some(devin) = &roots.devin {
        let devin_since = since(&scan, Agent::Devin);
        super::devin::read_devin(devin, &mut scan, devin_since);
    }
    if let Some(gemini) = &roots.antigravity {
        super::antigravity::read_antigravity(gemini, cursor, &mut scan);
    }
    if let Some(muse) = &roots.muse {
        super::muse::read_muse(muse, cursor, &mut scan);
    }
    if scan.stopping() {
        return; // an unfinished scan saw only some paths: prune nothing
    }
    let seen = scan.seen;
    cursor.retain(|path, _| seen.contains(path));
}

// ── reading one file ────────────────────────────────────────────────────────────────────────────

/// The buffers one scan reuses for every file it reads: the read chunk, a line that spans chunks, and the
/// zstd decoder with its window. Allocated once per scan instead of once per file, because the allocator
/// keeps each freed large block for a while, and a scan of a few thousand files otherwise left tens of MB
/// of freed buffers counted in the helper's footprint (NOM-224).
pub struct Buffers {
    chunk: Vec<u8>,
    line: Vec<u8>,
    zstd: ruzstd::decoding::FrameDecoder,
}

impl Default for Buffers {
    fn default() -> Self {
        Buffers {
            chunk: Vec::new(),
            line: Vec::new(),
            zstd: zstd_decoder(),
        }
    }
}

impl std::fmt::Debug for Buffers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buffers")
            .field("chunk", &self.chunk.capacity())
            .field("line", &self.line.capacity())
            .finish_non_exhaustive()
    }
}

/// Lines' share of [`Buffers`].
#[derive(Debug, Default)]
pub struct LineBuffers {
    chunk: Vec<u8>,
    line: Vec<u8>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "deliberate: sizes are JavaScript numbers in the cursor file, rounded the same way"
)]
fn js_num(n: u64) -> f64 {
    n as f64
}

/// `scanFile`: feed the unread tail of one JSONL (or a whole changed `.jsonl.zst`) to `on_line`, one
/// complete non-empty line at a time, and move the cursor. Re-reads from 0 when the inode changed or the
/// file shrank. A trailing line with no newline yet waits for the next scan. Returns the bytes read.
///
/// # Errors
///
/// The I/O error that stopped the read. The cursor is then left as it was, except that a reused entry's
/// Codex parse state keeps what the lines already fed taught it (TypeScript mutated it in place too).
pub fn scan_file(
    path: &str,
    cursor: &mut Cursor,
    bufs: &mut Buffers,
    on_line: &mut dyn FnMut(&str, &mut CursorEntry),
) -> io::Result<u64> {
    scan_file_capped(path, cursor, bufs, on_line, MAX_ZST_DECODED_BYTES)
}

/// [`scan_file`] with the `.zst` decode cap given (a test's small one).
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "TypeScript's `.endsWith(\".zst\")` was case-sensitive"
)]
fn scan_file_capped(
    path: &str,
    cursor: &mut Cursor,
    bufs: &mut Buffers,
    on_line: &mut dyn FnMut(&str, &mut CursorEntry),
    zst_cap: u64,
) -> io::Result<u64> {
    let (meta, id) = fsx::metadata_and_inode(Path::new(path))?;
    let size = js_num(meta.len());
    let same = match cursor.get_mut(path) {
        Some(p) if p.ino.is(id) && size >= p.offset => {
            p.ino = Ino::Exact(id); // a legacy entry that matched is now written with its exact id
            true
        }
        _ => false,
    };
    let prev_offset = cursor.get(path).filter(|_| same).map_or(0.0, |p| p.offset);
    let mut fresh = (!same).then(|| CursorEntry {
        ino: Ino::Exact(id),
        offset: 0.0,
        cx: cursor
            .get(path)
            .and_then(|p| p.cx.as_ref())
            .map(|cx| CodexFileState::new(&cx.sid)),
        fp: None,
        started: false,
    });
    if path.ends_with(".zst") {
        if same && js_eq(prev_offset, size) {
            return Ok(0);
        }
        // Decoded once to check it (a corrupt or truncated file feeds nothing, as a whole-file decompress
        // that throws fed nothing), then again to feed it: never the whole text in memory, and never more
        // than `zst_cap` decoded bytes (D95: past it the check fails and nothing is fed).
        let mut file = open_regular_follow(path)?;
        let Buffers { chunk, line, zstd } = bufs;
        let mut lines = LineBuffers {
            chunk: std::mem::take(chunk),
            line: std::mem::take(line),
        };
        let checked = for_each_line(
            Capped::new(zstd_reader(&mut file, zstd), zst_cap),
            true,
            &mut lines,
            &mut |_| {},
        )
        .and_then(|_| file.seek(SeekFrom::Start(0)));
        let fed = checked.and_then(|_| {
            let entry = entry_for(cursor, path, fresh.as_mut());
            entry.offset = 0.0;
            if let Some(cx) = entry.cx.as_mut() {
                cx.rewind();
            }
            let mut fed = |text: &str| on_line(text, &mut *entry);
            for_each_line(
                Capped::new(zstd_reader(&mut file, zstd), zst_cap),
                true,
                &mut lines,
                &mut fed,
            )
        });
        (*chunk, *line) = (lines.chunk, lines.line);
        if let Err(e) = fed {
            if e.kind() != io::ErrorKind::FileTooLarge {
                return Err(e);
            }
            // D95: past the decode cap. Nothing was fed, and the file is recorded as read at its size, so
            // the next cycles skip it (the unchanged-size check above) instead of decoding up to the cap
            // again every hour. A rewritten archive (new size or inode) is tried afresh.
            let entry = entry_for(cursor, path, fresh.as_mut());
            entry.offset = size;
            commit(cursor, path, fresh);
            return Err(e);
        }
        let entry = entry_for(cursor, path, fresh.as_mut());
        entry.offset = size;
        commit(cursor, path, fresh);
        return Ok(meta.len());
    }
    let start = entry_for(cursor, path, fresh.as_mut()).offset;
    if start >= size {
        commit(cursor, path, fresh);
        return Ok(0);
    }
    let start_bytes = js_exact_integer(start)
        .and_then(|s| u64::try_from(s).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset out of range"))?;
    let mut file = open_regular_follow(path)?;
    file.seek(SeekFrom::Start(start_bytes))?;
    let entry = entry_for(cursor, path, fresh.as_mut());
    let mut fed = |line: &str| on_line(line, &mut *entry);
    let mut lines = LineBuffers {
        chunk: std::mem::take(&mut bufs.chunk),
        line: std::mem::take(&mut bufs.line),
    };
    let read = for_each_line(
        file.take(meta.len() - start_bytes),
        false,
        &mut lines,
        &mut fed,
    );
    (bufs.chunk, bufs.line) = (lines.chunk, lines.line);
    let consumed = read?;
    entry.offset = js_num(start_bytes + consumed);
    commit(cursor, path, fresh);
    Ok(meta
        .len()
        .saturating_sub(if same { start_bytes } else { 0 }))
}

/// The entry being read into: the fresh one, or the cursor's own (reused in place).
fn entry_for<'c>(
    cursor: &'c mut Cursor,
    path: &str,
    fresh: Option<&'c mut CursorEntry>,
) -> &'c mut CursorEntry {
    match fresh {
        Some(e) => e,
        None => cursor.entry(path.to_owned()).or_default(),
    }
}

/// `cursor[path] = entry`: an existing key keeps its slot.
fn commit(cursor: &mut Cursor, path: &str, fresh: Option<CursorEntry>) {
    if let Some(e) = fresh {
        cursor.insert(path.to_owned(), e);
    }
}

/// Open for reading, through a link (agents' files may be links), but only a regular file: a FIFO or a
/// device at a transcript's name never blocks the scan.
fn open_regular_follow(path: &str) -> io::Result<File> {
    let file = fsx::never_block(std::fs::OpenOptions::new().read(true)).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Feed every complete (`\n`-terminated), non-empty line of `src` to `on_line`, UTF-8 decoded with
/// replacement characters (`\r` kept). Returns the bytes consumed: everything up to and including the
/// last newline. A trailing partial line is left unconsumed, unless `tail` (a whole decompressed file is
/// `split("\n")`, so its last piece counts too). A line over [`MAX_LINE_BYTES`] is skipped.
///
/// # Errors
///
/// The reader's I/O error.
pub fn for_each_line(
    mut src: impl Read,
    tail: bool,
    bufs: &mut LineBuffers,
    on_line: &mut dyn FnMut(&str),
) -> io::Result<u64> {
    let LineBuffers { chunk, line } = bufs;
    chunk.resize(CHUNK, 0);
    line.clear();
    let mut consumed = 0u64;
    let mut pending = 0u64; // bytes of the current partial line, kept or skipped
    let mut skipping = false;
    loop {
        let n = match src.read(chunk) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            if tail && !skipping && !line.is_empty() {
                on_line(&String::from_utf8_lossy(line));
            }
            line.clear();
            return Ok(consumed);
        }
        let buf = chunk.get(..n).unwrap_or_default();
        let mut at = 0;
        while let Some(nl) = buf
            .get(at..)
            .and_then(|b| b.iter().position(|c| *c == b'\n'))
        {
            let part = buf.get(at..at + nl).unwrap_or_default();
            if !skipping {
                let whole: &[u8] = if line.is_empty() {
                    part
                } else {
                    line.extend_from_slice(part);
                    line
                };
                if !whole.is_empty() && whole.len() <= MAX_LINE_BYTES {
                    on_line(&String::from_utf8_lossy(whole));
                }
            }
            consumed += pending + u64::try_from(nl).unwrap_or(0) + 1;
            pending = 0;
            line.clear();
            skipping = false;
            at += nl + 1;
        }
        let rest = buf.get(at..).unwrap_or_default();
        pending += u64::try_from(rest.len()).unwrap_or(0);
        if !skipping {
            if line.len() + rest.len() > MAX_LINE_BYTES {
                skipping = true;
                line.clear();
                line.shrink_to(CHUNK);
            } else {
                line.extend_from_slice(rest);
            }
        }
    }
}

// ── zstd ────────────────────────────────────────────────────────────────────────────────────────

/// Every frame of a zstd stream, decoded as it is read (Node's `zstdDecompressSync` semantics: frames in
/// sequence, skippable frames skipped, a content checksum verified, the 128 MiB default window limit).
/// The zstd frame decoder (`ruzstd`), reused across frames and files.
pub type ZstdDecoder = ruzstd::decoding::FrameDecoder;

/// A reader that fails once more than `left` bytes have come through it: a decode that must stay bounded
/// (D95, the fork-parent read) stops at the cap instead of running on.
#[derive(Debug)]
pub struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R> Capped<R> {
    pub const fn new(inner: R, max_bytes: u64) -> Self {
        Self {
            inner,
            left: max_bytes,
        }
    }
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let n64 = u64::try_from(n).unwrap_or(u64::MAX);
        if n64 > self.left {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "decoded past the cap",
            ));
        }
        self.left -= n64;
        Ok(n)
    }
}

/// `dec` is reused frame to frame and file to file: its window buffer is allocated once.
pub fn zstd_reader<R: Read>(src: R, dec: &mut ruzstd::decoding::FrameDecoder) -> ZstdReader<'_, R> {
    ZstdReader {
        src: BufReader::with_capacity(64 * 1024, src),
        dec,
        in_frame: false,
    }
}

pub struct ZstdReader<'d, R: Read> {
    src: BufReader<R>,
    dec: &'d mut ruzstd::decoding::FrameDecoder,
    in_frame: bool,
}

impl<R: Read> std::fmt::Debug for ZstdReader<'_, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ZstdReader")
    }
}

impl<R: Read> Read for ZstdReader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        use ruzstd::decoding::BlockDecodingStrategy;
        use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
        loop {
            if self.in_frame {
                let dec = &mut *self.dec;
                while dec.can_collect() == 0 && !dec.is_finished() {
                    dec.decode_blocks(&mut self.src, BlockDecodingStrategy::UptoBlocks(1))
                        .map_err(io::Error::other)?;
                }
                let n = dec.read(out)?;
                if n > 0 || out.is_empty() {
                    return Ok(n);
                }
                if let (Some(want), Some(got)) =
                    (dec.get_checksum_from_data(), dec.get_calculated_checksum())
                    && want != got
                {
                    return Err(io::Error::other("zstd checksum mismatch"));
                }
                self.in_frame = false;
            }
            if self.src.fill_buf()?.is_empty() {
                return Ok(0);
            }
            match self.dec.init(&mut self.src) {
                Ok(()) => self.in_frame = true,
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    let skipped = io::copy(
                        &mut (&mut self.src).take(u64::from(length)),
                        &mut io::sink(),
                    )?;
                    if skipped < u64::from(length) {
                        return Err(io::Error::other("truncated skippable frame"));
                    }
                }
                Err(e) => return Err(io::Error::other(e)),
            }
        }
    }
}

// ── listing ─────────────────────────────────────────────────────────────────────────────────────

/// `listFiles(dir, match)`: every name under `dir`, filtered on the relative name and joined back to `dir`.
/// Breadth first, each directory in the order the OS lists it.
///
/// A BOUNDED WALK THAT NEVER WALKS INTO A LINKED FOLDER (plan D95, NOM-236). `dir` itself may be reached
/// through links (a root the user aliased, a linked Claude `projects` folder: the deliberate follow case),
/// but a link found INSIDE it is a plain entry: listed by name, never walked into. A link to a FILE with a
/// matching name is still listed, and `scan_file` reads it through the link (regular files only, never a
/// FIFO or device), as TypeScript did: skipping it would drop a user's linked transcript from the counts,
/// and it buys no walk. TypeScript's `readdir(dir, {recursive: true})` followed such links, so a planted link
/// could walk the scan out of the agent's folder or round a loop (under Bun a loop's `ELOOP` emptied the
/// whole root). Any failure anywhere in the tree (an unreadable folder) is a failure of the whole listing:
/// no files, exactly as TypeScript's `catch { return [] }` read it, and so is passing [`MAX_LIST_DIRS`]
/// folders or [`MAX_LIST_ENTRIES`] entries. It runs on the helper's blocking pool, inside the activity
/// cycle (`helper/services.rs` `spawn_cycle`), never on its event loop.
pub fn list_files(dir: &str, matches: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut queue: VecDeque<String> = VecDeque::from([String::new()]);
    let (mut dirs, mut entries) = (0usize, 0usize);
    while let Some(rel) = queue.pop_front() {
        dirs += 1;
        if dirs > MAX_LIST_DIRS {
            return Vec::new();
        }
        let abs = if rel.is_empty() {
            dir.to_owned()
        } else {
            format!("{dir}/{rel}")
        };
        let Ok(listing) = std::fs::read_dir(&abs) else {
            return Vec::new();
        };
        for item in listing {
            let Ok(item) = item else { return Vec::new() };
            entries += 1;
            if entries > MAX_LIST_ENTRIES {
                return Vec::new();
            }
            let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                continue; // not UTF-8: a JavaScript string of it would not reopen the file either
            };
            let rel_name = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if matches(&rel_name) {
                out.push(format!("{dir}/{rel_name}"));
            }
            // `file_type` is the entry's own (lstat): a link to a folder is not a folder here.
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                queue.push_back(rel_name);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn lines(text: &[u8]) -> (Vec<String>, u64) {
        let mut got = Vec::new();
        let n = for_each_line(text, false, &mut LineBuffers::default(), &mut |l| {
            got.push(l.to_owned());
        })
        .unwrap();
        (got, n)
    }

    #[test]
    fn complete_lines_only_and_empty_ones_skipped() {
        assert_eq!(lines(b"a\n\nb\r\nc"), (vec!["a".into(), "b\r".into()], 6));
        assert_eq!(lines(b""), (vec![], 0));
        assert_eq!(lines(b"\xff\n"), (vec!["\u{fffd}".into()], 2));
    }

    #[test]
    fn an_overlong_line_is_skipped_but_consumed() {
        let mut text = vec![b'x'; MAX_LINE_BYTES + 10];
        text.extend_from_slice(b"\nok\n");
        let (got, n) = lines(&text);
        assert_eq!(got, vec!["ok".to_owned()]);
        assert_eq!(n, u64::try_from(text.len()).unwrap());
    }

    #[test]
    fn the_cursor_round_trips() {
        let text = r#"{"/a.jsonl":{"ino":5,"offset":10,"cx":{"sid":"s","fork":"p","skip":1,"sub":1,"parent":"q","m":"gpt"}},"/b.db":{"ino":7,"offset":0,"fp":"1:2.5:0:0"},"/c.jsonl":{"ino":42221246507984020,"inoExact":"42221246507984017","offset":3}}"#;
        let cursor = parse_cursor(text);
        assert_eq!(cursor["/a.jsonl"].ino, Ino::Legacy(5.0));
        assert_eq!(cursor["/c.jsonl"].ino, Ino::Exact(42_221_246_507_984_017));
        #[cfg(not(windows))] // Windows writes the masked number for `ino`
        assert_eq!(serialize_cursor(&cursor), text);
        assert!(parse_cursor("[]").is_empty());
        assert!(parse_cursor("{\"x\":5}").is_empty());
        // An `inoExact` that is not a decimal id falls back to `ino`.
        let odd = parse_cursor(r#"{"/a":{"ino":5,"inoExact":"x5","offset":0}}"#);
        assert_eq!(odd["/a"].ino, Ino::Legacy(5.0));
    }

    /// An NTFS id above 2^53 (sequence 150, MFT record 1385617: the one BS-AD-35 met on Windows CI) and
    /// one that a JavaScript number cannot tell from it.
    const BIG_ID: u64 = (150 << 48) + 1_385_617;
    #[cfg(not(windows))]
    const BIG_ID_TWIN: u64 = BIG_ID + 1; // the same double
    #[cfg(windows)]
    const BIG_ID_TWIN: u64 = BIG_ID + (1 << 53); // the same low 53 bits

    /// NOM-353: two files whose ids are the same as `ino` numbers are still two files, through a round
    /// trip of the cursor file too; only an entry an older engine wrote (no `inoExact`) cannot tell them.
    #[test]
    fn ids_that_collide_as_doubles_are_different_files() {
        assert!(js_eq(legacy_ino(BIG_ID), legacy_ino(BIG_ID_TWIN)));
        let mut cursor = Cursor::new();
        cursor.insert(
            "/s.jsonl".to_owned(),
            CursorEntry {
                ino: Ino::Exact(BIG_ID),
                ..CursorEntry::default()
            },
        );
        let read = parse_cursor(&serialize_cursor(&cursor))["/s.jsonl"].ino;
        assert!(read.is(BIG_ID));
        assert!(!read.is(BIG_ID_TWIN), "{read:?}");
        assert!(Ino::Legacy(legacy_ino(BIG_ID)).is(BIG_ID_TWIN));
    }

    /// NOM-353: a cursor an older engine wrote (numeric `ino` only) keeps every file it read: the entry
    /// matches by its number, nothing already read is fed again, and it is written back with `inoExact`.
    /// A number of another file still means a replaced file, read from the start.
    #[test]
    fn an_older_cursor_keeps_its_files_and_gains_the_exact_id() {
        let dir = TestDir::new("scanlegacy");
        let path = dir.path().join("s.jsonl").to_string_lossy().into_owned();
        std::fs::write(&path, "a\n").unwrap();
        let (_, id) = fsx::metadata_and_inode(Path::new(&path)).unwrap();
        let old_cursor = |ino: f64| {
            let mut text = String::new();
            push_json_str(&mut text, &path);
            parse_cursor(&format!(
                "{{{text}:{{\"ino\":{},\"offset\":2}}}}",
                js_number_text(ino)
            ))
        };
        std::fs::write(&path, "a\nb\n").unwrap(); // same file, appended
        let mut bufs = Buffers::default();
        let mut cursor = old_cursor(legacy_ino(id));
        let mut seen = Vec::new();
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!(seen, ["b"], "only the appended line");
        assert_eq!(cursor[&path].ino, Ino::Exact(id));
        assert!(serialize_cursor(&cursor).contains(&format!("\"inoExact\":\"{id}\"")));

        let mut cursor = old_cursor(legacy_ino(id) + 1.0);
        let mut seen = Vec::new();
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!(seen, ["a", "b"], "another file's number: read from 0");
    }

    /// The 2.5.6 engine's cursor parse and its same-file test, copied as shipped: what reads this file
    /// after a rollback (and the TypeScript engine reads it alike: `JSON.parse`, `prev.ino === st.ino`).
    mod v256 {
        use super::super::{FileCx, LenientStr};
        use crate::activity::js::{JsObj, JsPrim, js_eq};
        use crate::base::json::from_object_text;
        use indexmap::IndexMap;
        use serde::Deserialize;

        #[derive(Deserialize, Default)]
        struct FileEntry<'a> {
            #[serde(borrow, default)]
            ino: JsPrim<'a>,
            #[serde(borrow, default)]
            offset: JsPrim<'a>,
            #[serde(borrow, default)]
            #[expect(dead_code, reason = "parsed as 2.5.6 parsed it")]
            cx: JsObj<FileCx<'a>>,
            #[serde(borrow, default)]
            #[expect(dead_code, reason = "parsed as 2.5.6 parsed it")]
            fp: LenientStr<'a>,
        }

        struct IndexMapEntries<'a>(IndexMap<String, JsObj<FileEntry<'a>>>);

        impl<'de: 'a, 'a> Deserialize<'de> for IndexMapEntries<'a> {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct V<'a>(std::marker::PhantomData<&'a ()>);
                impl<'de: 'a, 'a> serde::de::Visitor<'de> for V<'a> {
                    type Value = IndexMapEntries<'a>;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("an object")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut out = IndexMap::new();
                        while let Some((k, v)) =
                            map.next_entry::<LenientStr<'de>, JsObj<FileEntry<'a>>>()?
                        {
                            if let Some(k) = k.0 {
                                out.insert(k.into_owned(), v);
                            }
                        }
                        Ok(IndexMapEntries(out))
                    }
                }
                d.deserialize_map(V(std::marker::PhantomData))
            }
        }

        /// 2.5.6's `scan_file` asking whether `path` (now `ino`, `size` as JavaScript numbers) is the
        /// file its cursor entry describes.
        pub fn same_file(text: &str, path: &str, ino: f64, size: f64) -> bool {
            #[derive(Deserialize)]
            struct Entries<'a>(#[serde(borrow)] IndexMapEntries<'a>);
            let mut scratch = None;
            let Some(Entries(IndexMapEntries(entries))) =
                from_object_text::<Entries<'_>>(text, &mut scratch)
            else {
                return false;
            };
            let num = |p: &JsPrim<'_>| p.as_num().unwrap_or(f64::NAN);
            entries
                .get(path)
                .and_then(|e| e.obj.as_ref())
                .is_some_and(|p| js_eq(num(&p.ino), ino) && size >= num(&p.offset))
        }
    }

    /// NOM-353: a cursor this engine wrote, read back by the 2.5.6 engine (a rollback, or an older build
    /// the plugin auto-updates from): every file is still the file it read, so nothing is counted again.
    #[test]
    fn the_older_engine_still_knows_every_file_in_a_new_cursor() {
        let dir = TestDir::new("scanrollback");
        let path = dir.path().join("s.jsonl").to_string_lossy().into_owned();
        std::fs::write(&path, "a\n").unwrap();
        let mut cursor = Cursor::new();
        scan_file(&path, &mut cursor, &mut Buffers::default(), &mut |_, _| {}).unwrap();
        cursor.insert(
            "/big.jsonl".to_owned(),
            CursorEntry {
                ino: Ino::Exact(BIG_ID),
                offset: 9.0,
                ..CursorEntry::default()
            },
        );
        let text = serialize_cursor(&cursor);
        let (_, id) = fsx::metadata_and_inode(Path::new(&path)).unwrap();
        // 2.5.6's own spelling of the id (`js_num(meta.ino())`; the 2.5.8 Windows test builds before
        // NOM-353 masked it to 53 bits, as `legacy_ino` does there).
        assert!(v256::same_file(&text, &path, legacy_ino(id), 2.0), "{text}");
        assert!(
            v256::same_file(&text, "/big.jsonl", legacy_ino(BIG_ID), 9.0),
            "{text}"
        );
    }

    #[cfg(unix)] // Windows: file identity (inode) and links, not built yet
    #[test]
    fn listing_is_breadth_first_never_walks_a_link_and_fails_whole() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = TestDir::new("list");
        let root = dir.path().join("r");
        for d in ["a/b", "c"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        for f in ["1.jsonl", "a/2.jsonl", "a/b/3.jsonl", "c/4.jsonl"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        std::fs::write(dir.path().join("other/5.jsonl"), "").unwrap();
        std::os::unix::fs::symlink(dir.path().join("other"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(&root, root.join("a/loop")).unwrap();
        std::os::unix::fs::symlink("/nonexistent", root.join("dangling.jsonl")).unwrap();
        let r = root.to_string_lossy().into_owned();
        let mut got: Vec<String> = list_files(&r, |n| n.rsplit('.').next() == Some("jsonl"))
            .into_iter()
            .map(|p| p.trim_start_matches(&format!("{r}/")).to_owned())
            .collect();
        // Within one folder the OS order rules; across levels, shallower first.
        let depth = |p: &String| p.matches('/').count();
        assert!(got.windows(2).all(|w| depth(&w[0]) <= depth(&w[1])));
        got.sort();
        assert_eq!(
            got,
            [
                "1.jsonl",
                "a/2.jsonl",
                "a/b/3.jsonl",
                "c/4.jsonl",
                "dangling.jsonl",
            ]
        );
        // D95: the links are entries, never walked: the folder outside the root and the loop stay unread.
        assert_eq!(
            list_files(&r, |n| n.ends_with("link") || n.ends_with("loop")).len(),
            2
        );
        // The root itself may be reached through a link (an aliased folder).
        let alias = dir.path().join("alias").to_string_lossy().into_owned();
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert_eq!(
            list_files(&alias, |n| n.rsplit('.').next() == Some("jsonl")).len(),
            5
        );
        std::fs::set_permissions(root.join("c"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let failed = list_files(&r, |_| true);
        std::fs::set_permissions(root.join("c"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            failed.is_empty(),
            "one unreadable folder empties the whole listing, as in TypeScript"
        );
    }

    #[test]
    fn scan_file_reads_appends_and_restarts_on_a_new_inode() {
        let dir = TestDir::new("scanfile");
        let path = dir.path().join("s.jsonl").to_string_lossy().into_owned();
        let mut cursor = Cursor::new();
        let mut seen = Vec::new();
        let mut bufs = Buffers::default();
        std::fs::write(&path, "a\nb").unwrap();
        let n = scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!((n, cursor[&path].offset), (3, 2.0));
        std::fs::write(&path, "a\nbc\n").unwrap(); // same inode, grew
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!(seen, ["a", "bc"]);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "z\n").unwrap();
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!(seen.last().map(String::as_str), Some("z"));
        assert_eq!(cursor[&path].offset, 2.0);
    }

    /// A file replaced by a LONGER one (a new file renamed over the name: an atomic write) is read from the
    /// start: the file identity tells it from an append, which only the size could not (Windows reads it as
    /// the file index, NOM-330).
    #[test]
    fn a_file_replaced_by_a_longer_one_is_read_from_the_start() {
        let dir = TestDir::new("scanreplace");
        let path = dir.path().join("s.jsonl").to_string_lossy().into_owned();
        let mut cursor = Cursor::new();
        let mut seen = Vec::new();
        let mut bufs = Buffers::default();
        std::fs::write(&path, "a\n").unwrap();
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        let tmp = dir.path().join("s.tmp");
        std::fs::write(&tmp, "b\nc\n").unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        scan_file(&path, &mut cursor, &mut bufs, &mut |l, _| {
            seen.push(l.to_owned());
        })
        .unwrap();
        assert_eq!(seen, ["a", "b", "c"]);
        assert_eq!(cursor[&path].offset, 4.0);
    }

    /// A home whose path is not ASCII (a Korean user name, as `C:\\Users\\사용자` on Windows) is found from
    /// the environment and its transcripts read: the roots, the file open and the file index all take it.
    #[test]
    fn a_home_with_a_non_ascii_name_is_scanned() {
        let dir = TestDir::new("scan-korean-home");
        let home = dir.path().join("사용자").to_string_lossy().into_owned();
        let projects = format!("{home}/.claude/projects/p");
        std::fs::create_dir_all(&projects).unwrap();
        let at = "2026-01-01T00:00:00.000Z";
        std::fs::write(
            format!("{projects}/s.jsonl"),
            format!(
                "{{\"type\":\"user\",\"userType\":\"external\",\"sessionId\":\"s\",\"uuid\":\"u1\",\"timestamp\":\"{at}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n"
            ),
        )
        .unwrap();
        let env = |name: &str| (name == "HOME" || name == "USERPROFILE").then(|| home.clone());
        let roots = Roots::from_env(&env);
        let mut state =
            super::super::state::State::empty(super::super::state::Zone::named("UTC").unwrap());
        let mut cursor = Cursor::new();
        scan_all(
            &mut state,
            &mut cursor,
            &roots,
            0.0,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        assert!(state.has_agent(Agent::Claude));
        assert_eq!(cursor.len(), 1, "{cursor:?}");
    }

    /// On a fresh scan every row's quarter hours add up to its day, but for the thread whose transcript is
    /// gone: only its start and one lifetime total are known.
    #[test]
    fn a_fresh_scan_has_every_quarter_except_of_guessed_times() {
        let dir = TestDir::new("scan-quarters");
        let home = dir.path().join("home").to_string_lossy().into_owned();
        let write = |folder: &str, name: &str, lines: &[String]| {
            let folder = format!("{home}/{folder}");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(format!("{folder}/{name}"), lines.join("\n") + "\n").unwrap();
        };
        let reply = |at: &str, id: &str, out: u32| {
            format!(
                r#"{{"type":"assistant","sessionId":"s","requestId":"r","timestamp":"2026-01-01T{at}.000Z","message":{{"id":"{id}","model":"m","usage":{{"input_tokens":3,"output_tokens":{out},"cache_read_input_tokens":7}}}}}}"#
            )
        };
        write(
            ".claude/projects/p",
            "s.jsonl",
            &[
                reply("00:14:59", "a", 5),
                reply("00:15:01", "a", 9),
                reply("09:00:00", "b", 1),
            ],
        );
        let used = |at: &str, total: u32| {
            format!(
                r#"{{"timestamp":"2026-01-01T{at}.000Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":100,"cached_input_tokens":40,"output_tokens":30,"reasoning_output_tokens":10}}}}}}}}"#
            )
        };
        write(
            ".codex/sessions/2026/01/01",
            "rollout-2026-01-01T00-00-00-11111111-1111-4111-8111-111111111111.jsonl",
            &[used("01:00:00", 130), used("02:00:00", 260)],
        );
        let env = |name: &str| (name == "HOME" || name == "USERPROFILE").then(|| home.clone());
        let roots = Roots::from_env(&env);
        let scan = || {
            let zone = super::super::state::Zone::named("UTC").unwrap();
            let mut state = super::super::state::State::empty(zone);
            scan_all(
                &mut state,
                &mut Cursor::new(),
                &roots,
                0.0,
                &AtomicBool::new(false),
                &mut |_, _| {},
            );
            state
        };
        let state = scan();
        assert!(state.has_agent(Agent::Claude) && state.has_agent(Agent::Codex));
        for row in state.rows() {
            assert!(row.quarters_add_up(), "{row:?}");
            assert_eq!(row.hot.as_ref().unwrap().q.len(), 2, "{row:?}");
        }

        let db = rusqlite::Connection::open(format!("{home}/.codex/state_5.sqlite")).unwrap();
        db.execute_batch(
            "create table threads (id text, rollout_path text, created_at integer, tokens_used integer, model text, source text);
             insert into threads values ('gone', '/nowhere/rollout.jsonl', 1767268800, 500, 'm', 'cli');",
        )
        .unwrap();
        drop(db);
        let state = scan();
        for row in state.rows() {
            assert_eq!(row.quarters_add_up(), row.a == "claude", "{row:?}");
        }
    }

    /// Chats the Codex app imported from another agent leave no trace in the day table, whether their
    /// rollout is there or only their database rows are; a turn added to one in Codex counts.
    #[test]
    fn imported_codex_chats_are_not_activity() {
        const ID: &str = "11111111-1111-4111-8111-111111111111";
        let dir = TestDir::new("scan-imports");
        let home = dir.path().join("home").to_string_lossy().into_owned();
        let folder = format!("{home}/.codex/sessions/2026/01/01");
        std::fs::create_dir_all(&folder).unwrap();
        let rollout = format!("{folder}/rollout-2026-01-01T00-00-00-{ID}.jsonl");
        let row = |payload: &str| {
            format!(
                "{{\"timestamp\":\"2026-01-01T01:00:00.000Z\",\"type\":\"event_msg\",\"payload\":{payload}}}\n"
            )
        };
        let mut text = row(r#"{"type":"task_started","turn_id":"external-import-turn-1"}"#);
        text += &row(
            r#"{"type":"token_count","info":{"total_token_usage":{"total_tokens":900},"last_token_usage":{"input_tokens":0,"output_tokens":0}}}"#,
        );
        std::fs::write(&rollout, &text).unwrap();
        let db = |name: &str, sql: &str| {
            rusqlite::Connection::open(format!("{home}/.codex/{name}"))
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        };
        // An imported thread whose rollout is gone.
        db(
            "state_5.sqlite",
            "create table threads (id text, rollout_path text, created_at integer, tokens_used integer, model text, source text);
             insert into threads values ('gone', '/nowhere/rollout.jsonl', 1767268800, 0, null, 'vscode');",
        );
        db(
            "thread_history_1.sqlite",
            "create table thread_turns (thread_id text, turn_id text, started_at integer);
             insert into thread_turns values ('gone', 'external-import-turn-1', 1767268800);",
        );
        let env = |name: &str| (name == "HOME" || name == "USERPROFILE").then(|| home.clone());
        let roots = Roots::from_env(&env);
        let scan = || {
            let zone = super::super::state::Zone::named("UTC").unwrap();
            let mut state = super::super::state::State::empty(zone);
            scan_all(
                &mut state,
                &mut Cursor::new(),
                &roots,
                0.0,
                &AtomicBool::new(false),
                &mut |_, _| {},
            );
            state
        };
        assert!(!scan().has_agent(Agent::Codex), "imports only");

        text += &row(r#"{"type":"task_started","turn_id":"own-turn"}"#);
        std::fs::write(&rollout, &text).unwrap();
        let state = scan();
        let days: Vec<_> = state.rows().map(|r| (r.s, r.t)).collect();
        assert_eq!(days, [(1, 1)], "one session with one turn of its own");
    }

    /// A compaction's request is only in its usage record. It counts once; what an engine without records
    /// counted stays as it is when the file is read again from the top, and new requests count from there.
    #[test]
    fn codex_usage_records_add_the_compactions_and_never_count_twice() {
        const ID: &str = "11111111-1111-4111-8111-111111111111";
        let dir = TestDir::new("scan-records");
        let home = dir.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(format!("{home}/sessions")).unwrap();
        let rollout = format!("{home}/sessions/rollout-1-{ID}.jsonl");
        let roots = Roots {
            codex: home,
            ..Roots::default()
        };
        let line = |ty: &str, payload: &str| {
            format!(
                "{{\"timestamp\":\"2026-01-01T01:00:00.000Z\",\"type\":\"{ty}\",\"payload\":{payload}}}\n"
            )
        };
        let record = |response: &str, input: u32| {
            let payload = format!(
                r#"{{"thread_id":"{ID}","response_id":"{response}","usage":{{"input_tokens":{input},"output_tokens":0}}}}"#
            );
            line("token_usage_record", &payload)
        };
        let count = |total: u32, input: u32| {
            let payload = format!(
                r#"{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
            );
            line("event_msg", &payload)
        };
        let scan = |state: &mut super::super::state::State, cursor: &mut Cursor| {
            let stop = AtomicBool::new(false);
            scan_all(state, cursor, &roots, 0.0, &stop, &mut |_, _| {});
        };
        let empty = || {
            let zone = super::super::state::Zone::named("UTC").unwrap();
            super::super::state::State::empty(zone)
        };
        let input = |state: &super::super::state::State| {
            assert!(state.rows().all(super::super::state::Row::quarters_add_up));
            let sums = state.rows().flat_map(|r| &r.u).map(|(_, m)| m.i);
            js_number_text(sums.sum())
        };

        let rows = count(100, 100) + &count(120, 20);
        let mut text = count(100, 100) + &record("a", 20) + &count(120, 20);
        text += &(record("compaction", 5000) + &count(120, 0));
        // As an engine without records left it: the two rows, read to the end of the file.
        std::fs::write(&rollout, &rows).unwrap();
        let (mut old, mut old_cursor) = (empty(), Cursor::new());
        scan(&mut old, &mut old_cursor);
        assert_eq!(input(&old), "120");
        std::fs::write(&rollout, &text).unwrap();
        old_cursor[0].offset = js_num(u64::try_from(text.len()).unwrap());

        let (mut new, mut cursor) = (empty(), Cursor::new());
        scan(&mut new, &mut cursor);
        assert_eq!(input(&new), "5120");
        scan(&mut new, &mut Cursor::new());
        assert_eq!(input(&new), "5120", "read again from the top");

        scan(&mut old, &mut Cursor::new());
        assert_eq!(input(&old), "120", "what was counted stays");
        text += &(record("b", 7) + &count(127, 7) + &record("compaction-2", 1000) + &count(127, 0));
        std::fs::write(&rollout, &text).unwrap();
        scan(&mut old, &mut old_cursor);
        assert_eq!(input(&old), "1127", "from now on both kinds count");
        scan(&mut old, &mut Cursor::new());
        assert_eq!(input(&old), "1127");

        // Codex moved the file and went on in it before the next scan: new requests and compactions count, the
        // compaction an engine without records passed over still does not.
        text += &(record("compaction-3", 300) + &count(127, 0) + &record("c", 3) + &count(130, 3));
        text += &(record("compaction-4", 40) + &count(130, 0));
        std::fs::write(&rollout, &text).unwrap();
        scan(&mut old, &mut Cursor::new());
        assert_eq!(input(&old), "1470");
        scan(&mut old, &mut Cursor::new());
        assert_eq!(input(&old), "1470");
    }

    /// The passed-over compaction can be the first thing in the file, before any row.
    #[test]
    fn a_compaction_an_older_engine_passed_over_stays_out_wherever_it_is() {
        const ID: &str = "11111111-1111-4111-8111-111111111111";
        let dir = TestDir::new("scan-records-first");
        let home = dir.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(format!("{home}/sessions")).unwrap();
        let rollout = format!("{home}/sessions/rollout-1-{ID}.jsonl");
        let at = "2026-01-01T01:00:00.000Z";
        let record = format!(
            r#"{{"timestamp":"{at}","type":"token_usage_record","payload":{{"thread_id":"{ID}","response_id":"r","usage":{{"input_tokens":5000,"output_tokens":0}}}}}}"#
        );
        let count = |total: u32, input: u32| {
            format!(
                r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"total_tokens":{total}}},"last_token_usage":{{"input_tokens":{input},"output_tokens":0}}}}}}}}"#
            )
        };
        let roots = Roots {
            codex: home,
            ..Roots::default()
        };
        let zone = super::super::state::Zone::named("UTC").unwrap();
        let mut state = super::super::state::State::empty(zone);
        for text in [
            format!("{}\n", count(100, 100)),
            format!("{record}\n{}\n{}\n", count(0, 0), count(100, 100)),
        ] {
            std::fs::write(&rollout, text).unwrap();
            let stop = AtomicBool::new(false);
            let mut cursor = Cursor::new();
            scan_all(&mut state, &mut cursor, &roots, 0.0, &stop, &mut |_, _| {});
        }
        let sums = state.rows().flat_map(|r| &r.u).map(|(_, m)| m.i);
        assert_eq!(js_number_text(sums.sum()), "100");
    }

    /// A zstd frame holding `text` (256..65791 bytes) as one raw block: single segment, a 2-byte content
    /// size (stored as size - 256), no checksum.
    fn raw_zst(text: &str) -> (String, Vec<u8>) {
        let len = text.len();
        let mut zst = vec![0x28, 0xb5, 0x2f, 0xfd, 0x60];
        zst.extend_from_slice(&u16::try_from(len - 256).unwrap().to_le_bytes());
        let block = 1 | (u32::try_from(len).unwrap() << 3);
        zst.extend_from_slice(&block.to_le_bytes()[..3]);
        zst.extend_from_slice(text.as_bytes());
        (text.to_owned(), zst)
    }

    #[test]
    fn a_frame_asking_for_a_window_past_the_cap_feeds_nothing() {
        // D95 (F5b): a frame whose header asks for a window (16 MiB, no single segment) over the 8 MiB cap is
        // refused before anything is reserved; the same frame at 8 MiB decodes.
        let frame = |window_descriptor: u8| {
            let mut zst = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, window_descriptor];
            let block = 1 | (3u32 << 3); // last block, raw, 3 bytes
            zst.extend_from_slice(&block.to_le_bytes()[..3]);
            zst.extend_from_slice(b"ok\n");
            zst
        };
        let dir = TestDir::new("scanwindow");
        let mut bufs = Buffers::default();
        for (descriptor, want) in [(14u8 << 3, None), (13u8 << 3, Some("ok"))] {
            let path = dir
                .path()
                .join(format!("w{descriptor}.jsonl.zst"))
                .to_string_lossy()
                .into_owned();
            std::fs::write(&path, frame(descriptor)).unwrap();
            let mut seen = Vec::new();
            let read = scan_file(&path, &mut Cursor::new(), &mut bufs, &mut |l, _| {
                seen.push(l.to_owned());
            });
            assert_eq!(read.is_ok(), want.is_some(), "{descriptor}");
            assert_eq!(seen.first().map(String::as_str), want, "{descriptor}");
        }
    }

    #[test]
    fn a_zst_rollout_is_decoded_only_up_to_the_cap() {
        // D95. A zstd frame holding `text` as one raw block: single segment, a 2-byte content size (stored as
        // size - 256), no checksum.
        let (text, zst) = raw_zst(&format!("{}\nlast\n", "x".repeat(300)));
        let len = text.len();
        let dir = TestDir::new("scanzst");
        let path = dir
            .path()
            .join("r.jsonl.zst")
            .to_string_lossy()
            .into_owned();
        std::fs::write(&path, &zst).unwrap();
        let cap = u64::try_from(len).unwrap();
        let mut bufs = Buffers::default();
        let mut cursor = Cursor::new();
        let mut seen = Vec::new();
        // One byte over the cap: an error and nothing fed, but the file is remembered at its size, so the
        // next cycle skips it without decoding (F5); a rewrite of it (another size) is tried afresh.
        let over = scan_file_capped(
            &path,
            &mut cursor,
            &mut bufs,
            &mut |l, _| seen.push(l.to_owned()),
            cap - 1,
        );
        assert!(over.is_err());
        assert!(seen.is_empty(), "{seen:?}");
        assert_eq!(
            cursor[&path].offset,
            js_num(u64::try_from(zst.len()).unwrap())
        );
        let skipped = scan_file_capped(
            &path,
            &mut cursor,
            &mut bufs,
            &mut |l, _| seen.push(l.to_owned()),
            cap,
        );
        assert_eq!(skipped.unwrap(), 0, "unchanged: not decoded again");
        assert!(seen.is_empty(), "{seen:?}");
        // Rewritten (another size): read afresh, under a cap it fits.
        let (text, zst) = raw_zst(&format!("{}\nlast\n", "y".repeat(400)));
        std::fs::write(&path, &zst).unwrap();
        let fed = scan_file_capped(
            &path,
            &mut cursor,
            &mut bufs,
            &mut |l, _| seen.push(l.to_owned()),
            u64::try_from(text.len()).unwrap(),
        );
        assert_eq!(fed.unwrap(), u64::try_from(zst.len()).unwrap());
        assert_eq!(seen.last().map(String::as_str), Some("last"));
        assert_eq!(seen.len(), 2);
        assert_eq!(
            MAX_ZST_DECODED_BYTES,
            crate::activity::codex::FORK_PARENT_MAX_BYTES
        );
    }
}
