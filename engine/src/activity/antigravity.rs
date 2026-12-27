//! Google Antigravity (desktop app + `agy` CLI) history (`core/activity-antigravity.ts`). Each conversation
//! is a SQLite db `~/.gemini/{antigravity,antigravity-cli,antigravity-ide}/conversations/<uuid>.db`
//! holding protobuf blobs (Windsurf `exa.*` protos). `.pb` conversations need the live language server
//! and are skipped.
//!
//! TOKENS: `gen_metadata.data` → 1 (`chat_model`) → 4 (`ModelUsageStats`): 1 = model enum, 2 = input
//! (uncached), 3 = output total (= 9 + 10), 4 = cache write, 5 = cache read, 9 = thinking, 10 = visible
//! output; zeros are omitted. `chat_model` 17 (`retry_infos`) and `steps.metadata` 9 REPEAT that usage, so
//! `gen_metadata`'s primary usage is the only source. TIME: `chat_model` 9.4 (`created_at`) when present,
//! else the earliest `steps.metadata` 1 of the generation's step indices (root field 2, packed), else
//! `trajectory_metadata_blob` 2. TURNS: steps with `step_type` 14 (`USER_INPUT`), timed by metadata 1.
//!
//! IDS: `ag:<uuid>:<gen idx>` / `ag:t:<uuid>:<step idx>`: stable, so a conversation present in two roots,
//! or re-read after it grew, never counts twice. A db is re-opened only when its `.db` or `-wal`
//! size/mtime changed. Any decode error skips that row, never the scan.
//!
//! FORKS: `/fork` and the app's fork copy the history into a new db. Its `parent_references` name the
//! conversation it came from (`exa.cortex_pb.CortexTrajectoryReference`: 6 = conversation id, 1 = trajectory
//! id). A turn or reply that the named conversation also has, at the same millisecond and with the same
//! usage, is a copy and is not counted. This is read from agy's own schema; no forked db has been seen yet.
//! When the original is gone, or a fork changes what is compared, the fork counts in full, as it always did.
//! Copies counted before this rule stay in their rows.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::js::js_eq;
use super::scan::{Cursor, CursorEntry, Ino, Scan};
use super::sqlite::{ScanDb, SqlValue};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::base::fsx;
use crate::base::json::js_number_text;
use crate::base::jsstr::{is_js_whitespace, js_trim};

// ── a minimal protobuf reader ───────────────────────────────────────────────────────────────────
// Decodes ONE message level; nested messages are decoded explicitly at known paths (max depth 4), so
// there is no recursion to bound. Numbers are JavaScript doubles, built the way TypeScript built them
// (exact below 2^53, plenty for token counts).

/// Why a blob is not a message (the TypeScript error texts).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DecodeError {
    #[error("truncated varint")]
    TruncatedVarint,
    #[error("varint too long")]
    VarintTooLong,
    #[error("field 0")]
    FieldZero,
    #[error("truncated bytes")]
    TruncatedBytes,
    #[error("truncated fixed")]
    TruncatedFixed,
    #[error("wire type {}", js_number_text(*.0))]
    WireType(f64),
}

/// One field's value: a varint, or a length-delimited slice (fixed32/fixed64 are skipped).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'b> {
    Varint(f64),
    Bytes(&'b [u8]),
}

/// `(field number, value)`.
pub type Field<'b> = (f64, Value<'b>);

fn varint(buf: &[u8], mut pos: usize) -> Result<(f64, usize), DecodeError> {
    let (mut value, mut scale) = (0.0f64, 1.0f64);
    for _ in 0..10 {
        let byte = *buf.get(pos).ok_or(DecodeError::TruncatedVarint)?;
        pos += 1;
        value += f64::from(byte & 0x7f) * scale;
        if byte & 0x80 == 0 {
            return Ok((value, pos));
        }
        scale *= 128.0;
    }
    Err(DecodeError::VarintTooLong)
}

