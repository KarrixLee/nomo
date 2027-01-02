//! The `decisionPending` card: its one-line summary, its detail, the fit into the worker's sealed ceiling,
//! and the frame in its frozen key order (`permission.ts` `buildPermissionSummary`,
//! `buildPermissionDetail`, `fitPermissionDetail`, `permissionFrame`).
//!
//! The card is the session's ordinary attention frame (`buildBlob`) with `status` overridden IN PLACE to
//! `decisionPending` and the permission keys appended in a FROZEN order:
//! `permissionSummary, permissionRequestId, permissionToolName, permissionDetail?, permissionDetailOmitted?,
//! permissionQuestions?, diffSummary?, diff?, permissionGrant?, <cardTail…>, permissionQuestionsTruncated?`.
//! Every optional key is absent, never empty or zero, so an older phone decoder is byte-unaffected.
//!
//! ONE frame (nomo #67): the worker's copy and the `.hold` marker's copy are the same [`CardFrame`], the
//! marker only adding a `dbg` tail, so the two channels can never drift. Sizes are measured on the exact
//! text that would be sealed, written straight from borrowed parts (no copy of the base per candidate).

use std::borrow::Cow;

use serde::Serialize;
use serde::ser::SerializeMap;
use serde_json::Value;

use crate::base::json::{JsonError, JsonObject, array_index, to_js_json};
use crate::base::jsstr::{code_point_len, code_point_prefix, js_trim, utf16_len, utf16_prefix};
use crate::base::paths::node::basename;
use crate::crypto::blob::sealed_blob_chars;
use crate::wire::blob::{BLOB_FIT_CHARS, DBG_BLOB_TEXT_MAX_CHARS, full_text_for_record};

use super::diff::{DiffFile, DiffPreview, DiffSummary, DiffTail, parse_v4a_patch, render_v4a};
use super::questions::{
    Caps, OPENCODE_QUESTION_TOOL, PermissionQuestion, build_permission_questions, cap_wire_text,
    question_candidate, questions_full_text, usable_questions,
};

/// Sanity bound on the raw detail before fitting: nothing near it could ever fit, and it bounds the
/// binary search's work on a pathological input. Text dropped here is still COUNTED into `omitted`.
const MAX_DETAIL_CHARS: usize = 20_000;

/// One value of an object spread: what `{...base, key: value}` appends or overrides.
#[derive(Debug, Clone, Copy)]
pub enum Part<'a> {
    Str(&'a str),
    Count(usize),
    Int(i64),
    True,
    Questions(&'a [PermissionQuestion<'a>]),
    Summary(&'a DiffSummary),
    Preview(&'a DiffPreview<'a>),
    Object(&'a JsonObject),
    Value(&'a Value),
}

impl Serialize for Part<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Part::Str(v) => s.serialize_str(v),
            Part::Count(n) => s.serialize_u64(u64::try_from(*n).unwrap_or(u64::MAX)),
            Part::Int(n) => s.serialize_i64(*n),
            Part::True => s.serialize_bool(true),
            Part::Questions(q) => q.serialize(s),
            Part::Summary(v) => v.serialize(s),
            Part::Preview(v) => v.serialize(s),
            Part::Object(o) => o.serialize(s),
            Part::Value(v) => v.serialize(s),
        }
    }
}

/// `{...base, k1: v1, k2: v2, …}` exactly as JavaScript spreads it: a key the base already has keeps its
/// slot and takes the LAST value given for it; a new key is appended at its first mention, again with its
/// last value. Serialised straight from borrowed parts.
#[derive(Debug)]
pub struct Spread<'a> {
    pub base: &'a JsonObject,
    pub parts: Vec<(&'a str, Part<'a>)>,
}

impl Spread<'_> {
    fn last_part(&self, key: &str) -> Option<&Part<'_>> {
        self.parts
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }

    /// The exact JSON text.
    ///
    /// # Errors
    ///
    /// Only if a value cannot be serialised (strings and integers always can).
    pub fn to_json(&self) -> Result<String, JsonError> {
        to_js_json(self)
    }
}

/// One entry of a spread, in the order it is written.
enum Entry<'a> {
    Base(&'a Value),
    Part(&'a Part<'a>),
}

impl Serialize for Entry<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Entry::Base(v) => v.serialize(s),
            Entry::Part(p) => p.serialize(s),
        }
    }
}

impl Spread<'_> {
    /// The keys new to the base, at their first mention.
    fn new_keys(&self) -> impl Iterator<Item = &str> {
        self.parts.iter().enumerate().filter_map(|(i, (key, _))| {
            (!self.parts.iter().take(i).any(|(k, _)| k == key) && !self.base.contains_key(*key))
                .then_some(*key)
        })
    }
}

impl Serialize for Spread<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut entries: Vec<(&str, Entry<'_>)> = self
            .base
            .iter()
            .map(|(key, value)| {
                let entry = self.last_part(key).map_or(Entry::Base(value), Entry::Part);
                (key.as_str(), entry)
            })
            .collect();
        let mut index_key_added = false;
        for key in self.new_keys() {
            if let Some(part) = self.last_part(key) {
                index_key_added |= array_index(key).is_some();
                entries.push((key, Entry::Part(part)));
            }
        }
        // A JavaScript object lists array-index keys first, ascending (the base already does): only an
        // index key the spread ADDS can move.
        if index_key_added {
            entries.sort_by_key(|(key, _)| array_index(key).map_or((1, 0), |n| (0, n)));
        }
        let mut map = s.serialize_map(Some(entries.len()))?;
        for (key, entry) in &entries {
            map.serialize_entry(key, entry)?;
        }
        map.end()
    }
}

