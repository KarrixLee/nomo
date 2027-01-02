//! NOM-166: the edit diff the phone shows before Allow (`permission.ts` `parseV4APatch`, `myers`,
//! `diffHunks`, `readOverwrittenText`, `buildPermissionDiff`, `renderV4A`, `previewDiff`,
//! `fitPermissionDiff`).
//!
//! One structured shape for Codex `apply_patch` (V4A text) and Claude Code `Edit`/`MultiEdit`/`Write`.
//! Neither source carries line numbers, so lines have none. A Delete File carries no content, so its
//! removed count is `null` (unknown) and the summary flags it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::base::json::JsonObject;
use crate::base::jsstr::{is_js_line_terminator, js_trim, utf16_len};
use crate::base::places::{DISK, Disk};

use super::questions::cap_wire_text;

/// Context lines kept around each change; changes whose context would overlap share one hunk.
const DIFF_CONTEXT_LINES: usize = 3;
/// Myers is abandoned past this many edits (about 1,000 changed lines): it bounds the O(D²) trace memory
/// (about 16 MB at the cap) and is the cap that bites in practice. The work cap is the backstop for the
/// O((N+M)·D) snake-following worst case. Over either cap the diff is one del block plus one add block.
const DIFF_MAX_EDITS: usize = 2000;
const DIFF_MAX_WORK: usize = 4_000_000;
/// A Write over an existing file diffs against it only up to this size (2 MiB covers a ~12k-line
/// `bun.lock`); bigger means no diff at all, never an all-additions card that reads as a new file.
pub const OVERWRITE_DIFF_MAX_BYTES: u64 = 2 << 20;
/// One preview line's text cap (code points): a minified line must not eat the whole frame.
const DIFF_LINE_MAX: usize = 240;
/// Soft cap on the preview's JSON (UTF-16 units), so the old-app `permissionDetail` keeps room.
const DIFF_PREVIEW_MAX_CHARS: usize = 1400;

/// One diff line's kind; serialised as `ctx` / `add` / `del`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Ctx,
    Add,
    Del,
}

/// One line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub t: LineKind,
    pub s: String,
}

/// One hunk: an optional V4A `@@` header and its lines.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffHunk {
    pub header: Option<String>,
    pub lines: Vec<DiffLine>,
}

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Modified,
    Added,
    Deleted,
    Renamed,
}

/// One file of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub kind: FileKind,
    pub added: usize,
    /// `None` = unknown (a deleted file's content is not in the patch).
    pub removed: Option<usize>,
    pub hunks: Vec<DiffHunk>,
    /// The rename source (kind `renamed` only). Serialised LAST: TypeScript assigns it after the object
    /// literal was built, so it follows `hunks` in key order.
    pub from: Option<String>,
}

/// `/^\*\*\* (Update|Add|Delete) File: (.+)$/` and `/^\*\*\* Move to: (.+)$/`: JavaScript's `.` never
/// matches a line terminator (a CRLF patch's `\r` defeats the match, as in TypeScript), and `.+` needs at
/// least one character.
fn header_rest<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(prefix)?;
    (!rest.is_empty() && !rest.chars().any(is_js_line_terminator)).then_some(rest)
}