/// `decode(b)`: one message level.
///
/// # Errors
///
/// A truncated value, field 0, or a group/unknown wire type.
pub fn decode(buf: &[u8]) -> Result<Vec<Field<'_>>, DecodeError> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let (tag, next) = varint(buf, pos)?;
        pos = next;
        let field = (tag / 8.0).floor();
        let wire = tag % 8.0;
        if js_eq(field, 0.0) {
            return Err(DecodeError::FieldZero);
        }
        if js_eq(wire, 0.0) {
            let (value, next) = varint(buf, pos)?;
            pos = next;
            out.push((field, Value::Varint(value)));
        } else if js_eq(wire, 2.0) {
            let (len, next) = varint(buf, pos)?;
            pos = next;
            #[expect(
                clippy::cast_precision_loss,
                reason = "a slice length is far below 2^53; compared the way TypeScript compared"
            )]
            let fits = (pos as f64) + len <= buf.len() as f64;
            if !fits {
                return Err(DecodeError::TruncatedBytes);
            }
            let end = pos
                + crate::base::jsstr::js_exact_integer(len)
                    .and_then(|l| usize::try_from(l).ok())
                    .ok_or(DecodeError::TruncatedBytes)?;
            let value = buf.get(pos..end).ok_or(DecodeError::TruncatedBytes)?;
            out.push((field, Value::Bytes(value)));
            pos = end;
        } else if js_eq(wire, 1.0) || js_eq(wire, 5.0) {
            pos += if js_eq(wire, 1.0) { 8 } else { 4 };
            if pos > buf.len() {
                return Err(DecodeError::TruncatedFixed);
            }
        } else {
            return Err(DecodeError::WireType(wire));
        }
    }
    Ok(out)
}

/// The first length-delimited occurrence of field `n`.
fn bytes<'b>(f: &[Field<'b>], n: f64) -> Option<&'b [u8]> {
    f.iter().find_map(|(k, v)| match v {
        Value::Bytes(b) if js_eq(*k, n) => Some(*b),
        _ => None,
    })
}

/// The LAST varint occurrence of field `n` (protobuf's scalar rule); absent is 0.
fn int(f: &[Field<'_>], n: f64) -> f64 {
    f.iter()
        .rev()
        .find_map(|(k, v)| match v {
            Value::Varint(x) if js_eq(*k, n) => Some(*x),
            _ => None,
        })
        .unwrap_or(0.0)
}

/// Field `n` as UTF-8 text (`TextDecoder`: a leading BOM dropped, bad bytes replaced), trimmed; blank
/// is none.
fn text(f: &[Field<'_>], n: f64) -> Option<String> {
    let b = bytes(f, n)?;
    let b = b.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(b);
    let decoded = String::from_utf8_lossy(b);
    let t = js_trim(&decoded);
    (!t.is_empty()).then(|| t.to_owned())
}

/// A `google.protobuf.Timestamp`-shaped `{1: seconds, 2: nanos}` → epoch ms; none when absent or s ≤ 0.
fn ts_ms(b: Option<&[u8]>) -> Result<Option<f64>, DecodeError> {
    let Some(b) = b else { return Ok(None) };
    let f = decode(b)?;
    let s = int(&f, 1.0);
    Ok((s > 0.0).then(|| s * 1000.0 + (int(&f, 2.0).min(999_999_999.0) / 1e6).floor()))
}

// ── model names ─────────────────────────────────────────────────────────────────────────────────

/// Placeholder enums seen without a label, from ccusage's antigravity adapter.
fn placeholder(n: f64) -> Option<&'static str> {
    Some(match crate::base::jsstr::js_exact_integer(n)? {
        318 => "gemini-3.8-flash-high",
        319 => "gemini-3.8-flash-medium",
        320 => "gemini-3.8-flash-low",
        298 => "gemini-3.7-flash-high",
        299 => "gemini-3.7-flash-medium",
        300 => "gemini-3.7-flash-low",
        71 => "gemini-3.6-flash-high",
        72 => "gemini-3.6-flash-medium",
        73 => "gemini-3.6-flash-low",
        16 | 36 | 37 => "gemini-3.1-pro",
        35 => "claude-sonnet-4-6",
        26 => "claude-opus-4-6",
        _ => return None,
    })
}

/// `agModel`: "Gemini 3.8 Flash (High)" → "gemini-3.8-flash-high"; no label → the usage's model enum
/// (1000 + Mxxx).
pub fn ag_model(label: Option<&str>, enum_id: f64) -> Option<String> {
    if let Some(label) = label {
        let lower = label.to_lowercase().replace(['(', ')'], " ");
        let words: Vec<&str> = js_trim(&lower)
            .split(is_js_whitespace)
            .filter(|w| !w.is_empty())
            .collect();
        return Some(words.join("-"));
    }
    if enum_id >= 1000.0 {
        let n = enum_id - 1000.0;
        return Some(placeholder(n).map_or_else(
            || format!("model_placeholder_m{}", js_number_text(n)),
            str::to_owned,
        ));
    }
    (enum_id > 0.0).then(|| format!("antigravity-model-{}", js_number_text(enum_id)))
}

// ── one conversation db ─────────────────────────────────────────────────────────────────────────

/// `asBytes(x)`: a blob is its bytes; a falsy cell is nothing; any other cell became
/// `new Uint8Array(x)`, a run of zero bytes (which never decodes: field 0) or a `RangeError`.
enum Cell<'b> {
    Nothing,
    Bytes(&'b [u8]),
    Broken,
}

fn as_bytes(v: &SqlValue) -> Cell<'_> {
    match v {
        SqlValue::Blob(b) => Cell::Bytes(b),
        v if !v.truthy() => Cell::Nothing,
        v => {
            let n = v.to_number();
            if n.is_nan() || n.trunc() == 0.0 {
                Cell::Bytes(&[])
            } else {
                Cell::Broken
            }
        }
    }
}