/// `permissionBase`: the frame `buildBlob` made for this event, plus the hold's own head keys. The grant
/// and the caller's extra card keys ride with it but are re-emitted LAST by [`CardFrame`].
#[derive(Debug, Clone)]
pub struct CardBase<'a> {
    /// The session's plain attention frame (`buildBlob`), key order as sealed.
    pub base: &'a JsonObject,
    pub summary: Cow<'a, str>,
    pub request_id: &'a str,
    pub tool_name: &'a str,
    /// What Always allow really grants (`""` = a one-time allow); `None` = no grant key.
    pub grant: Option<&'a str>,
    /// The caller's extra card keys (OpenCode 2.x), sealed after `permissionGrant`; never empty.
    pub card_tail: Option<&'a JsonObject>,
}

impl<'a> CardBase<'a> {
    fn head(&'a self) -> Vec<(&'a str, Part<'a>)> {
        vec![
            ("status", Part::Str("decisionPending")),
            ("permissionSummary", Part::Str(&self.summary)),
            ("permissionRequestId", Part::Str(self.request_id)),
            ("permissionToolName", Part::Str(self.tool_name)),
        ]
    }

    /// The frame the DIFF fit measures (`{...permissionBase, permissionDetailOmitted, diffSummary, diff}`):
    /// `permissionBase` spread whole, so the grant sits in its base slot and `cardTail` rides as a nested
    /// object, exactly the bytes TypeScript measured.
    ///
    /// # Errors
    ///
    /// Only if a value cannot be serialised.
    pub fn diff_fit_chars(
        &'a self,
        omitted: usize,
        summary: &'a DiffSummary,
        preview: Option<&'a DiffPreview<'a>>,
    ) -> Result<usize, JsonError> {
        let mut parts = self.head();
        if let Some(grant) = self.grant {
            parts.push(("permissionGrant", Part::Str(grant)));
        }
        if let Some(tail) = self.card_tail {
            parts.push(("cardTail", Part::Object(tail)));
        }
        parts.push(("permissionDetailOmitted", Part::Count(omitted)));
        parts.push(("diffSummary", Part::Summary(summary)));
        if let Some(preview) = preview {
            parts.push(("diff", Part::Preview(preview)));
        }
        Ok(sealed_blob_chars(
            Spread {
                base: self.base,
                parts,
            }
            .to_json()?
            .len(),
        ))
    }
}

/// `permissionFrame`: one card, as borrowed parts in the frozen order.
#[derive(Debug, Clone, Copy)]
pub struct CardFrame<'a> {
    pub card: &'a CardBase<'a>,
    pub detail: &'a str,
    pub omitted: usize,
    pub questions: &'a [PermissionQuestion<'a>],
    pub tail: &'a DiffTail<'a>,
    /// NOM-239: the questions were cut; sealed LAST of all.
    pub questions_truncated: bool,
}

impl CardFrame<'_> {
    /// The card's JSON text; `dbg` (the `.hold` marker's breadcrumb) is spread after everything else.
    ///
    /// # Errors
    ///
    /// Only if a value cannot be serialised.
    pub fn to_json(&self, dbg: Option<&str>) -> Result<String, JsonError> {
        let card = self.card;
        let mut parts = card.head();
        if !self.detail.is_empty() {
            parts.push(("permissionDetail", Part::Str(self.detail)));
        }
        if self.omitted > 0 {
            parts.push(("permissionDetailOmitted", Part::Count(self.omitted)));
        }
        if !self.questions.is_empty() {
            parts.push(("permissionQuestions", Part::Questions(self.questions)));
        }
        if let Some(summary) = &self.tail.summary {
            parts.push(("diffSummary", Part::Summary(summary)));
        }
        if let Some(preview) = &self.tail.preview {
            parts.push(("diff", Part::Preview(preview)));
        }
        if let Some(grant) = card.grant {
            parts.push(("permissionGrant", Part::Str(grant)));
        }
        if let Some(tail) = card.card_tail {
            parts.extend(tail.iter().map(|(k, v)| (k.as_str(), Part::Value(v))));
        }
        if self.questions_truncated {
            parts.push(("permissionQuestionsTruncated", Part::True));
        }
        if let Some(dbg) = dbg {
            parts.push(("dbg", Part::Str(dbg)));
        }
        Spread {
            base: card.base,
            parts,
        }
        .to_json()
    }

    fn sealed_chars(&self) -> Result<usize, JsonError> {
        Ok(sealed_blob_chars(self.to_json(None)?.len()))
    }

    /// The `.hold` marker's copy (`appendFittedPlanAndDebug(cardFrame, undefined, dbg)`): the card with the
    /// `dbg` breadcrumb, or the bare card when the breadcrumb would not fit (it is always the first
    /// sacrifice).
    ///
    /// # Errors
    ///
    /// Only if a value cannot be serialised.
    pub fn with_debug(&self, dbg: &str) -> Result<String, JsonError> {
        if dbg.is_empty() {
            return self.to_json(None);
        }
        let with = self.to_json(Some(code_point_prefix(dbg, DBG_BLOB_TEXT_MAX_CHARS)))?;
        if sealed_blob_chars(with.len()) <= BLOB_FIT_CHARS {
            Ok(with)
        } else {
            self.to_json(None)
        }
    }
}

/// What the detail fit kept (`fitPermissionDetail`'s result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailFit<'q> {
    pub detail: String,
    /// Code points dropped (0 = the whole detail rode).
    pub omitted: usize,
    /// The question candidate that fit (empty = none, or not a question).
    pub questions: Vec<PermissionQuestion<'q>>,
    pub questions_truncated: bool,
}