/// `parseV4APatch`: never fails; unrecognised lines are skipped.
pub fn parse_v4a_patch(text: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    // Whether the current file has an open hunk (`hunk` in TypeScript is always the file's last one).
    let mut in_hunk = false;
    for line in text.split('\n') {
        let head = [
            ("*** Update File: ", FileKind::Modified),
            ("*** Add File: ", FileKind::Added),
            ("*** Delete File: ", FileKind::Deleted),
        ]
        .into_iter()
        .find_map(|(prefix, kind)| header_rest(line, prefix).map(|rest| (rest, kind)));
        if let Some((rest, kind)) = head {
            files.push(DiffFile {
                path: js_trim(rest).to_owned(),
                kind,
                added: 0,
                removed: (kind != FileKind::Deleted).then_some(0),
                hunks: Vec::new(),
                from: None,
            });
            in_hunk = false;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if let Some(to) = header_rest(line, "*** Move to: ") {
            file.from = Some(std::mem::replace(&mut file.path, js_trim(to).to_owned()));
            file.kind = FileKind::Renamed;
            continue;
        }
        if line.starts_with("***") {
            continue; // End Patch / End of File
        }
        if let Some(header) = line.strip_prefix("@@") {
            let header = js_trim(header);
            file.hunks.push(DiffHunk {
                header: (!header.is_empty()).then(|| header.to_owned()),
                lines: Vec::new(),
            });
            in_hunk = true;
            continue;
        }
        let t = match line.as_bytes().first() {
            Some(b'+') => LineKind::Add,
            Some(b'-') => LineKind::Del,
            Some(b' ') => LineKind::Ctx,
            // ponytail: a bare "" context line is dropped; Codex models emit " " for those.
            _ => continue,
        };
        if !in_hunk {
            file.hunks.push(DiffHunk::default());
            in_hunk = true;
        }
        let s = line.get(1..).unwrap_or("").to_owned();
        if let Some(hunk) = file.hunks.last_mut() {
            hunk.lines.push(DiffLine { t, s });
        }
        match t {
            LineKind::Add => file.added += 1,
            LineKind::Del => {
                if let Some(removed) = file.removed.as_mut() {
                    *removed += 1;
                }
            }
            LineKind::Ctx => {}
        }
    }
    files
}

/// Myers O(ND) shortest edit script between two id arrays, or `None` past the caps.
#[expect(
    clippy::many_single_char_names,
    reason = "Myers' own names (a, b, n, m, v, k, x, y): renamed, the algorithm would no longer read against the paper or the TypeScript"
)]
fn myers(a: &[u32], b: &[u32]) -> Option<Vec<LineKind>> {
    let (n, m) = (a.len(), b.len());
    // Diagonals k = x - y run from -(n+m) to n+m; `off` shifts them to valid indices, exactly as the
    // TypeScript Int32Array does.
    let off = n + m + 1;
    let mut v = vec![0_usize; 2 * off + 1];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let mut work = 0_usize;
    for d in 0..=(n + m) {
        if d > DIFF_MAX_EDITS {
            return None;
        }
        let mut k = -isize::try_from(d).ok()?;
        let d_signed = isize::try_from(d).ok()?;
        while k <= d_signed {
            let idx = off.checked_add_signed(k)?;
            let below = *v.get(idx.checked_sub(1)?)?;
            let above = *v.get(idx + 1)?;
            let mut x = if k == -d_signed || (k != d_signed && below < above) {
                above
            } else {
                below + 1
            };
            let mut y = usize::try_from(isize::try_from(x).ok()? - k).ok()?;
            let x0 = x;
            while x < n && y < m && a.get(x) == b.get(y) {
                x += 1;
                y += 1;
            }
            work += x - x0 + 1;
            *v.get_mut(idx)? = x;
            if x >= n && y >= m {
                trace.push(v.get(off - d..=off + d)?.to_vec());
                return backtrack(&trace, n, m);
            }
            k += 2;
        }
        if work > DIFF_MAX_WORK {
            return None;
        }
        trace.push(v.get(off - d..=off + d)?.to_vec());
    }
    None // unreachable: d = n + m always ends
}

#[expect(
    clippy::many_single_char_names,
    reason = "Myers' own names, as in `myers`"
)]
fn backtrack(trace: &[Vec<usize>], n: usize, m: usize) -> Option<Vec<LineKind>> {
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..trace.len()).rev() {
        let prev = trace.get(d - 1)?;
        let d_signed = isize::try_from(d).ok()?;
        // `prev` covers diagonals -(d-1)..=(d-1): diagonal k sits at index k + d - 1.
        let at = |k: isize| -> Option<usize> {
            prev.get(usize::try_from(k + d_signed - 1).ok()?).copied()
        };
        let k = isize::try_from(x).ok()? - isize::try_from(y).ok()?;
        let down = k == -d_signed || (k != d_signed && at(k - 1)? < at(k + 1)?);
        let px = at(if down { k + 1 } else { k - 1 })?;
        let mx = if down { px } else { px + 1 }; // the point right after this edit…
        let my = usize::try_from(isize::try_from(mx).ok()? - k).ok()?; // …on diagonal k, where the snake starts
        while x > mx && y > my {
            ops.push(LineKind::Ctx);
            x -= 1;
            y -= 1;
        }
        if down {
            ops.push(LineKind::Add);
            y = y.checked_sub(1)?;
        } else {
            ops.push(LineKind::Del);
            x = x.checked_sub(1)?;
        }
    }
    while x > 0 && y > 0 {
        ops.push(LineKind::Ctx);
        x -= 1;
        y -= 1;
    }
    ops.reverse();
    Some(ops)
}

