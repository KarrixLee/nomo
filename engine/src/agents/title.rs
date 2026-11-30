//! Display-title cleaning shared by every agent (`adapter.ts` `cleanPromptTitle`, `truncateOnWord`,
//! `displayTitleFromUserText`, and the ISO timestamp read behind `hook.ts` `transcriptStartMs`).
//!
//! The TypeScript versions are regular expressions; they are written out by hand here (no regex engine
//! on the hook path, plan 3.2), each with the exact match semantics of its JavaScript pattern spelled out
//! where it is not obvious. Lengths are UTF-16 units, as `.length`/`.slice` count them.

use std::borrow::Cow;

use crate::base::jsstr::{
    collapse_js_whitespace, is_js_line_terminator, is_js_whitespace, js_trim, utf16_len,
    utf16_prefix,
};

/// The title cap (`TITLE_MAX`): the ellipsis of a cut title can add one unit (≤ 81).
pub const TITLE_MAX: usize = 80;

/// `truncateOnWord(s, 80)`: verbatim at or under the cap; past it, cut at the last space inside the cap
/// (a single long word is hard-cut), strip trailing `[\s,;:.!?-]+`, append `…`.
pub fn truncate_on_word(s: &str) -> Cow<'_, str> {
    if utf16_len(s) <= TITLE_MAX {
        return Cow::Borrowed(s);
    }
    let slice = utf16_prefix(s, TITLE_MAX);
    // `lastIndexOf(" ")` (ASCII space only) and `> 0`: a space at index 0 does not count.
    let cut = match slice.rfind(' ') {
        Some(i) if i > 0 => slice.get(..i).unwrap_or(&slice),
        _ => &slice,
    };
    let stripped =
        cut.trim_end_matches(|c: char| is_js_whitespace(c) || ",;:.!?-".contains(c));
    Cow::Owned(format!("{stripped}…"))
}

/// `cleanPromptTitle`: strip the Markdown noise a raw prompt carries (backticks, paired `*`/`_` emphasis,
/// `~~strike~~`, leading `#` headings), collapse whitespace, trim, then [`truncate_on_word`]. Paired
/// markers only, so `snake_case` and `a*b` survive. May return `""` (all-noise input).
pub fn clean_prompt_title(text: &str) -> String {
    let no_ticks: String = text.chars().filter(|&c| c != '`').collect();
    let starred = strip_emphasis(&no_ticks, '*');
    let underscored = strip_emphasis(&starred, '_');
    let struck = strip_strike(&underscored);
    let unheaded = strip_headings(&struck);
    let collapsed = collapse_js_whitespace(&unheaded);
    truncate_on_word(js_trim(&collapsed)).into_owned()
}

/// `.replace(/M{1,3}([^M]+?)M{1,3}/g, "$1")` for one marker character M.
///
/// A match can only start where at most three markers remain in the current run (more, and the greedy
/// opening is followed by a marker, which `[^M]` refuses at every backtrack); the content is then the
/// whole following non-marker run (the lazy group can only stop before a marker), which must be followed
/// by a marker; the greedy closing takes up to three. No closing marker: no match at that position.
fn strip_emphasis(s: &str, marker: char) -> Cow<'_, str> {
    if !s.contains(marker) {
        return Cow::Borrowed(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars.get(i) != Some(&marker) {
            push_at(&mut out, &chars, i);
            i += 1;
            continue;
        }
        let run = count_from(&chars, i, |c| c == marker);
        if run > 3 {
            push_at(&mut out, &chars, i);
            i += 1;
            continue;
        }
        let content_start = i + run;
        let content_len = count_from(&chars, content_start, |c| c != marker);
        let close_start = content_start + content_len;
        if content_len == 0 || close_start >= chars.len() {
            push_at(&mut out, &chars, i);
            i += 1;
            continue;
        }
        let close = count_from(&chars, close_start, |c| c == marker).min(3);
        out.extend(chars.get(content_start..close_start).unwrap_or(&[]));
        i = close_start + close;
    }
    Cow::Owned(out)
}