fn step_key(n: f64) -> u64 {
    if n == 0.0 {
        0
    } else if n.is_nan() {
        f64::NAN.to_bits()
    } else {
        n.to_bits()
    }
}

/// What a fork's copy of a turn or reply has in common with the original: its time and its usage (none for a
/// turn), as bits.
type CopyKey = (u64, [u64; 5]);

fn copy_key(ev: &Event<'_>) -> CopyKey {
    let t = ev.tokens.unwrap_or_default();
    (
        ev.ts.to_bits(),
        [t.i, t.o, t.cw, t.cr, t.r].map(f64::to_bits),
    )
}

/// A conversation has one parent; a damaged db with more is not followed further than this.
const MAX_PARENTS: usize = 8;

/// The conversations this db says it came from. None without the table (an older agy).
fn parents(db: &ScanDb, uuid: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let _ = db.rows("select data from parent_references", f64::NAN, &mut |row| {
        let [SqlValue::Blob(data)] = row else { return };
        let Ok(f) = decode(data) else { return };
        for id in [text(&f, 6.0), text(&f, 1.0)].into_iter().flatten() {
            // A plain lowercase uuid only: it becomes a file name.
            if id != uuid && ids.len() < MAX_PARENTS && is_uuid(&id) {
                ids.insert(id);
            }
        }
    });
    ids
}

/// Every turn and reply of the conversations `db` was forked from, wherever under `gemini` they are.
fn originals(db: &ScanDb, uuid: &str, gemini: &str) -> HashSet<CopyKey> {
    let mut keys = HashSet::new();
    for parent in parents(db, uuid) {
        for app in AG_APPS {
            let path = format!("{gemini}/{app}/conversations/{parent}.db");
            if let Some(original) = ScanDb::open(&path) {
                let _ = read_db(&original, &parent, &mut |ev| {
                    keys.insert(copy_key(ev));
                });
            }
        }
    }
    keys
}