/// `s.length === 0 ? [] : s.replace(/\n$/, "").split("\n")`.
fn split_lines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.strip_suffix('\n').unwrap_or(s).split('\n').collect()
}

fn line(t: LineKind, s: &str) -> DiffLine {
    DiffLine { t, s: s.to_owned() }
}

/// `diffHunks`: shared leading/trailing lines trimmed, a bounded Myers diff in the middle, each change
/// with [`DIFF_CONTEXT_LINES`] of context (overlapping ones merge). Past the caps the middle is one del
/// block plus one add block: every line still real, counts inflated.
fn diff_hunks<'t>(old_text: &'t str, new_text: &'t str) -> Vec<DiffHunk> {
    let a = split_lines(old_text);
    let b = split_lines(new_text);
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a.get(pre) == b.get(pre) {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre
        && suf < b.len() - pre
        && a.get(a.len() - 1 - suf) == b.get(b.len() - 1 - suf)
    {
        suf += 1;
    }
    let am = a.get(pre..a.len() - suf).unwrap_or_default();
    let bm = b.get(pre..b.len() - suf).unwrap_or_default();
    let mut ids: HashMap<&'t str, u32> = HashMap::new();
    let mut id = |s: &'t str| -> u32 {
        let next = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        *ids.entry(s).or_insert(next)
    };
    let ops = if !am.is_empty() && !bm.is_empty() {
        let ia: Vec<u32> = am.iter().map(|s| id(s)).collect();
        let ib: Vec<u32> = bm.iter().map(|s| id(s)).collect();
        myers(&ia, &ib)
    } else {
        None
    };
    let mut lines: Vec<DiffLine> = a
        .get(..pre)
        .unwrap_or_default()
        .iter()
        .map(|s| line(LineKind::Ctx, s))
        .collect();
    if let Some(ops) = ops {
        let (mut i, mut j) = (0, 0);
        let mut dels: Vec<DiffLine> = Vec::new();
        let mut adds: Vec<DiffLine> = Vec::new();
        for op in ops {
            match op {
                LineKind::Ctx => {
                    lines.append(&mut dels);
                    lines.append(&mut adds);
                    lines.push(line(LineKind::Ctx, am.get(i).copied().unwrap_or("")));
                    i += 1;
                    j += 1;
                }
                LineKind::Del => {
                    dels.push(line(LineKind::Del, am.get(i).copied().unwrap_or("")));
                    i += 1;
                }
                LineKind::Add => {
                    adds.push(line(LineKind::Add, bm.get(j).copied().unwrap_or("")));
                    j += 1;
                }
            }
        }
        lines.append(&mut dels);
        lines.append(&mut adds);
    } else {
        lines.extend(am.iter().map(|s| line(LineKind::Del, s)));
        lines.extend(bm.iter().map(|s| line(LineKind::Add, s)));
    }
    lines.extend(
        a.get(a.len() - suf..)
            .unwrap_or_default()
            .iter()
            .map(|s| line(LineKind::Ctx, s)),
    );
    group_hunks(&lines)
}