/// `fitPermissionDetail`: the longest detail prefix (plus `…`) whose SEALED card fits `max`, and how much
/// was dropped. Questions get first claim on the budget (they are the actionable part): previews go, then
/// descriptions rung by rung, then the picker. Every candidate is measured with the worst-case omitted
/// count and with the `permissionQuestionsTruncated` key it would carry, so the card actually sealed can
/// only be smaller than the one measured. Binary search over code points: a character is never split.
///
/// # Errors
///
/// Only if a value cannot be serialised.
pub fn fit_permission_detail<'q>(
    card: &CardBase<'_>,
    detail: &str,
    max: usize,
    questions: &[PermissionQuestion<'q>],
    diff_tail: &DiffTail<'_>,
    full_questions: Option<&[PermissionQuestion<'_>]>,
) -> Result<DetailFit<'q>, JsonError> {
    let all = code_point_len(detail);
    let hard_loss = all.saturating_sub(MAX_DETAIL_CHARS);
    let chars = code_point_prefix(detail, MAX_DETAIL_CHARS);
    let full_json = match full_questions {
        Some(full) if !full.is_empty() => Some(to_js_json(full)?),
        _ => None,
    };
    let cut = |qs: &[PermissionQuestion<'_>]| -> Result<bool, JsonError> {
        Ok(match &full_json {
            Some(full) => to_js_json(qs)? != *full,
            None => false,
        })
    };
    let measure =
        |d: &str, omitted: usize, qs: &[PermissionQuestion<'_>]| -> Result<usize, JsonError> {
            CardFrame {
                card,
                detail: d,
                omitted,
                questions: qs,
                tail: diff_tail,
                questions_truncated: cut(qs)?,
            }
            .sealed_chars()
        };
    let worst = all; // the most digits `permissionDetailOmitted` can ever take
    let mut kept = Vec::new();
    for rung in 0.. {
        let Some(candidate) = question_candidate(questions, rung) else {
            break;
        };
        if measure("", worst, &candidate)? <= max {
            kept = candidate;
            break;
        }
    }
    let questions_truncated = cut(&kept)?;
    let frame_chars = |d: &str, omitted: usize| measure(d, omitted, &kept);
    let fitted = |detail: String, omitted: usize| (detail, omitted);
    let (detail_out, omitted) = if chars.is_empty() {
        fitted(String::new(), 0)
    } else if hard_loss == 0 && frame_chars(detail, 0)? <= max {
        fitted(detail.to_owned(), 0)
    } else {
        let len = code_point_len(chars);
        let (mut lo, mut hi) = (0, len - 1);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if frame_chars(&format!("{}…", code_point_prefix(chars, mid)), worst)? <= max {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let shortest = format!("{}…", code_point_prefix(chars, lo));
        // FLOOR GUARD: even "…" drags in the whole `permissionDetail` key plus the omitted count. Shed the
        // detail whole (the count still tells the truth), then the count too; never emit a frame the
        // worker 400s, which would fail the hold open with no card at all.
        if lo == 0 && frame_chars(&shortest, worst)? > max {
            if frame_chars("", all)? <= max {
                fitted(String::new(), all)
            } else {
                fitted(String::new(), 0)
            }
        } else {
            fitted(shortest, all - lo)
        }
    };
    Ok(DetailFit {
        detail: detail_out,
        omitted,
        questions: kept,
        questions_truncated,
    })
}

/// For a card that must show the thing itself whole before anything beside it (Muse Code): its own headline,
/// and the poorer forms of `card_extra`, the last of them with the least in it.
#[derive(Debug, Clone, Default)]
pub struct ExactCard {
    /// Instead of the built summary.
    pub summary: Option<String>,
    pub less: Vec<JsonObject>,
}

/// Everything one card is built from.
#[derive(Debug, Clone, Copy)]
pub struct CardInput<'a> {
    /// The session's plain attention frame (`buildBlob`).
    pub base: &'a JsonObject,
    pub tool_name: &'a str,
    pub tool_input: &'a JsonObject,
    pub request_id: &'a str,
    pub grant: Option<&'a str>,
    /// Extra card keys sealed last (OpenCode 2.x); `None` or empty means none.
    pub card_extra: Option<&'a JsonObject>,
    pub exact: Option<&'a ExactCard>,
    /// The caller's detail instead of the built one (OpenCode).
    pub detail: Option<&'a str>,
    /// The `.hold` marker's breadcrumb (`formatDecisionHoldDebug`).
    pub marker_dbg: &'a str,
}

/// One card, as texts: the worker's copy, the `.hold` marker's copy (the same frame plus `dbg`), and the
/// unabridged copies to tee and park when the fit cut something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledCard {
    pub card: String,
    pub marker: String,
    /// `fullTextForRecord(rawDetail, fitted.detail)`.
    pub detail_full: Option<String>,
    /// NOM-239: the uncut question set as JSON, when the card's set was cut.
    pub questions_full_text: Option<String>,
}

/// The card of `input`. With an [`ExactCard`], what rides beside the detail is the first form that costs the
/// detail and the diff nothing, else the last.
///
/// # Errors
///
/// Only if a value cannot be serialised.
pub fn assemble(input: &CardInput<'_>) -> Result<AssembledCard, JsonError> {
    let drawn = Drawn::of(input);
    let Some(poorest) = input.exact.and_then(|e| e.less.last()) else {
        return Ok(assemble_once(input, &drawn, input.card_extra)?.0);
    };
    let (fallback, most_shown) = assemble_once(input, &drawn, Some(poorest))?;
    if most_shown.omitted > 0 {
        return Ok(fallback);
    }
    let less = input.exact.into_iter().flat_map(|e| &e.less);
    for extra in input.card_extra.into_iter().chain(less) {
        let (card, shown) = assemble_once(input, &drawn, Some(extra))?;
        if shown == most_shown {
            return Ok(card);
        }
    }
    Ok(fallback)
}

