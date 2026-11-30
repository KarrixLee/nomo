//! Display titles from a user's own words: the word-boundary cap every generated title gets and the
//! prompt cleaner (`truncateOnWord`, `cleanPromptTitle`, `displayTitleFromUserText` in `core/adapter.ts`).
//! Used by the Cursor and Devin producers (the prompt is the title until the agent names the chat) and the
//! agent-database title lookups (activity/sqlite.rs).

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::base::jsstr::{
    collapse_js_whitespace, is_js_line_terminator, is_js_whitespace, js_trim, utf16_len,
    utf16_prefix,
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

/// `cleanPromptTitle`: drop inline-code backticks, the paired Markdown markers and leading `#` heading
/// markers, collapse whitespace, trim, cap on a word boundary. The text may be a RAW prompt (the Codex
/// `UserPromptSubmit` fallback cleans the prompt as typed, line breaks included), so the heading step
/// is the multiline rule written out ([`strip_headings`]). May return `""` (all-noise input).
pub fn clean_prompt_title(text: &str) -> String {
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
    if let Cow::Owned(changed) = strip_headings(&t) {
        t = Cow::Owned(changed);
    }
    let collapsed = collapse_js_whitespace(&t);
    truncate_on_word(js_trim(&collapsed), TITLE_MAX).into_owned()
}

/// `.replace(/^\s*#{1,6}\s+/gm, "")`. At every line start (string start, or after a JS line terminator
/// in the ORIGINAL text): the maximal whitespace run (it may cross lines), then a run of one to six `#`
/// (seven or more never matches: every backtrack leaves a `#` where `\s+` needs whitespace), then at
/// least one whitespace character, all of it greedy. The search resumes where a match ended.
fn strip_headings(s: &str) -> Cow<'_, str> {
    if !s.contains('#') {
        return Cow::Borrowed(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let line_start = i == 0 || chars.get(i - 1).copied().is_some_and(is_js_line_terminator);
        if line_start {
            let ws = count_from(&chars, i, is_js_whitespace);
            let hashes = count_from(&chars, i + ws, |c| c == '#');
            let trailing = count_from(&chars, i + ws + hashes, is_js_whitespace);
            if (1..=6).contains(&hashes) && trailing > 0 {
                i += ws + hashes + trailing;
                continue;
            }
        }
        push_at(&mut out, &chars, i);
        i += 1;
    }
    Cow::Owned(out)
}

fn count_from(chars: &[char], start: usize, pred: impl Fn(char) -> bool) -> usize {
    chars
        .get(start..)
        .map_or(0, |rest| rest.iter().take_while(|&&c| pred(c)).count())
}

fn push_at(out: &mut String, chars: &[char], i: usize) {
    if let Some(&c) = chars.get(i) {
        out.push(c);
    }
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

/// `Date.parse(ts)` for the timestamps transcripts carry: the ECMAScript date-time string format
/// (`YYYY-MM-DD`, `YYYY-MM-DDTHH:mm[:ss[.sss…]]` with `Z` or `±HH:mm`, and `±YYYYYY` years), as epoch ms.
/// A date alone is UTC. A date-time WITHOUT an offset (local time) and the engine-specific legacy forms
/// read as unknown (proposed plan 5.6 row: transcripts always stamp `Z`).
pub fn parse_iso_ms(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    let mut p = 0usize;
    let digits = |p: &mut usize, n: usize| -> Option<i64> {
        let s = b.get(*p..*p + n)?;
        if !s.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *p += n;
        std::str::from_utf8(s).ok()?.parse().ok()
    };
    let year = match b.first() {
        Some(b'+' | b'-') => {
            let neg = b.first() == Some(&b'-');
            p = 1;
            let y = digits(&mut p, 6)?;
            if neg && y == 0 {
                return None; // -000000 is invalid
            }
            if neg { -y } else { y }
        }
        _ => digits(&mut p, 4)?,
    };
    let mut month = 1;
    let mut day = 1;
    if b.get(p) == Some(&b'-') {
        p += 1;
        month = digits(&mut p, 2)?;
        if b.get(p) == Some(&b'-') {
            p += 1;
            day = digits(&mut p, 2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms_of_day = 0i64;
    if p == b.len() {
        return Some(days_from_civil(year, month, day) * 86_400_000);
    }
    if b.get(p) != Some(&b'T') {
        return None;
    }
    p += 1;
    let hour = digits(&mut p, 2)?;
    if b.get(p) != Some(&b':') {
        return None;
    }
    p += 1;
    let minute = digits(&mut p, 2)?;
    let mut second = 0;
    let mut millis = 0;
    if b.get(p) == Some(&b':') {
        p += 1;
        second = digits(&mut p, 2)?;
        if b.get(p) == Some(&b'.') {
            p += 1;
            let start = p;
            while b.get(p).is_some_and(u8::is_ascii_digit) {
                p += 1;
            }
            let frac = b.get(start..p)?;
            if frac.is_empty() {
                return None;
            }
            for (i, d) in frac.iter().take(3).enumerate() {
                millis += i64::from(d - b'0') * [100, 10, 1].get(i).copied().unwrap_or(0);
            }
        }
    }
    if hour > 24
        || minute > 59
        || second > 59
        || (hour == 24 && (minute, second, millis) != (0, 0, 0))
    {
        return None;
    }
    ms_of_day += ((hour * 60 + minute) * 60 + second) * 1000 + millis;
    let offset_ms = match b.get(p) {
        Some(b'Z') if p + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            let sign = if *sign == b'-' { -1 } else { 1 };
            p += 1;
            let oh = digits(&mut p, 2)?;
            if b.get(p) != Some(&b':') {
                return None;
            }
            p += 1;
            let om = digits(&mut p, 2)?;
            if p != b.len() || oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 60 + om) * 60_000
        }
        _ => return None,
    };
    Some(days_from_civil(year, month, day) * 86_400_000 + ms_of_day - offset_ms)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm). A day past the end
/// of its month rolls over, as `Date.UTC` does.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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

    #[test]
    fn markdown_noise_is_stripped_like_the_regexes() {
        let cases = [
            ("**bold** and *it* and ***both***", "bold and it and both"),
            (
                "snake_case stays and a*b too",
                "snake_case stays and a*b too",
            ),
            ("__dunder__ _x_", "dunder x"),
            ("****a*", "*a"),
            ("*open only", "*open only"),
            ("~~gone~~ ~~~x~~ ~a~~", "gone ~x ~a~~"),
            ("`code` here", "code here"),
            ("# Title\n## Sub\n####### seven", "Title Sub ####### seven"),
            ("  #hash-not-heading", "#hash-not-heading"),
            ("#\n# b", "b"),
        ];
        for (input, want) in cases {
            assert_eq!(clean_prompt_title(input), want, "{input:?}");
        }
    }

    #[test]
    fn iso_timestamps() {
        assert_eq!(
            parse_iso_ms("2026-07-07T16:14:10.165Z"),
            Some(1_783_440_850_165)
        );
        assert_eq!(parse_iso_ms("1970-01-01"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00+01:00"), Some(-3_600_000));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.1234Z"), Some(123));
        assert_eq!(parse_iso_ms("1970-01-01T00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00"), None, "local time");
        assert_eq!(parse_iso_ms("nope"), None);
        assert_eq!(parse_iso_ms("2026-13-01"), None);
    }
}