/// Group lines into hunks: a change within 2×context of the previous one extends its hunk.
fn group_hunks(lines: &[DiffLine]) -> Vec<DiffHunk> {
    let slice = |from: usize, to: usize| {
        lines
            .get(from..to.min(lines.len()))
            .unwrap_or_default()
            .to_vec()
    };
    let mut hunks = Vec::new();
    let mut cur: Option<Vec<DiffLine>> = None;
    let mut last = 0_usize; // valid whenever `cur` is Some
    for (c, l) in lines.iter().enumerate() {
        if l.t == LineKind::Ctx {
            continue;
        }
        match cur.as_mut() {
            Some(open) if c - last - 1 <= 2 * DIFF_CONTEXT_LINES => {
                open.extend(slice(last + 1, c + 1));
            }
            _ => {
                if let Some(mut open) = cur.take() {
                    open.extend(slice(last + 1, last + 1 + DIFF_CONTEXT_LINES));
                    hunks.push(DiffHunk {
                        header: None,
                        lines: open,
                    });
                }
                cur = Some(slice(c.saturating_sub(DIFF_CONTEXT_LINES), c + 1));
            }
        }
        last = c;
    }
    if let Some(mut open) = cur {
        open.extend(slice(last + 1, last + 1 + DIFF_CONTEXT_LINES));
        hunks.push(DiffHunk {
            header: None,
            lines: open,
        });
    }
    hunks
}

fn count(hunks: &[DiffHunk], t: LineKind) -> usize {
    hunks
        .iter()
        .map(|h| h.lines.iter().filter(|l| l.t == t).count())
        .sum()
}

/// What a Write is about to overwrite (`readOverwrittenText`).
enum Overwritten {
    /// The file's text.
    Text(String),
    /// No such file: the Write creates it.
    Absent,
    /// Exists but is not read here (not a regular file, over the cap, binary, not UTF-8, unreadable).
    Unread,
}

/// `file_path` is agent input: stat first (follows a link, opens nothing), open only a regular file under
/// the cap, `O_NONBLOCK` so a path swapped for a FIFO after the stat still cannot block the hook, re-check
/// the opened file, then strict UTF-8 with no NUL.
///
/// Nobody has said yes to this path yet: on Windows one that leads to another computer is not looked up at all
/// (`base/places.rs`).
fn read_overwritten_text(path: &str) -> Overwritten {
    read_overwritten_on(path, DISK)
}

fn read_overwritten_on(path: &str, disk: Disk<'_>) -> Overwritten {
    let real;
    let path = if disk.on_windows {
        let Ok(there) = disk.follow(Path::new(path)) else {
            return Overwritten::Unread;
        };
        real = there;
        real.as_path()
    } else {
        Path::new(path)
    };
    // ENOENT and ENOTDIR are exactly the errors std calls `NotFound` and `NotADirectory` (on Windows, a
    // missing file or folder), so the kind says it on every platform.
    let gone = |e: &std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Overwritten::Absent,
        _ => Overwritten::Unread,
    };
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return gone(&e),
    };
    if !meta.is_file() || meta.len() > OVERWRITE_DIFF_MAX_BYTES {
        return Overwritten::Unread;
    }
    let file =
        match crate::base::fsx::never_block(std::fs::OpenOptions::new().read(true)).open(path) {
            Ok(f) => f,
            Err(e) => return gone(&e),
        };
    match file.metadata() {
        Ok(m) if m.is_file() && m.len() <= OVERWRITE_DIFF_MAX_BYTES => {}
        _ => return Overwritten::Unread,
    }
    let mut bytes = Vec::new();
    if file
        .take(OVERWRITE_DIFF_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || u64::try_from(bytes.len()).unwrap_or(u64::MAX) > OVERWRITE_DIFF_MAX_BYTES
        || bytes.contains(&0)
    {
        return Overwritten::Unread;
    }
    // `TextDecoder("utf-8", {fatal: true, ignoreBOM: true})`: a BOM is kept as a character.
    String::from_utf8(bytes).map_or(Overwritten::Unread, Overwritten::Text)
}