/// How much of the request itself a card shows.
#[derive(PartialEq, Eq)]
struct Shown {
    omitted: usize,
    /// The diff preview's JSON length, 0 for none.
    diff: usize,
}

/// What every form of one card has in common. Made once: a diff can be long.
struct Drawn<'a> {
    summary: String,
    diff: Option<Vec<DiffFile>>,
    raw_detail: Cow<'a, str>,
    questions_full: Vec<PermissionQuestion<'a>>,
    questions: Vec<PermissionQuestion<'a>>,
}

impl<'a> Drawn<'a> {
    fn of(input: &CardInput<'a>) -> Self {
        let (tool_name, tool_input) = (input.tool_name, input.tool_input);
        let diff = super::diff::build_permission_diff(tool_name, tool_input);
        Self {
            summary: input.exact.and_then(|e| e.summary.as_deref()).map_or_else(
                || build_permission_summary(tool_name, tool_input),
                str::to_owned,
            ),
            raw_detail: match input.detail {
                Some(d) => Cow::Borrowed(d),
                None => build_permission_detail(tool_name, tool_input, diff.as_deref()),
            },
            diff,
            questions_full: build_permission_questions(tool_input, Caps::Uncut),
            questions: build_permission_questions(tool_input, Caps::Wire),
        }
    }
}

/// Build the card exactly as `runPermissionHook` does: summary, diff, detail; the diff preview fitted
/// first (against the worst-case omitted count, so the full-text pointer always fits beside it), then the
/// questions and the detail; and the shell refit, where a model-written description that crowded the
/// command out gives the summary back to the bare tool name.
///
/// # Errors
///
/// Only if a value cannot be serialised.
fn assemble_once(
    input: &CardInput<'_>,
    drawn: &Drawn<'_>,
    extra: Option<&JsonObject>,
) -> Result<(AssembledCard, Shown), JsonError> {
    let tool_name = input.tool_name;
    let own = input.exact.is_some_and(|e| e.summary.is_some());
    let (summary, raw_detail) = (drawn.summary.as_str(), &*drawn.raw_detail);
    let mut card = CardBase {
        base: input.base,
        summary: Cow::Borrowed(summary),
        request_id: input.request_id,
        tool_name,
        grant: input.grant,
        card_tail: extra.filter(|e| !e.is_empty()),
    };
    let worst_omitted = code_point_len(raw_detail);
    let diff_tail = super::diff::fit_permission_diff(drawn.diff.as_deref(), |summary, preview| {
        card.diff_fit_chars(worst_omitted, summary, preview)
            .is_ok_and(|chars| chars <= BLOB_FIT_CHARS)
    });
    let mut fitted = fit_permission_detail(
        &card,
        raw_detail,
        BLOB_FIT_CHARS,
        &drawn.questions,
        &diff_tail,
        Some(&drawn.questions_full),
    )?;
    if !own
        && fitted.detail.is_empty()
        && !raw_detail.is_empty()
        && summary != tool_name
        && is_shell_tool(tool_name)
    {
        card.summary = Cow::Borrowed(tool_name);
        // As TypeScript: refitted with no questions and no diff tail (a shell tool has neither).
        fitted = fit_permission_detail(
            &card,
            raw_detail,
            BLOB_FIT_CHARS,
            &[],
            &DiffTail::default(),
            None,
        )?;
    }
    let frame = CardFrame {
        card: &card,
        detail: &fitted.detail,
        omitted: fitted.omitted,
        questions: &fitted.questions,
        tail: &diff_tail,
        questions_truncated: fitted.questions_truncated,
    };
    let shown = Shown {
        omitted: fitted.omitted,
        diff: match &diff_tail.preview {
            Some(preview) => to_js_json(preview)?.len(),
            None => 0,
        },
    };
    let assembled = AssembledCard {
        card: frame.to_json(None)?,
        marker: frame.with_debug(input.marker_dbg)?,
        detail_full: full_text_for_record(Some(raw_detail), Some(&fitted.detail)),
        questions_full_text: questions_full_text(&drawn.questions_full, fitted.questions_truncated),
    };
    Ok((assembled, shown))
}

fn non_empty_str<'a>(tool_input: &'a JsonObject, key: &str) -> Option<&'a str> {
    tool_input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// `truncate` in `buildPermissionSummary`: at most `n` UTF-16 units, `…` included when cut.
fn truncate_utf16(s: &str, n: usize) -> Cow<'_, str> {
    if utf16_len(s) <= n {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(format!("{}…", utf16_prefix(s, n - 1)))
    }
}

/// A tool whose input is `{command, description?}`: Claude Code's `Bash` and `PowerShell` (its native shell
/// on Windows, same fields as Bash), Codex's `shell` and `local_shell`.
pub(super) fn is_shell_tool(tool: &str) -> bool {
    matches!(tool, "Bash" | "PowerShell" | "shell" | "local_shell")
}

/// `/^mcp__(.+?)__(.+)$/`: the server is the shortest non-empty run before a `__` that still leaves a
/// non-empty tool. JavaScript's `.` never matches a line terminator, so such a name never matches.
fn split_mcp_name(tool_name: &str) -> Option<(&str, &str)> {
    let rest = tool_name.strip_prefix("mcp__")?;
    if rest.chars().any(crate::base::jsstr::is_js_line_terminator) {
        return None;
    }
    let bytes = rest.as_bytes();
    (1..bytes.len()).find_map(|p| {
        (bytes.get(p..p + 2) == Some(b"__") && p + 2 < bytes.len())
            .then(|| Some((rest.get(..p)?, rest.get(p + 2..)?)))
            .flatten()
    })
}