/// `readAntigravityDb`: every event in one conversation db. A bad row is skipped; a missing `steps` or
/// `gen_metadata` table is an error (the db is retried next scan).
fn read_db(
    db: &ScanDb,
    uuid: &str,
    sink: &mut dyn FnMut(&Event<'_>),
) -> Result<(), rusqlite::Error> {
    let mut step_ts: HashMap<u64, f64> = HashMap::new();
    db.rows(
        "select idx, step_type, metadata from steps",
        f64::NAN,
        &mut |row| {
            let [idx, step_type, metadata] = row else {
                return;
            };
            let t = match as_bytes(metadata) {
                Cell::Nothing => Ok(None),
                Cell::Bytes(b) => decode(b).and_then(|f| ts_ms(bytes(&f, 1.0))),
                Cell::Broken => Err(DecodeError::FieldZero),
            };
            let Ok(Some(t)) = t else { return };
            step_ts.insert(step_key(idx.to_number()), t);
            if js_eq(step_type.to_number(), 14.0) {
                sink(&Event {
                    ts: t,
                    timing: Timing::Own,
                    agent: Agent::Antigravity,
                    session_id: Cow::Borrowed(uuid),
                    kind: Kind::Turn,
                    id: format!("ag:t:{uuid}:{}", idx.template()),
                    model: None,
                    tokens: None,
                });
            }
        },
    )?;
    let mut traj: Option<f64> = None;
    let mut stopped = false;
    let _ = db.rows(
        "select data from trajectory_metadata_blob",
        f64::NAN,
        &mut |row| {
            if stopped || traj.is_some() {
                return; // `??=` does not evaluate once set; an earlier throw ended the loop
            }
            let [data] = row else { return };
            let t = match as_bytes(data) {
                Cell::Bytes(b) => decode(b).and_then(|f| ts_ms(bytes(&f, 2.0))),
                Cell::Nothing | Cell::Broken => Err(DecodeError::FieldZero),
            };
            match t {
                Ok(t) => traj = t,
                Err(_) => stopped = true,
            }
        },
    );
    db.rows("select idx, data from gen_metadata", f64::NAN, &mut |row| {
        let [idx, data] = row else { return };
        if let Ok(Some(ev)) = generation(uuid, idx, data, &step_ts, traj) {
            sink(&ev);
        }
    })
}

/// One `gen_metadata` row as an event; `Ok(None)` for a row with nothing to count or no time.
///
/// # Errors
///
/// The blob is not the message it should be (the row is skipped).
pub fn generation<'u, S: std::hash::BuildHasher>(
    uuid: &'u str,
    idx: &SqlValue,
    data: &SqlValue,
    step_ts: &HashMap<u64, f64, S>,
    traj: Option<f64>,
) -> Result<Option<Event<'u>>, DecodeError> {
    let Cell::Bytes(data) = as_bytes(data) else {
        return Err(DecodeError::FieldZero);
    };
    let root = decode(data)?;
    let cm = decode(bytes(&root, 1.0).ok_or(DecodeError::FieldZero)?)?;
    let Some(usage) = bytes(&cm, 4.0) else {
        return Ok(None);
    };
    let u = decode(usage)?;
    let r9 = int(&u, 9.0);
    let has10 = u.iter().any(|(n, _)| js_eq(*n, 10.0));
    let tokens = Tokens {
        i: int(&u, 2.0),
        o: if has10 {
            int(&u, 10.0)
        } else {
            (int(&u, 3.0) - r9).max(0.0)
        },
        cw: int(&u, 4.0),
        cr: int(&u, 5.0),
        r: r9,
    };
    if tokens.i == 0.0 && tokens.o == 0.0 && tokens.cw == 0.0 && tokens.cr == 0.0 && r9 == 0.0 {
        return Ok(None); // a model-only row
    }
    let mut ts = match bytes(&cm, 9.0) {
        Some(gi) => ts_ms(bytes(&decode(gi)?, 4.0))?,
        None => None,
    };
    if ts.is_none() {
        for (n, v) in &root {
            if !js_eq(*n, 2.0) {
                continue;
            }
            let mut idxs = Vec::new();
            match v {
                Value::Varint(x) => idxs.push(*x),
                Value::Bytes(b) => {
                    let mut p = 0;
                    while p < b.len() {
                        let (x, next) = varint(b, p)?;
                        idxs.push(x);
                        p = next;
                    }
                }
            }
            for i in idxs {
                if let Some(t) = step_ts.get(&step_key(i))
                    && ts.is_none_or(|cur| *t < cur)
                {
                    ts = Some(*t);
                }
            }
        }
    }
    let (ts, timing) = match (ts, traj) {
        (Some(ts), _) => (ts, Timing::Own),
        (None, Some(started)) => (started, Timing::Guessed), // only the conversation's start
        (None, None) => return Ok(None),
    };
    Ok(Some(Event {
        ts,
        timing,
        agent: Agent::Antigravity,
        session_id: Cow::Borrowed(uuid),
        kind: Kind::Assistant,
        id: format!("ag:{uuid}:{}", idx.template()),
        model: ag_model(text(&cm, 21.0).as_deref(), int(&u, 1.0)).map(Cow::Owned),
        tokens: Some(tokens),
    }))
}