/// `buildPermissionDiff`: the FULL diff for an edit-shaped tool, or `None` (any other tool, or an input
/// without content). Pure apart from Write's bounded read of the file it overwrites.
pub fn build_permission_diff(tool_name: &str, tool_input: &JsonObject) -> Option<Vec<DiffFile>> {
    let text = |key: &str| tool_input.get(key).and_then(Value::as_str);
    let path = text("file_path").filter(|p| !p.is_empty());
    let one = |hunks: Vec<DiffHunk>, kind: FileKind, path: &str| {
        vec![DiffFile {
            path: path.to_owned(),
            kind,
            added: count(&hunks, LineKind::Add),
            removed: Some(count(&hunks, LineKind::Del)),
            hunks,
            from: None,
        }]
    };
    match tool_name {
        "apply_patch" => {
            let parsed = parse_v4a_patch(text("command").unwrap_or(""));
            (!parsed.is_empty()).then_some(parsed)
        }
        "Edit" => {
            let (path, old, new) = (path?, text("old_string")?, text("new_string")?);
            Some(one(diff_hunks(old, new), FileKind::Modified, path))
        }
        "MultiEdit" => {
            let hunks: Vec<DiffHunk> = tool_input
                .get("edits")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |edits| {
                    edits
                        .iter()
                        .filter_map(|e| {
                            let e = e.as_object()?;
                            Some(diff_hunks(
                                e.get("old_string")?.as_str()?,
                                e.get("new_string")?.as_str()?,
                            ))
                        })
                        .flatten()
                        .collect()
                });
            let path = path?;
            (!hunks.is_empty()).then(|| one(hunks, FileKind::Modified, path))
        }
        "Write" => {
            let (path, content) = (path?, text("content")?);
            // An overwrite's old content is not in the input, so it is read from disk. Unreadable, over
            // the cap or binary → NO diff: an all-green "+17500" would read as a brand-new file.
            match read_overwritten_text(path) {
                Overwritten::Absent => Some(one(diff_hunks("", content), FileKind::Added, path)),
                Overwritten::Unread => None,
                Overwritten::Text(old) => {
                    Some(one(diff_hunks(&old, content), FileKind::Modified, path))
                }
            }
        }
        _ => None,
    }
}

/// `renderV4A`: the diff back as V4A text, the `permissionDetail` for Claude Code edits (so old apps show
/// the change, and the full-text pull carries one format for both agents).
pub fn render_v4a(files: &[DiffFile]) -> String {
    let mut out: Vec<Cow<'_, str>> = Vec::new();
    for f in files {
        let verb = match f.kind {
            FileKind::Added => "Add",
            FileKind::Deleted => "Delete",
            FileKind::Modified | FileKind::Renamed => "Update",
        };
        out.push(Cow::Owned(format!("*** {verb} File: {}", f.path)));
        for h in &f.hunks {
            if f.kind != FileKind::Added {
                out.push(match &h.header {
                    Some(header) => Cow::Owned(format!("@@ {header}")),
                    None => Cow::Borrowed("@@"),
                });
            }
            for l in &h.lines {
                let mark = match l.t {
                    LineKind::Add => '+',
                    LineKind::Del => '-',
                    LineKind::Ctx => ' ',
                };
                out.push(Cow::Owned(format!("{mark}{}", l.s)));
            }
        }
    }
    out.join("\n")
}

/// `diffSummary`: `removed` sums the KNOWN counts; `removedUnknown` (only when true) says at least one is
/// unknown, so the phone renders "−4+".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffSummary {
    pub files: usize,
    pub added: usize,
    pub removed: usize,
    #[serde(rename = "removedUnknown", skip_serializing_if = "Option::is_none")]
    pub removed_unknown: Option<bool>,
}

#[derive(Debug, Serialize)]
struct PreviewLine<'a> {
    t: LineKind,
    s: Cow<'a, str>,
}

#[derive(Debug, Serialize)]
struct PreviewHunk<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    header: Option<&'a str>,
    lines: Vec<PreviewLine<'a>>,
}

/// `{...file, hunks}`: the file's own key order, with `hunks` replaced in place and `from` last.
#[derive(Debug, Serialize)]
struct PreviewFile<'a> {
    path: &'a str,
    kind: FileKind,
    added: usize,
    removed: Option<usize>,
    hunks: Vec<PreviewHunk<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<&'a str>,
}

/// The card's bounded preview (`diff`): `truncated` (only when true) says files, lines or line text were
/// left out (the full patch is `permissionDetail`, pulled whole when it was cut).
#[derive(Debug, Serialize)]
pub struct DiffPreview<'a> {
    files: Vec<PreviewFile<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
}