/// `.replace(/~~([^~]+?)~~/g, "$1")`: exactly two tildes, the whole following non-tilde run (at least one
/// character), then exactly `~~`.
fn strip_strike(s: &str) -> Cow<'_, str> {
    if !s.contains("~~") {
        return Cow::Borrowed(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let opens = chars.get(i) == Some(&'~') && chars.get(i + 1) == Some(&'~');
        if opens {
            let content_start = i + 2;
            let content_len = count_from(&chars, content_start, |c| c != '~');
            let close = content_start + content_len;
            if content_len > 0 && chars.get(close) == Some(&'~') && chars.get(close + 1) == Some(&'~')
            {
                out.extend(chars.get(content_start..close).unwrap_or(&[]));
                i = close + 2;
                continue;
            }
        }
        push_at(&mut out, &chars, i);
        i += 1;
    }
    Cow::Owned(out)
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

/// `.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "")`: each opening tag up to the NEAREST
/// closing tag; an opening tag with no closing one after it is left as it is.
fn strip_system_reminders(text: &str) -> Cow<'_, str> {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    if !text.contains(OPEN) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after_open = rest.get(start + OPEN.len()..).unwrap_or("");
        let Some(close) = after_open.find(CLOSE) else {
            break;
        };
        out.push_str(rest.get(..start).unwrap_or(""));
        rest = after_open.get(close + CLOSE.len()..).unwrap_or("");
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// `displayTitleFromUserText`: the one gauntlet deciding "is this user text a real ask?" for the Claude
/// transcript scanner and the `UserPromptSubmit` fallback. Reminder blocks are stripped first; command
/// and UI artifacts (a leading `<`, the local-command `Caveat:` wrapper, command tags mid-string) are
/// refused; the rest is cleaned. Never `Some("")`.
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
    if hour > 24 || minute > 59 || second > 59 || (hour == 24 && (minute, second, millis) != (0, 0, 0)) {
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

    #[test]
    fn markdown_noise_is_stripped_like_the_regexes() {
        let cases = [
            ("**bold** and *it* and ***both***", "bold and it and both"),
            ("snake_case stays and a*b too", "snake_case stays and a*b too"),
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
        let long = "word ".repeat(30);
        let t = clean_prompt_title(&long);
        assert!(t.ends_with('…') && utf16_len(&t) <= 81, "{t}");
        assert_eq!(truncate_on_word(&"x".repeat(90)), format!("{}…", "x".repeat(80)));
        assert_eq!(
            truncate_on_word(&format!("{} tail, words here", "a".repeat(70))),
            format!("{} tail…", "a".repeat(70))
        );
    }

    #[test]
    fn user_text_gauntlet() {
        assert_eq!(display_title_from_user_text("<command-name>/x</command-name>"), None);
        assert_eq!(display_title_from_user_text("Caveat: local"), None);
        assert_eq!(display_title_from_user_text("<system-reminder>r</system-reminder>"), None);
        assert_eq!(
            display_title_from_user_text("Fix it <system-reminder>a</system-reminder> now").as_deref(),
            Some("Fix it now")
        );
        assert_eq!(
            display_title_from_user_text("keep <system-reminder> open").as_deref(),
            Some("keep <system-reminder> open"),
            "an unclosed tag is not stripped"
        );
        assert_eq!(display_title_from_user_text("**"), Some("**".to_owned()));
        assert_eq!(display_title_from_user_text("`"), None);
    }

    #[test]
    fn iso_timestamps() {
        assert_eq!(parse_iso_ms("2026-07-07T16:14:10.165Z"), Some(1_783_440_850_165));
        assert_eq!(parse_iso_ms("1970-01-01"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00+01:00"), Some(-3_600_000));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.1234Z"), Some(123));
        assert_eq!(parse_iso_ms("1970-01-01T00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00"), None, "local time");
        assert_eq!(parse_iso_ms("nope"), None);
        assert_eq!(parse_iso_ms("2026-13-01"), None);
    }
}