// ── all conversations ───────────────────────────────────────────────────────────────────────────

pub const AG_APPS: [&str; 3] = ["antigravity", "antigravity-cli", "antigravity-ide"];

/// `^<lowercase uuid>\.db$` → the uuid.
pub(crate) fn conversation_uuid(name: &str) -> Option<&str> {
    name.strip_suffix(".db").filter(|id| is_uuid(id))
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "deliberate: Node's stat numbers are doubles (`mtimeMs = sec * 1e3 + nsec / 1e6`)"
)]
#[cfg(unix)]
fn stat_numbers(m: &std::fs::Metadata) -> (f64, f64) {
    use std::os::unix::fs::MetadataExt as _;
    (
        m.len() as f64,
        m.mtime() as f64 * 1000.0 + m.mtime_nsec() as f64 / 1e6,
    )
}

#[cfg(windows)]
#[expect(
    clippy::cast_precision_loss,
    reason = "deliberate: Node's stat numbers are doubles"
)]
fn stat_numbers(m: &std::fs::Metadata) -> (f64, f64) {
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    (m.len() as f64, mtime)
}

/// `readAntigravity`: every conversation db of every surface under `gemini` (`~/.gemini`). An unchanged
/// fingerprint skips the db; a failed open or read leaves no cursor entry, so it is retried next scan.
pub fn read_antigravity(gemini: &str, cursor: &mut Cursor, scan: &mut Scan<'_>) {
    for app in AG_APPS {
        let dir = format!("{gemini}/{app}/conversations");
        let Ok(listing) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in listing.flatten() {
            if scan.stopping() {
                return;
            }
            let Some(name) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(uuid) = conversation_uuid(&name) else {
                continue;
            };
            let path = format!("{dir}/{name}");
            read_one(gemini, &path, uuid, cursor, scan);
            scan.saw(path);
        }
    }
}