/// `previewDiff`: the first `k` lines across files, in order. A file whose first line is past `k` is left
/// out; a file with no lines rides while everything before it fits.
fn preview_diff(files: &[DiffFile], k: usize) -> DiffPreview<'_> {
    let mut left = k;
    let mut truncated = false;
    let mut out = Vec::new();
    for f in files {
        let total: usize = f.hunks.iter().map(|h| h.lines.len()).sum();
        if left == 0 && (total > 0 || truncated) {
            truncated = true;
            break;
        }
        let mut hunks = Vec::new();
        for h in &f.hunks {
            if left == 0 {
                truncated = true;
                break;
            }
            let lines: Vec<PreviewLine<'_>> = h
                .lines
                .iter()
                .take(left)
                .map(|l| {
                    let s = cap_wire_text(&l.s, DIFF_LINE_MAX);
                    if matches!(s, Cow::Owned(_)) {
                        truncated = true;
                    }
                    PreviewLine { t: l.t, s }
                })
                .collect();
            if lines.len() < h.lines.len() {
                truncated = true;
            }
            left -= lines.len();
            hunks.push(PreviewHunk {
                header: h.header.as_deref(),
                lines,
            });
        }
        out.push(PreviewFile {
            path: &f.path,
            kind: f.kind,
            added: f.added,
            removed: f.removed,
            hunks,
            from: f.from.as_deref(),
        });
    }
    DiffPreview {
        files: out,
        truncated: truncated.then_some(true),
    }
}

/// The `diffSummary` + `diff` tail of the card.
#[derive(Debug, Default)]
pub struct DiffTail<'a> {
    pub summary: Option<DiffSummary>,
    pub preview: Option<DiffPreview<'a>>,
}

