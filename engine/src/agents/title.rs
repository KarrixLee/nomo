//! Display titles from a user's own words: the word-boundary cap every generated title gets and the
//! prompt cleaner (`truncateOnWord`, `cleanPromptTitle`, `displayTitleFromUserText` in `core/adapter.ts`).
//! Used by the Cursor and Devin producers (the prompt is the title until the agent names the chat) and the
//! agent-database title lookups (activity/sqlite.rs).

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::base::jsstr::{
    collapse_js_whitespace, is_js_whitespace, js_trim, utf16_len, utf16_prefix,
};

/// Title length cap, in UTF-16 units: the historical 80, so the phone/island layout is unchanged. The
/// ellipsis on a cut title can add one (81), which the layout already tolerates.
pub const TITLE_MAX: usize = 80;

/// Cut on a WORD boundary with an ellipsis instead of a hard mid-word cut. At or under the cap the text is
/// returned as is. Past it: back off to the last space inside the cap (no partial word survives), strip
/// trailing punctuation and whitespace, append "…". A single long word falls back to a hard cut + "…".
pub fn truncate_on_word(s: &str, max: usize) -> Cow<'_, str> {
    if utf16_len(s) <= max {
        return Cow::Borrowed(s);
    }
    let slice = utf16_prefix(s, max);
    let cut = match slice.rfind(' ') {
        Some(i) if i > 0 => slice.get(..i).unwrap_or(&slice),
        _ => &slice,
    };
    let kept = cut.trim_end_matches(|c: char| is_js_whitespace(c) || ",;:.!?-".contains(c));
    Cow::Owned(format!("{kept}…"))
}

/// The paired-marker Markdown patterns (`*em*`, `_em_`, `~~strike~~`). Paired, never a blanket strip, so
/// `snake_case` and `a*b` survive. Compiled only when the text holds the marker character at all.
static STARS: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"\*{1,3}([^*]+?)\*{1,3}"));
static UNDERSCORES: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"_{1,3}([^_]+?)_{1,3}"));
static STRIKE: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"~~([^~]+?)~~"));
/// `^\s*#{1,6}\s+` (multiline): the input is already whitespace-collapsed (only plain spaces, no line
/// breaks), so the only line start is the text's start and `\s` can only be a space.
static HEADING: LazyLock<Regex> = LazyLock::new(|| constant_regex(r"^ *#{1,6} +"));

#[expect(
    clippy::expect_used,
    reason = "the patterns are string constants that compile; tests::the_patterns_compile runs every one"
)]
fn constant_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("constant pattern compiles")
}

fn replace_all_with_group<'t>(re: &Regex, text: Cow<'t, str>) -> Cow<'t, str> {
    match re.replace_all(&text, "$1") {
        Cow::Borrowed(_) => text,
        Cow::Owned(changed) => Cow::Owned(changed),
    }
}

/// Clean an already whitespace-collapsed prompt into a title: drop inline-code backticks, the paired
/// Markdown markers and a leading heading marker, collapse again, trim, cap on a word boundary.
fn clean_prompt_title(text: &str) -> String {
    let mut t: Cow<'_, str> = if text.contains('`') {
        Cow::Owned(text.replace('`', ""))
    } else {
        Cow::Borrowed(text)
    };
    if t.contains('*') {
        t = replace_all_with_group(&STARS, t);
    }
    if t.contains('_') {
        t = replace_all_with_group(&UNDERSCORES, t);
    }
    if t.contains("~~") {
        t = replace_all_with_group(&STRIKE, t);
    }
    if t.contains('#') {
        t = match HEADING.replace(&t, "") {
            Cow::Borrowed(_) => t,
            Cow::Owned(changed) => Cow::Owned(changed),
        };
    }
    let collapsed = collapse_js_whitespace(&t);
    truncate_on_word(js_trim(&collapsed), TITLE_MAX).into_owned()
}

/// Remove every `<system-reminder>…</system-reminder>` block (the shortest closing tag after each opener).
/// An opener with no closing tag after it stays, as the regex leaves it.
fn strip_system_reminders(text: &str) -> Cow<'_, str> {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    if !text.contains(OPEN) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(OPEN) {
        let after_open = rest.get(open + OPEN.len()..).unwrap_or("");
        let Some(close) = after_open.find(CLOSE) else {
            break;
        };
        out.push_str(rest.get(..open).unwrap_or(""));
        rest = after_open.get(close + CLOSE.len()..).unwrap_or("");
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// One raw user message as a display title, or `None` when it is command or UI noise. Reminder blocks are
/// stripped first (a reminder-only message is rejected; a real prompt with an appended reminder keeps its
/// visible text); a leading `<`, the local-command `Caveat:` wrapper and command tags anywhere are noise;
/// the rest is Markdown-cleaned and word-capped. Never `Some("")`.
pub fn display_title_from_user_text(text: &str) -> Option<String> {
    let stripped = strip_system_reminders(text);
    let collapsed = collapse_js_whitespace(&stripped);
    let cleaned = js_trim(&collapsed);
    if cleaned.is_empty()
        || cleaned.starts_with('<')
        || cleaned.starts_with("Caveat:")
        || cleaned.contains("<command-name>")
        || cleaned.contains("<local-command-stdout>")
    {
        return None;
    }
    let title = clean_prompt_title(cleaned);
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn the_patterns_compile() {
        assert!(STARS.is_match("*x*"));
        assert!(UNDERSCORES.is_match("_x_"));
        assert!(STRIKE.is_match("~~x~~"));
        assert!(HEADING.is_match("# x"));
    }

    #[test]
    fn title_vectors() {
        for r in rows("m5-title.json") {
            let name = str_at(&r, "/name");
            let text = str_at(&r, "/input/text");
            let got = match str_at(&r, "/input/kind") {
                "truncate" => Some(truncate_on_word(text, TITLE_MAX).into_owned()),
                _ => display_title_from_user_text(text),
            };
            assert_eq!(got.as_deref(), r["expected"].as_str(), "{name}");
        }
    }
}