/// `s.replace(/[_-]+/g, " ").trim()`.
fn mcp_words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_run = false;
    for c in s.chars() {
        if c == '_' || c == '-' {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    js_trim(&out).to_owned()
}

/// `new URL(url).host`: hostname plus a non-default port; `""` for a URL with no host (`file:`).
fn url_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    // `Host`'s Display is WHATWG's serialisation (an IPv6 host bracketed and compressed as a browser does).
    let host = parsed.host().map_or_else(String::new, |h| h.to_string());
    Some(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// `buildPermissionSummary`: the one-liner beside Allow/Deny. Never fails (a bad URL falls back to the
/// query, then the tool name).
pub fn build_permission_summary(tool_name: &str, tool_input: &JsonObject) -> String {
    let s = |key| non_empty_str(tool_input, key);
    match tool_name {
        // Claude's own description leads (it is what the terminal headlines); Codex sends none, so the
        // first command line it is. Capped in code points so an emoji is never split.
        t if is_shell_tool(t) => {
            if let Some(desc) = s("description") {
                return cap_wire_text(desc, 80).into_owned();
            }
            s("command").map_or_else(
                || tool_name.to_owned(),
                |cmd| truncate_utf16(cmd.split('\n').next().unwrap_or(""), 80).into_owned(),
            )
        }
        // Codex apply_patch: a description if one is ever sent, else the files the patch touches.
        "apply_patch" => {
            if let Some(desc) = s("description") {
                return truncate_utf16(desc, 80).into_owned();
            }
            let files = parse_v4a_patch(s("command").unwrap_or(""));
            match files.as_slice() {
                [] => tool_name.to_owned(),
                [one] => {
                    let verb = match one.kind {
                        super::diff::FileKind::Added => "Add",
                        super::diff::FileKind::Deleted => "Delete",
                        _ => "Edit",
                    };
                    truncate_utf16(&format!("{verb} {}", basename(&one.path)), 80).into_owned()
                }
                many => format!("Edit {} files", many.len()),
            }
        }
        "Edit" | "MultiEdit" | "Write" | "Read" | "NotebookEdit" => {
            s("file_path").map_or_else(|| tool_name.to_owned(), |fp| basename(fp).to_owned())
        }
        "WebFetch" | "WebSearch" => {
            if let Some(host) = s("url").and_then(url_host) {
                return host;
            }
            s("query").map_or_else(
                || tool_name.to_owned(),
                |q| truncate_utf16(q, 80).into_owned(),
            )
        }
        "ExitPlanMode" => "Approve Claude's plan".to_owned(),
        "AskUserQuestion" | OPENCODE_QUESTION_TOOL => {
            usable_questions(tool_input).first().map_or_else(
                || tool_name.to_owned(),
                |q| truncate_utf16(q.text, 80).into_owned(),
            )
        }
        // A standalone Codex TUI question: the prompt itself, honest beside Deny / Open on Mac.
        "request_user_input" => tool_input
            .get("questions")
            .and_then(Value::as_array)
            .and_then(|qs| {
                qs.iter().find_map(|q| {
                    q.as_object()?
                        .get("question")?
                        .as_str()
                        .filter(|t| !t.is_empty())
                })
            })
            .map_or_else(
                || tool_name.to_owned(),
                |q| truncate_utf16(q, 80).into_owned(),
            ),
        // NOM-167: `mcp__<server>__<tool>` → "<server words> · <tool words>", `claude_ai_` stripped.
        _ => match split_mcp_name(tool_name) {
            Some((server, tool)) => {
                let server = mcp_words(server.strip_prefix("claude_ai_").unwrap_or(server));
                let tool = mcp_words(tool);
                if server.is_empty() || tool.is_empty() {
                    tool_name.to_owned()
                } else {
                    truncate_utf16(&format!("{server} · {tool}"), 80).into_owned()
                }
            }
            None => tool_name.to_owned(),
        },
    }
}

/// `buildPermissionDetail`: the fuller context under the summary, UNCAPPED (the fit owns the ceiling).
/// `""` means the key is omitted (a question card renders from `permissionQuestions`, never from here).
pub fn build_permission_detail<'a>(
    tool_name: &str,
    tool_input: &'a JsonObject,
    diff: Option<&[DiffFile]>,
) -> Cow<'a, str> {
    let s = |key| non_empty_str(tool_input, key).map_or(Cow::Borrowed(""), Cow::Borrowed);
    match tool_name {
        t if is_shell_tool(t) => s("command"),
        // NOM-166: edits carry the patch as V4A text (Codex's verbatim, Claude Code's rendered).
        "apply_patch" => non_empty_str(tool_input, "command")
            .or_else(|| non_empty_str(tool_input, "description"))
            .map_or(Cow::Borrowed(""), Cow::Borrowed),
        "Edit" | "MultiEdit" | "Write" => match diff {
            Some(files) => Cow::Owned(render_v4a(files)),
            None => s("file_path"),
        },
        "Read" | "NotebookEdit" => s("file_path"),
        "WebFetch" => s("url"),
        "WebSearch" => s("query"),
        "ExitPlanMode" => s("plan"),
        _ => Cow::Borrowed(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::parse_object;

    #[test]
    fn spread_keeps_slots_and_takes_last_values() {
        let base = parse_object(r#"{"status":"needsAttention","a":1,"dbg":"x"}"#).unwrap();
        let spread = Spread {
            base: &base,
            parts: vec![
                ("status", Part::Str("decisionPending")),
                ("n", Part::Count(1)),
                ("dbg", Part::Str("y")),
                ("n", Part::Count(2)),
                ("z", Part::True),
            ],
        };
        assert_eq!(
            spread.to_json().unwrap(),
            r#"{"status":"decisionPending","a":1,"dbg":"y","n":2,"z":true}"#
        );
    }

    #[test]
    fn summaries() {
        let ti = |j: &str| parse_object(j).unwrap();
        assert_eq!(
            build_permission_summary("Bash", &ti(r#"{"command":"ls\npwd"}"#)),
            "ls"
        );
        assert_eq!(
            build_permission_summary("Bash", &ti(r#"{"command":"ls","description":"List"}"#)),
            "List"
        );
        assert_eq!(build_permission_summary("Bash", &ti("{}")), "Bash");
        // Windows device pass 2026-12-12: Claude Code's PowerShell tool showed only its own name.
        assert_eq!(
            build_permission_summary(
                "PowerShell",
                &ti(r#"{"command":"Set-Content test.txt hello\nGet-Item test.txt"}"#)
            ),
            "Set-Content test.txt hello"
        );
        assert_eq!(
            build_permission_summary(
                "PowerShell",
                &ti(r#"{"command":"Set-Content test.txt hello","description":"Create test.txt"}"#)
            ),
            "Create test.txt"
        );
        assert_eq!(
            build_permission_summary("WebFetch", &ti(r#"{"url":"https://Example.COM:8443/x"}"#)),
            "example.com:8443"
        );
        assert_eq!(
            build_permission_summary("WebFetch", &ti(r#"{"url":"https://a.dev:443/x"}"#)),
            "a.dev"
        );
        assert_eq!(
            build_permission_summary("WebFetch", &ti(r#"{"url":"file:///etc/hosts"}"#)),
            ""
        );
        assert_eq!(
            build_permission_summary("WebSearch", &ti(r#"{"url":"not a url","query":"q"}"#)),
            "q"
        );
        assert_eq!(
            build_permission_summary("Edit", &ti(r#"{"file_path":"/a/b.rs"}"#)),
            "b.rs"
        );
        assert_eq!(
            build_permission_summary("mcp__claude_ai_Google_Drive__search_files", &ti("{}")),
            "Google Drive · search files"
        );
        assert_eq!(build_permission_summary("mcp__a__", &ti("{}")), "mcp__a__");
        assert_eq!(
            build_permission_summary("mcp__srv__x__y", &ti("{}")),
            "srv · x y"
        );
        assert_eq!(
            build_permission_summary(
                "apply_patch",
                &ti(r#"{"command":"*** Add File: d/x.txt\n+a"}"#)
            ),
            "Add x.txt"
        );
        let long = "c".repeat(100);
        assert_eq!(
            build_permission_summary("Bash", &ti(&format!(r#"{{"command":"{long}"}}"#))),
            format!("{}…", "c".repeat(79))
        );
    }

    /// `spec/vectors/ledger-hold-card.json`: `buildPermissionSummary` + `buildPermissionDetail` per tool,
    /// and the grant rows (`claudeGrantText`, `grantEntry`, `joinGrant`).
    #[test]
    fn ledger_hold_card_vectors() {
        use crate::crypto::vectors::{expand, rows, str_at};
        use crate::hold::grant::{claude_grant_text, grant_entry, join_grant};
        for r in rows("ledger-hold-card.json") {
            let name = str_at(&r, "/name");
            let i = expand(&r["input"]);
            let tool = i["toolName"].as_str();
            if let Some(f) = i["fn"].as_str() {
                let got = match f {
                    "claudeGrantText" => claude_grant_text(
                        tool.unwrap(),
                        Some(&i["suggestions"]).filter(|s| !s.is_null()),
                        str_at(&i, "/home"),
                    ),
                    "grantEntry" => grant_entry(str_at(&i, "/kind"), i["literal"].as_str()),
                    _ => join_grant(
                        &i["entries"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|e| e.as_str().unwrap().to_owned())
                            .collect::<Vec<_>>(),
                    ),
                };
                assert_eq!(got, str_at(&r, "/expected/grant"), "{name}");
                continue;
            }
            let tool = tool.unwrap();
            let ti = parse_object(&i["toolInput"].to_string()).unwrap();
            let diff = super::super::diff::build_permission_diff(tool, &ti);
            assert_eq!(
                build_permission_summary(tool, &ti),
                str_at(&r, "/expected/summary"),
                "{name}: summary"
            );
            assert_eq!(
                build_permission_detail(tool, &ti, diff.as_deref()),
                str_at(&r, "/expected/detail"),
                "{name}: detail"
            );
        }
    }

    /// The ledger-hold-fit card frame: `assemble` with the hold's fixed request id and, for Claude on a
    /// non-question tool, `claudeGrantText(tool, no suggestions, "/Users/me")`.
    fn hold_fit_frame(base: &JsonObject, tool: &str, ti: &JsonObject, agent: &str) -> String {
        let grant = (tool != "AskUserQuestion" && agent == "claude")
            .then(|| crate::hold::grant::claude_grant_text(tool, None, "/Users/me"));
        assemble(&CardInput {
            base,
            tool_name: tool,
            tool_input: ti,
            request_id: "req-fixed",
            grant: grant.as_deref(),
            card_extra: None,
            exact: None,
            detail: None,
            marker_dbg: "",
        })
        .unwrap()
        .card
    }

    fn sealed_len(text: &str) -> u64 {
        u64::try_from(sealed_blob_chars(text.len())).unwrap()
    }

    /// A ledger-hold-fit `fit` row (`fitPermissionDetail` + the sealed `permissionFrame`). `false` = no
    /// Rust counterpart: Rust's card always seals the hold's head keys (`CardBase::head`), and TypeScript's
    /// generic `base` is only ever `permissionBase` in production, so a base without them cannot be built.
    fn hold_fit_detail_row(r: &Value, i: &Value) -> bool {
        use crate::crypto::vectors::str_at;
        let name = str_at(r, "/name");
        let base = i["base"].as_object().unwrap();
        let head = [
            "status",
            "permissionSummary",
            "permissionRequestId",
            "permissionToolName",
        ];
        if !head.iter().all(|k| base.contains_key(*k)) {
            return false;
        }
        assert_eq!(base["status"], "decisionPending", "{name}");
        assert!(
            i.get("diffTail").is_none(),
            "{name}: no row passes a diff tail"
        );
        let card = CardBase {
            base,
            summary: Cow::Borrowed(str_at(i, "/base/permissionSummary")),
            request_id: str_at(i, "/base/permissionRequestId"),
            tool_name: str_at(i, "/base/permissionToolName"),
            grant: None,
            card_tail: None,
        };
        let questions = |key: &str| -> Option<Vec<PermissionQuestion<'_>>> {
            i.get(key).map(|q| {
                q.as_array()
                    .unwrap()
                    .iter()
                    .map(PermissionQuestion::from_vector)
                    .collect()
            })
        };
        let tail = DiffTail::default();
        let max = usize::try_from(i["maxChars"].as_u64().unwrap()).unwrap();
        let out = fit_permission_detail(
            &card,
            str_at(i, "/detail"),
            max,
            &questions("questions").unwrap_or_default(),
            &tail,
            questions("fullQuestions").as_deref(),
        )
        .unwrap();
        let mut parts = vec![
            ("detail", Part::Str(&out.detail)),
            ("omitted", Part::Count(out.omitted)),
        ];
        if !out.questions.is_empty() {
            parts.push(("questions", Part::Questions(&out.questions)));
        }
        if out.questions_truncated {
            parts.push(("questionsTruncated", Part::True));
        }
        let empty = JsonObject::new();
        let fitted = Spread {
            base: &empty,
            parts,
        }
        .to_json()
        .unwrap();
        assert_eq!(fitted, str_at(r, "/expected/fittedText"), "{name}");
        let frame = CardFrame {
            card: &card,
            detail: &out.detail,
            omitted: out.omitted,
            questions: &out.questions,
            tail: &tail,
            questions_truncated: out.questions_truncated,
        };
        let chars = u64::try_from(frame.sealed_chars().unwrap()).unwrap();
        assert_eq!(Some(chars), r["expected"]["sealedChars"].as_u64(), "{name}");
        true
    }

    /// `{diffSummary?, diff?}` as spread parts.
    fn diff_tail_parts<'a>(
        summary: Option<&'a DiffSummary>,
        preview: Option<&'a DiffPreview<'a>>,
    ) -> Vec<(&'static str, Part<'a>)> {
        let mut parts = Vec::new();
        if let Some(s) = summary {
            parts.push(("diffSummary", Part::Summary(s)));
        }
        if let Some(p) = preview {
            parts.push(("diff", Part::Preview(p)));
        }
        parts
    }

    /// A ledger-hold-fit `fitDiff` row: `fitPermissionDiff(frame, parseV4APatch(patch), maxChars)`.
    fn hold_fit_diff_row(r: &Value, i: &Value) {
        use crate::crypto::vectors::str_at;
        let name = str_at(r, "/name");
        let frame = i["frame"].as_object().unwrap();
        let files = i["patch"].as_str().map(parse_v4a_patch);
        let max = i["maxChars"].as_u64().unwrap();
        let tail = super::super::diff::fit_permission_diff(files.as_deref(), |s, p| {
            let parts = diff_tail_parts(Some(s), p);
            sealed_len(&Spread { base: frame, parts }.to_json().unwrap()) <= max
        });
        let parts = || diff_tail_parts(tail.summary.as_ref(), tail.preview.as_ref());
        let empty = JsonObject::new();
        let text = Spread {
            base: &empty,
            parts: parts(),
        }
        .to_json()
        .unwrap();
        assert_eq!(text, str_at(r, "/expected/tailText"), "{name}");
        let whole = Spread {
            base: frame,
            parts: parts(),
        }
        .to_json()
        .unwrap();
        assert_eq!(
            Some(sealed_len(&whole)),
            r["expected"]["sealedChars"].as_u64(),
            "{name}"
        );
    }

    /// The sweep row: `[titleLength, sealedChars, detailCodePoints, omitted]` per base title length.
    fn hold_fit_sweep_row(r: &Value, i: &Value) {
        use crate::crypto::vectors::str_at;
        let mut base = i["base"].as_object().unwrap().clone();
        let ti = parse_object(&i["toolInput"].to_string()).unwrap();
        let (tool, agent) = (str_at(i, "/toolName"), str_at(i, "/agent"));
        let mut got = Vec::new();
        for n in i["from"].as_u64().unwrap()..=i["to"].as_u64().unwrap() {
            let title = str_at(i, "/titleChar").repeat(usize::try_from(n).unwrap());
            base.insert("title".into(), Value::String(title));
            let card = hold_fit_frame(&base, tool, &ti, agent);
            let parsed: Value = serde_json::from_str(&card).unwrap();
            let detail = parsed["permissionDetail"]
                .as_str()
                .map_or(0, code_point_len);
            let omitted = parsed["permissionDetailOmitted"].as_u64().unwrap_or(0);
            got.push(serde_json::json!([n, sealed_len(&card), detail, omitted]));
        }
        assert_eq!(
            Value::Array(got),
            r["expected"]["results"],
            "{}",
            str_at(r, "/name")
        );
    }

    /// `spec/vectors/ledger-hold-fit.json`: `fitPermissionDetail` (+ the sealed `permissionFrame`),
    /// `fitPermissionDiff`, and whole card frames replayed through [`assemble`] (runPermissionHook's seal
    /// site), including the base-size sweep across the detail floor.
    #[test]
    fn ledger_hold_fit_vectors() {
        use crate::crypto::vectors::{expand, rows, str_at};
        let mut skipped = Vec::new();
        for r in rows("ledger-hold-fit.json") {
            let name = str_at(&r, "/name");
            let i = expand(&r["input"]);
            if name.starts_with("fit ") {
                if !hold_fit_detail_row(&r, &i) {
                    skipped.push(name.to_owned());
                }
            } else if name.starts_with("fitDiff ") {
                hold_fit_diff_row(&r, &i);
            } else if i.get("from").is_some() {
                hold_fit_sweep_row(&r, &i);
            } else {
                assert!(
                    i["suggestions"].is_null(),
                    "{name}: no row passes suggestions"
                );
                let base = i["base"].as_object().unwrap();
                let ti = parse_object(&i["toolInput"].to_string()).unwrap();
                let card = hold_fit_frame(base, str_at(&i, "/toolName"), &ti, str_at(&i, "/agent"));
                assert_eq!(card, str_at(&r, "/expected/frameText"), "{name}");
                assert_eq!(
                    Some(sealed_len(&card)),
                    r["expected"]["sealedChars"].as_u64(),
                    "{name}"
                );
            }
        }
        assert_eq!(
            skipped,
            [
                "fit previews kept at full budget",
                "fit previews shed one under",
                "fit x survives to label-only",
                "fit descriptions shed alone is a cut",
            ],
            "only the rows whose base has no hold head are skipped"
        );
    }

    /// HD-21: detail per tool, uncapped (P › buildPermissionDetail, all; › — codex tools), the
    /// `NotebookEdit` case, and the `deps.detail` override (`deps.detail ?? buildPermissionDetail(…)`).
    #[test]
    fn permission_detail_per_tool() {
        let ti = |j: &str| parse_object(j).unwrap();
        let detail = |tool: &str, j: &str| build_permission_detail(tool, &ti(j), None).into_owned();
        let multi = r#"{"command":"cd proj\nbun test\necho done"}"#;
        for shell in ["Bash", "PowerShell", "shell", "local_shell"] {
            assert_eq!(
                detail(shell, multi),
                "cd proj\nbun test\necho done",
                "{shell}"
            );
            let long = detail(shell, &format!(r#"{{"command":"{}"}}"#, "x".repeat(1000)));
            assert_eq!(long, "x".repeat(1000), "{shell}: not capped");
            assert_eq!(detail(shell, "{}"), "", "{shell}");
        }
        for t in ["Edit", "MultiEdit", "Write", "Read", "NotebookEdit"] {
            assert_eq!(
                detail(t, r#"{"file_path":"/Users/x/proj/src/main.ts"}"#),
                "/Users/x/proj/src/main.ts",
                "{t}"
            );
        }
        assert_eq!(
            detail("NotebookEdit", r#"{"notebook_path":"/n.ipynb"}"#),
            ""
        );
        // With a diff, the edit tools carry it as V4A text (NOM-166).
        let edit = ti(r#"{"file_path":"/a.ts","old_string":"one","new_string":"two"}"#);
        let files = super::super::diff::build_permission_diff("Edit", &edit).unwrap();
        assert_eq!(
            build_permission_detail("Edit", &edit, Some(&files)),
            render_v4a(&files)
        );
        assert_eq!(
            detail("WebFetch", r#"{"url":"https://example.com/a/b?q=1"}"#),
            "https://example.com/a/b?q=1"
        );
        assert_eq!(
            detail("WebSearch", r#"{"query":"how to nomo"}"#),
            "how to nomo"
        );
        let plan = "p".repeat(900);
        assert_eq!(
            detail("ExitPlanMode", &format!(r#"{{"plan":"{plan}"}}"#)),
            plan
        );
        assert_eq!(
            detail("apply_patch", r#"{"description":"patch main.ts"}"#),
            "patch main.ts"
        );
        assert_eq!(
            detail(
                "apply_patch",
                r#"{"command":"*** Begin Patch","description":"d"}"#
            ),
            "*** Begin Patch",
            "command ?? description"
        );
        assert_eq!(detail("apply_patch", "{}"), "");
        assert_eq!(detail("SomethingElse", r#"{"command":"x"}"#), "");
        assert_eq!(detail("Edit", "{}"), "");
        for q in ["AskUserQuestion", "question"] {
            assert_eq!(detail(q, r#"{"questions":[],"command":"x"}"#), "", "{q}");
        }

        // `deps.detail` overrides the built detail, even when empty (`??` keeps "").
        let base = ti(r#"{"status":"needsAttention"}"#);
        let rm_input = ti(r#"{"command":"rm -rf build"}"#);
        let card = |over: Option<&str>| {
            assemble(&CardInput {
                base: &base,
                tool_name: "Bash",
                tool_input: &rm_input,
                request_id: "r",
                grant: None,
                card_extra: None,
                exact: None,
                detail: over,
                marker_dbg: "",
            })
            .unwrap()
            .card
        };
        assert!(card(None).contains(r#""permissionDetail":"rm -rf build""#));
        let custom = card(Some("custom detail"));
        assert!(
            custom.contains(r#""permissionDetail":"custom detail""#),
            "{custom}"
        );
        assert!(!card(Some("")).contains("permissionDetail"));
    }
}