/// `fitPermissionDiff`: fit the tail LAST into the sealed frame. `fits` measures the caller's frame (which
/// already holds every key that rides before the tail, at its worst case) with this tail appended. Sheds
/// preview lines, then the preview, then the summary; never anything in the frame.
pub fn fit_permission_diff(
    files: Option<&[DiffFile]>,
    mut fits: impl FnMut(&DiffSummary, Option<&DiffPreview<'_>>) -> bool,
) -> DiffTail<'_> {
    let Some(files) = files.filter(|f| !f.is_empty()) else {
        return DiffTail::default();
    };
    let unknown = files.iter().any(|f| f.removed.is_none());
    let summary = DiffSummary {
        files: files.len(),
        added: files.iter().map(|f| f.added).sum(),
        removed: files.iter().map(|f| f.removed.unwrap_or(0)).sum(),
        removed_unknown: unknown.then_some(true),
    };
    if !fits(&summary, None) {
        return DiffTail::default();
    }
    let ok = |k: usize,
              summary: &DiffSummary,
              fits: &mut dyn FnMut(&DiffSummary, Option<&DiffPreview<'_>>) -> bool|
     -> bool {
        let preview = preview_diff(files, k);
        crate::base::json::to_js_json(&preview)
            .is_ok_and(|j| utf16_len(&j) <= DIFF_PREVIEW_MAX_CHARS)
            && fits(summary, Some(&preview))
    };
    if !ok(0, &summary, &mut fits) {
        return DiffTail {
            summary: Some(summary),
            preview: None,
        };
    }
    let (mut lo, mut hi) = (
        0,
        files
            .iter()
            .flat_map(|f| &f.hunks)
            .map(|h| h.lines.len())
            .sum::<usize>(),
    );
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if ok(mid, &summary, &mut fits) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let preview = preview_diff(files, lo);
    DiffTail {
        summary: Some(summary),
        preview: (!preview.files.is_empty()).then_some(preview),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::base::json::parse_object;
    use crate::base::json::to_js_json;

    fn hunks_json(old: &str, new: &str) -> String {
        let files = vec![DiffFile {
            path: "p".into(),
            kind: FileKind::Modified,
            added: 0,
            removed: Some(0),
            hunks: diff_hunks(old, new),
            from: None,
        }];
        to_js_json(&preview_diff(&files, usize::MAX).files[0].hunks).unwrap()
    }

    #[test]
    fn one_changed_line_with_context() {
        assert_eq!(
            hunks_json("one\ntwo\nthree", "one\nTWO\nthree"),
            r#"[{"lines":[{"t":"ctx","s":"one"},{"t":"del","s":"two"},{"t":"add","s":"TWO"},{"t":"ctx","s":"three"}]}]"#
        );
        // Far-apart changes split; dels before adds inside a run.
        let old: Vec<String> = (0..20).map(|i| format!("l{i}")).collect();
        let mut new = old.clone();
        new[1] = "X".into();
        new[18] = "Y".into();
        let j = hunks_json(&old.join("\n"), &new.join("\n"));
        assert_eq!(j.matches("\"lines\"").count(), 2, "{j}");
    }

    #[test]
    fn v4a_parse_rename_order_and_crlf() {
        let patch = "*** Begin Patch\n*** Update File: a.txt\n*** Move to: b.txt\n@@ fn x\n-old\n+new\n*** Delete File: gone.txt\n*** Add File: c.txt\r\n+x\n*** End Patch";
        let files = parse_v4a_patch(patch);
        // The CRLF `Add File` header is not a header (JS `.` stops at `\r`): its line is skipped as `***`
        // and the `+x` lands in the file before it.
        assert_eq!(files.len(), 2);
        assert_eq!(
            to_js_json(&preview_diff(&files, 10).files).unwrap(),
            r#"[{"path":"b.txt","kind":"renamed","added":1,"removed":1,"hunks":[{"header":"fn x","lines":[{"t":"del","s":"old"},{"t":"add","s":"new"}]}],"from":"a.txt"},{"path":"gone.txt","kind":"deleted","added":1,"removed":null,"hunks":[{"lines":[{"t":"add","s":"x"}]}]}]"#
        );
        assert_eq!(
            render_v4a(&files),
            "*** Update File: b.txt\n@@ fn x\n-old\n+new\n*** Delete File: gone.txt\n@@\n+x"
        );
    }

    #[cfg(unix)] // Windows: FIFOs and Unix paths, not built yet
    #[test]
    fn write_never_reads_a_fifo_and_creates_as_added() {
        let dir = crate::base::fsx::testdir::TestDir::new("diff-fifo");
        let fifo = dir.path().join("pipe");
        assert!(
            std::process::Command::new("/usr/bin/mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let input = |p: &std::path::Path| {
            parse_object(&format!(
                r#"{{"file_path":{},"content":"x\n"}}"#,
                serde_json::to_string(&p.to_string_lossy()).unwrap()
            ))
            .unwrap()
        };
        assert!(build_permission_diff("Write", &input(&fifo)).is_none());
        let fresh = build_permission_diff("Write", &input(&dir.path().join("new.txt"))).unwrap();
        assert_eq!(fresh[0].kind, FileKind::Added);
        assert_eq!((fresh[0].added, fresh[0].removed), (1, Some(0)));
    }

    /// As on Windows: a Write to another computer, also through a link in the project, is never looked up, so it has no
    /// diff (it is not a new file). Every other file is read as before.
    #[test]
    fn a_write_to_another_computer_is_not_looked_up() {
        let dir = crate::base::fsx::testdir::TestDir::new("diff-far");
        let link = |p: &Path| (p.file_name()? == "link").then(|| "//evil.example/s".into());
        let disk = Disk {
            on_windows: true,
            link: &link,
        };
        let read = |path: &str| read_overwritten_on(path, disk);
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        for far in [
            r"\\evil.example\x",
            "//evil.example/x",
            &at("link"),
            &at("link/a"),
        ] {
            assert!(matches!(read(far), Overwritten::Unread), "{far}");
        }
        std::fs::write(at("here"), "old").unwrap();
        assert!(matches!(read(&at("here")), Overwritten::Text(t) if t == "old"));
        assert!(matches!(read(&at("new")), Overwritten::Absent));
    }

    #[test]
    fn myers_caps_fall_back_to_one_block() {
        let lines = |prefix: char| {
            (0..3000).fold(String::new(), |mut s, i| {
                use std::fmt::Write as _;
                let _ = writeln!(s, "{prefix}{i}");
                s
            })
        };
        let (old, new) = (lines('a'), lines('b'));
        let h = diff_hunks(&old, &new);
        assert_eq!(count(&h, LineKind::Del), 3000);
        assert_eq!(count(&h, LineKind::Add), 3000);
    }

    /// `files` as TypeScript's `JSON.stringify(files)` writes them (nothing capped: the vectors' lines are short).
    #[cfg(unix)]
    fn files_json(files: &[DiffFile]) -> String {
        let preview = preview_diff(files, usize::MAX);
        assert_eq!(preview.truncated, None, "a vector line was capped");
        to_js_json(&preview.files).unwrap()
    }

    /// `spec/vectors/ledger-hold-diff.json`: `parseV4APatch`, and `buildPermissionDiff` + the rendered V4A
    /// detail for `Edit` / `MultiEdit` / `Write` (a `Write`'s old file staged under a temp `<root>`).
    #[cfg(unix)] // Windows: the vectors are written with Unix paths, not built yet
    #[test]
    fn ledger_hold_diff_vectors() {
        use crate::crypto::vectors::{expand, rows, str_at};
        use sha2::Digest as _;
        let sha = |s: &str| crate::crypto::hex(&sha2::Sha256::digest(s.as_bytes()));
        let detail = |tool: &str, ti: &JsonObject, files: Option<&[DiffFile]>| {
            super::super::card::build_permission_detail(tool, ti, files).into_owned()
        };
        let dir = crate::base::fsx::testdir::TestDir::new("ledger-hold-diff");
        let root = dir.path().to_str().unwrap();
        for r in rows("ledger-hold-diff.json") {
            let name = str_at(&r, "/name");
            let e = &r["expected"];
            if let Some(patch) = r["input"]["patch"].as_str() {
                assert_eq!(
                    files_json(&parse_v4a_patch(patch)),
                    to_js_json(&e["files"]).unwrap(),
                    "{name}"
                );
                continue;
            }
            if let Some(cases) = r["input"]["cases"].as_array() {
                let results = e["results"].as_array().unwrap();
                assert_eq!(cases.len(), results.len(), "{name}");
                for (c, want) in cases.iter().zip(results) {
                    let mut ti = JsonObject::new();
                    ti.insert("file_path".into(), r["input"]["file_path"].clone());
                    ti.insert("old_string".into(), c[0].clone());
                    ti.insert("new_string".into(), c[1].clone());
                    let files = build_permission_diff("Edit", &ti).unwrap();
                    let got = serde_json::json!([
                        files[0].added,
                        files[0].removed,
                        files[0].hunks.len(),
                        detail("Edit", &ti, Some(&files))
                    ]);
                    assert_eq!(&got, want, "{name}: {c}");
                }
                continue;
            }
            let i = expand(&r["input"]);
            let tool = str_at(&i, "/toolName");
            let mut ti = parse_object(&i["toolInput"].to_string()).unwrap();
            let fp = str_at(&i, "/toolInput/file_path").replace("<root>", root);
            if let Some(old) = i["old"].as_str() {
                std::fs::write(&fp, old).unwrap();
            }
            ti.insert("file_path".into(), Value::String(fp));
            let files = build_permission_diff(tool, &ti);
            let v4a = detail(tool, &ti, files.as_deref()).replace(root, "<root>");
            let json = files
                .as_deref()
                .map(|f| files_json(f).replace(root, "<root>"));
            if e.get("filesSha256").is_some() {
                let f = &files.as_deref().unwrap()[0];
                let got = serde_json::json!({
                    "kind": f.kind,
                    "added": f.added,
                    "removed": f.removed,
                    "hunks": f.hunks.len(),
                    "filesSha256": sha(&json.unwrap()),
                    "v4aSha256": sha(&v4a),
                    "v4aLines": v4a.split('\n').count(),
                });
                assert_eq!(&got, e, "{name}");
                continue;
            }
            assert_eq!(
                json.as_deref().unwrap_or("null"),
                to_js_json(&e["files"]).unwrap(),
                "{name}: files"
            );
            assert_eq!(v4a, str_at(&r, "/expected/v4a"), "{name}: v4a");
        }
    }
}