fn read_one(gemini: &str, path: &str, uuid: &str, cursor: &mut Cursor, scan: &mut Scan<'_>) {
    let Ok((st, ino)) = fsx::metadata_and_inode(Path::new(path)) else {
        return;
    };
    let (size, mtime) = stat_numbers(&st);
    let (wal_size, wal_mtime) =
        std::fs::metadata(format!("{path}-wal")).map_or((0.0, 0.0), |w| stat_numbers(&w));
    let fp = format!(
        "{}:{}:{}:{}",
        js_number_text(size),
        js_number_text(mtime),
        js_number_text(wal_size),
        js_number_text(wal_mtime)
    );
    if cursor.get(path).and_then(|e| e.fp.as_deref()) == Some(fp.as_str()) {
        return;
    }
    let Some(db) = ScanDb::open(path) else {
        return;
    };
    let originals = originals(&db, uuid, gemini);
    let read = read_db(&db, uuid, &mut |ev| {
        if originals.is_empty() || !originals.contains(&copy_key(ev)) {
            scan.sink(ev);
        }
    });
    if read.is_ok() {
        cursor.insert(
            path.to_owned(),
            CursorEntry {
                ino: Ino::Exact(ino),
                offset: 0.0,
                cx: None,
                fp: Some(fp),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_bounds() {
        assert_eq!(decode(&[0x08, 0x80]), Err(DecodeError::TruncatedVarint));
        assert_eq!(decode(&[0x00, 0x01]), Err(DecodeError::FieldZero));
        assert_eq!(
            decode(&[0x0b]).map_err(|e| e.to_string()),
            Err("wire type 3".to_owned())
        );
        assert_eq!(
            decode(&[0x0a, 0x05, 0x01]),
            Err(DecodeError::TruncatedBytes)
        );
        assert_eq!(decode(&[0x0d, 0x01]), Err(DecodeError::TruncatedFixed));
        assert_eq!(
            decode(&[0x08, 0x96, 0x01, 0x12, 0x01, 0x41]).unwrap(),
            vec![(1.0, Value::Varint(150.0)), (2.0, Value::Bytes(b"A"))]
        );
        assert_eq!(
            decode(&[
                0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01
            ]),
            Err(DecodeError::VarintTooLong)
        );
    }

    #[test]
    fn model_names() {
        assert_eq!(
            ag_model(Some("Gemini 3.8 Flash (High)"), 0.0).as_deref(),
            Some("gemini-3.8-flash-high")
        );
        assert_eq!(
            ag_model(None, 1318.0).as_deref(),
            Some("gemini-3.8-flash-high")
        );
        assert_eq!(
            ag_model(None, 1999.0).as_deref(),
            Some("model_placeholder_m999")
        );
        assert_eq!(ag_model(None, 7.0).as_deref(), Some("antigravity-model-7"));
        assert_eq!(ag_model(None, 0.0), None);
        assert_eq!(ag_model(Some("()"), 0.0).as_deref(), Some(""));
    }

    /// Protobuf encoding for the decoder tests: a varint, and a message of `(field, value)` pairs.
    fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(u8::try_from(v & 0x7f).unwrap() | 0x80);
            v >>= 7;
        }
        out.push(u8::try_from(v).unwrap());
    }

    enum Pb<'a> {
        Int(u64),
        Bytes(&'a [u8]),
    }

    fn msg(fields: &[(u64, Pb<'_>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (n, v) in fields {
            match v {
                Pb::Int(x) => {
                    enc_varint(n << 3, &mut out);
                    enc_varint(*x, &mut out);
                }
                Pb::Bytes(b) => {
                    enc_varint((n << 3) | 2, &mut out);
                    enc_varint(u64::try_from(b.len()).unwrap(), &mut out);
                    out.extend_from_slice(b);
                }
            }
        }
        out
    }

    /// A generation's own time is its time; without one only the conversation's start is known.
    #[test]
    fn a_generation_dated_by_its_conversation_is_a_guess() {
        let usage = msg(&[(2, Pb::Int(5))]);
        let model = msg(&[(4, Pb::Bytes(&usage))]);
        let blob = SqlValue::Blob(msg(&[(1, Pb::Bytes(&model))]));
        let steps: HashMap<u64, f64> = HashMap::new();
        let read = |blob: &SqlValue, started: Option<f64>| {
            generation("u", &SqlValue::Integer(1), blob, &steps, started)
                .unwrap()
                .map(|e| (e.ts, e.timing))
        };
        assert_eq!(read(&blob, Some(9000.0)), Some((9000.0, Timing::Guessed)));
        assert_eq!(read(&blob, None), None);

        let at = msg(&[(1, Pb::Int(5))]);
        let info = msg(&[(4, Pb::Bytes(&at))]);
        let model = msg(&[(4, Pb::Bytes(&usage)), (9, Pb::Bytes(&info))]);
        let timed = SqlValue::Blob(msg(&[(1, Pb::Bytes(&model))]));
        assert_eq!(read(&timed, Some(9000.0)), Some((5000.0, Timing::Own)));
    }

    /// One conversation db: turns at `(step, second)`, replies at `(step, second, input)`, and its parent.
    fn conversation(
        dir: &Path,
        uuid: &str,
        turns: &[(i64, u64)],
        replies: &[(i64, u64, u64)],
        parent: Option<&str>,
    ) {
        std::fs::create_dir_all(dir).unwrap();
        let db = rusqlite::Connection::open(dir.join(format!("{uuid}.db"))).unwrap();
        db.execute_batch(
            "create table steps (idx integer, step_type integer, metadata blob);
             create table gen_metadata (idx integer, data blob);
             create table trajectory_metadata_blob (data blob);
             create table parent_references (idx integer, data blob);",
        )
        .unwrap();
        let step = |idx: i64, ty: i64, second: u64| {
            let at = msg(&[(1, Pb::Int(second))]);
            let metadata = msg(&[(1, Pb::Bytes(&at))]);
            db.execute(
                "insert into steps values (?, ?, ?)",
                rusqlite::params![idx, ty, metadata],
            )
            .unwrap();
        };
        for (idx, second) in turns {
            step(*idx, 14, *second);
        }
        for (idx, second, input) in replies {
            step(*idx, 15, *second);
            let usage = msg(&[(2, Pb::Int(*input))]);
            let model = msg(&[(4, Pb::Bytes(&usage))]);
            let steps = Pb::Int(u64::try_from(*idx).unwrap());
            let data = msg(&[(1, Pb::Bytes(&model)), (2, steps)]);
            db.execute(
                "insert into gen_metadata values (?, ?)",
                rusqlite::params![idx, data],
            )
            .unwrap();
        }
        if let Some(parent) = parent {
            let data = msg(&[(2, Pb::Int(1)), (6, Pb::Bytes(parent.as_bytes()))]);
            db.execute(
                "insert into parent_references values (0, ?)",
                rusqlite::params![data],
            )
            .unwrap();
        }
    }

    /// A fork counts what came after it. Without its original here, or without a named one, it counts in full.
    #[test]
    fn a_fork_counts_only_what_its_original_does_not_have() {
        use crate::activity::state::{State, Zone};
        const ORIGINAL: &str = "11111111-1111-4111-8111-111111111111";
        const FORK: &str = "22222222-2222-4222-8222-222222222222";
        let counted = |original: bool, parent: Option<&str>| {
            let dir = crate::base::fsx::testdir::TestDir::new("ag-fork");
            let folder = |app: &str| dir.path().join(app).join("conversations");
            if original {
                // The original went on after the fork, and lives in the other app.
                let (turns, replies) = ([(0, 100), (2, 300)], [(1, 101, 50), (3, 301, 9)]);
                conversation(&folder("antigravity"), ORIGINAL, &turns, &replies, None);
            }
            let (turns, replies) = ([(0, 100), (2, 200)], [(1, 101, 50), (3, 201, 7)]);
            conversation(&folder("antigravity-cli"), FORK, &turns, &replies, parent);
            let mut state = State::empty(Zone::named("UTC").unwrap());
            let stop = std::sync::atomic::AtomicBool::new(false);
            let mut checkpoint = |_: &State, _: &Cursor| {};
            let mut scan = Scan::new(&mut state, &stop, &mut checkpoint);
            read_antigravity(dir.path().to_str().unwrap(), &mut Cursor::new(), &mut scan);
            let turns: i64 = state.rows().map(|r| r.t).sum();
            let input: f64 = state.rows().flat_map(|r| &r.u).map(|(_, m)| m.i).sum();
            (turns, input)
        };
        assert_eq!(counted(true, Some(ORIGINAL)), (3, 66.0));
        assert_eq!(counted(false, Some(ORIGINAL)), (2, 57.0));
        assert_eq!(counted(true, None), (4, 116.0));
        assert_eq!(counted(true, Some("../../escape")), (4, 116.0));
    }

    /// AD-106: the decoder's field rules (ag.act.test › decoder bounds…): a scalar is the LAST varint
    /// occurrence (absent 0), bytes the FIRST length-delimited one, text trimmed UTF-8 (blank → none),
    /// wire types 1/5 skipped, varints exact to 2^53; `Timestamp` ms = s*1000 + floor(min(nanos,
    /// 999 999 999)/1e6), only for s > 0.
    #[test]
    fn decoder_field_rules() {
        assert_eq!(
            decode(&msg(&[(3, Pb::Int(1 << 40))])).unwrap(),
            vec![(3.0, Value::Varint(1_099_511_627_776.0))]
        );
        assert_eq!(
            decode(&msg(&[(1, Pb::Int((1 << 53) - 1))])).unwrap(),
            vec![(1.0, Value::Varint(9_007_199_254_740_991.0))]
        );
        // Fixed64 (wire 1) and fixed32 (wire 5) are skipped, not kept.
        let mut skipped = vec![0x09, 1, 2, 3, 4, 5, 6, 7, 8, 0x15, 1, 2, 3, 4];
        skipped.extend(msg(&[(4, Pb::Int(9))]));
        assert_eq!(decode(&skipped).unwrap(), vec![(4.0, Value::Varint(9.0))]);

        let f = msg(&[
            (1, Pb::Int(3)),
            (2, Pb::Bytes(b"first")),
            (1, Pb::Bytes(b"not a scalar")),
            (1, Pb::Int(5)),
            (2, Pb::Bytes(b"second")),
            (2, Pb::Int(7)),
            (5, Pb::Bytes(b"  \n gemini \t")),
            (6, Pb::Bytes(b" \n ")),
            (7, Pb::Bytes(b"\xef\xbb\xbfbom")),
        ]);
        let f = decode(&f).unwrap();
        assert_eq!(int(&f, 1.0), 5.0, "last varint wins");
        assert_eq!(int(&f, 2.0), 7.0, "bytes occurrences are not scalars");
        assert_eq!(int(&f, 9.0), 0.0, "absent is 0");
        assert_eq!(bytes(&f, 2.0), Some(&b"first"[..]), "first bytes win");
        assert_eq!(bytes(&f, 1.0), Some(&b"not a scalar"[..]));
        assert_eq!(bytes(&f, 9.0), None);
        assert_eq!(text(&f, 5.0).as_deref(), Some("gemini"));
        assert_eq!(text(&f, 6.0), None, "blank is none");
        assert_eq!(text(&f, 7.0).as_deref(), Some("bom"));
        assert_eq!(text(&f, 9.0), None);

        let ts = |fields: &[(u64, Pb<'_>)]| ts_ms(Some(&msg(fields))).unwrap();
        assert_eq!(
            ts(&[(1, Pb::Int(5)), (2, Pb::Int(1_999_999))]),
            Some(5001.0)
        );
        assert_eq!(
            ts(&[(1, Pb::Int(5)), (2, Pb::Int(5_000_000_000))]),
            Some(5999.0),
            "nanos clamp at 999 999 999"
        );
        assert_eq!(ts(&[(1, Pb::Int(5))]), Some(5000.0));
        assert_eq!(
            ts(&[(1, Pb::Int(4)), (1, Pb::Int(6))]),
            Some(6000.0),
            "last seconds"
        );
        assert_eq!(
            ts(&[(1, Pb::Int(0)), (2, Pb::Int(500_000_000))]),
            None,
            "s > 0 only"
        );
        assert_eq!(ts(&[(2, Pb::Int(500_000_000))]), None);
        assert_eq!(ts_ms(None).unwrap(), None);
        assert_eq!(ts_ms(Some(&[0x08])), Err(DecodeError::TruncatedVarint));
    }
}
