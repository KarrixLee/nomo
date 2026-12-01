//! JavaScript string rules: UTF-16 length and slice, code-point caps, JS `trim` and `\s` (today's
//! `.length`, `.slice`, `Array.from`, `.trim()` and `/\s+/` uses, everywhere).
//!
//! The TypeScript engine measures text in three different units, and which one applies is part of the
//! byte contract (plan 5.3, "Truncation units"): blob fitting counts UTF-8 bytes, `plan`/`dbg`/`detail`
//! and full texts count code points (`Array.from`), and `title`/`branch`/model count UTF-16 code units
//! (`.length`/`.slice`). Each rule has exactly one function here, so a port never guesses.

use std::borrow::Cow;

/// JavaScript's `\s` and `String.prototype.trim` set: WhiteSpace plus LineTerminator (ECMA-262 12.2,
/// 12.3). It is NOT Rust's `char::is_whitespace`: JS includes U+FEFF (the BOM) and excludes U+0085
/// (NEL), and a title or question that differs there would seal different bytes than TypeScript did.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// JavaScript's LineTerminator set: where a `/m` regex's `^`/`$` match and what `.` never matches.
pub fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `s.trim()` with JavaScript's whitespace set.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `s.replace(/\s+/g, " ")`: every run of JS whitespace becomes one space. Borrowed when nothing changes,
/// which is the common case for a one-line question.
pub fn collapse_js_whitespace(s: &str) -> Cow<'_, str> {
    if is_already_collapsed(s) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut in_run = false;
    for c in s.chars() {
        if is_js_whitespace(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    Cow::Owned(out)
}

/// True when every whitespace run is already a single plain space (the replace would change nothing).
fn is_already_collapsed(s: &str) -> bool {
    let mut prev_space = false;
    for c in s.chars() {
        if is_js_whitespace(c) {
            if c != ' ' || prev_space {
                return false;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
    }
    true
}

/// `s.length`: UTF-16 code units.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `s.slice(0, max_units)` in UTF-16 code units.
///
/// Deliberate difference D1 (plan 5.6, owner decision NOM-227): where TypeScript cuts between the two
/// halves of a surrogate pair it keeps a lone high surrogate, which `JSON.stringify` then seals as a
/// `\udXXX` escape the phone may refuse. A Rust string cannot hold half a character, so that half becomes
/// U+FFFD: still one UTF-16 unit, so every length and fit computed from it matches TypeScript's. Text not
/// cut, or cut between whole characters, is identical (and borrowed).
pub fn utf16_prefix(s: &str, max_units: usize) -> Cow<'_, str> {
    let mut units = 0;
    for (index, c) in s.char_indices() {
        let width = c.len_utf16();
        if units + width > max_units {
            let head = s.get(..index).unwrap_or(s);
            return if units < max_units {
                Cow::Owned(format!("{head}\u{FFFD}"))
            } else {
                Cow::Borrowed(head)
            };
        }
        units += width;
    }
    Cow::Borrowed(s)
}

/// `Array.from(s).length`: code points.
pub fn code_point_len(s: &str) -> usize {
    s.chars().count()
}

/// `Array.from(s).slice(0, max).join("")`: the first `max` code points.
pub fn code_point_prefix(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((index, _)) => s.get(..index).unwrap_or(s),
        None => s,
    }
}

/// JavaScript's `Number(text)` (ECMA-262 StringToNumber): surrounding JS whitespace ignored, `""` is 0,
/// `Infinity` with an optional sign, unsigned `0x`/`0o`/`0b` integers, otherwise a decimal literal with
/// optional sign, fraction and exponent that must consume the whole text. Anything else is NaN. Used where
/// TypeScript read a number out of a small text file (`free-mode`, a nudge stamp) or an environment seam.
pub fn js_to_number(text: &str) -> f64 {
    let t = js_trim(text);
    if t.is_empty() {
        return 0.0;
    }
    let (sign, unsigned) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, t.get(1..).unwrap_or("")),
        Some(b'+') => (1.0, t.get(1..).unwrap_or("")),
        _ => (1.0, t),
    };
    if unsigned == "Infinity" {
        return sign * f64::INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = t.strip_prefix(prefix) {
            // A sign is not allowed before a radix prefix, and at least one digit must follow.
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits
                .chars()
                .filter_map(|c| c.to_digit(radix))
                .fold(0.0, |acc, d| acc * f64::from(radix) + f64::from(d));
        }
    }
    if is_decimal_literal(unsigned) {
        unsigned.parse::<f64>().map_or(f64::NAN, |v| sign * v)
    } else {
        f64::NAN
    }
}

/// `digits [. digits] [e|E [+|-] digits]` with at least one digit before or after the point. Rust's own
/// float parser also accepts `inf`, `nan` and `infinity`, which JavaScript does not, hence the check.
fn is_decimal_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while bytes.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    let int_digits = digits(&mut i);
    let mut frac_digits = 0;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = digits(&mut i);
    }
    if int_digits + frac_digits == 0 {
        return false;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// A JavaScript number that is exactly a whole number within ±2^53 (what `n === 1` style checks mean),
/// as an `i64`; `None` otherwise. `-0` is `0`, as in JavaScript.
pub fn js_exact_integer(n: f64) -> Option<i64> {
    if !n.is_finite() || n.fract() != 0.0 || n.abs() > 9.007_199_254_740_992e15 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a whole number within ±2^53 converts to i64 exactly"
    )]
    let whole = n as i64;
    Some(whole)
}

/// JavaScript's `parseInt(text, 10)`: leading JS whitespace skipped, optional sign, then the longest run
/// of ASCII digits; `None` (NaN) when there is none. `"12abc"` is 12 and `"1e3"` is 1, as in TypeScript.
pub fn js_parse_int(text: &str) -> Option<f64> {
    let t = text.trim_start_matches(is_js_whitespace);
    let (sign, rest) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, t.get(1..).unwrap_or("")),
        Some(b'+') => (1.0, t.get(1..).unwrap_or("")),
        _ => (1.0, t),
    };
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let digits = rest.get(..end).unwrap_or("");
    if digits.is_empty() {
        return None;
    }
    digits.parse::<f64>().ok().map(|v| sign * v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_whitespace_differs_from_rust_whitespace_where_js_does() {
        assert!(is_js_whitespace('\u{FEFF}'));
        assert!(!'\u{FEFF}'.is_whitespace());
        assert!(!is_js_whitespace('\u{0085}'));
        assert!('\u{0085}'.is_whitespace());
        assert_eq!(js_trim("\u{FEFF} a b \u{3000}"), "a b");
        assert_eq!(js_trim("\u{0085}x\u{0085}"), "\u{0085}x\u{0085}");
    }

    #[test]
    fn collapse_matches_the_regex_and_borrows_when_unchanged() {
        assert_eq!(collapse_js_whitespace("a \t\n b\u{2028}c"), "a b c");
        assert!(matches!(collapse_js_whitespace("a b c"), Cow::Borrowed(_)));
        assert_eq!(collapse_js_whitespace("a  b"), "a b");
        assert_eq!(collapse_js_whitespace(" a\t"), " a ");
    }

    #[test]
    fn utf16_units_and_the_surrogate_back_off() {
        assert_eq!(utf16_len("a🚀"), 3);
        assert_eq!(
            utf16_prefix("ab🚀c", 3),
            "ab\u{FFFD}",
            "the cut half becomes U+FFFD (D1)"
        );
        assert_eq!(
            utf16_len(&utf16_prefix("ab🚀c", 3)),
            3,
            "and keeps TypeScript's length"
        );
        assert_eq!(utf16_prefix("ab🚀c", 2), "ab");
        assert_eq!(utf16_prefix("ab🚀c", 4), "ab🚀");
        assert_eq!(utf16_prefix("修正", 1), "修");
        assert_eq!(utf16_prefix("short", 60), "short");
    }

    #[test]
    fn number_conversions_follow_javascript() {
        for (text, n) in [
            ("", 0.0),
            ("  12 ", 12.0),
            ("1e3", 1000.0),
            ("0x10", 16.0),
            ("-2.5", -2.5),
            (".5", 0.5),
            ("5.", 5.0),
            ("+Infinity", f64::INFINITY),
        ] {
            assert_eq!(js_to_number(text), n, "{text:?}");
        }
        for text in [
            "12abc", "inf", "nan", "-0x10", "0x", "1e", "e5", ".", "infinity", "1 2",
        ] {
            assert!(js_to_number(text).is_nan(), "{text:?}");
        }
        assert_eq!(js_parse_int(" 12abc"), Some(12.0));
        assert_eq!(js_parse_int("1e3"), Some(1.0));
        assert_eq!(js_parse_int("-5"), Some(-5.0));
        assert_eq!(js_parse_int("0x10"), Some(0.0));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int("\u{3000}9"), Some(9.0));
    }

    #[test]
    fn code_points() {
        assert_eq!(code_point_len("修正🚀"), 3);
        assert_eq!(code_point_prefix("修正🚀x", 3), "修正🚀");
        assert_eq!(code_point_prefix("ab", 5), "ab");
        assert_eq!(code_point_prefix("ab", 0), "");
    }

    /// NEW-22: `spec/vectors/truncate-utf16.json` (planned difference D1, plan 5.6, NOM-227). Mode "slice"
    /// is the hard cut ([`utf16_prefix`]), mode "word" is `truncateOnWord`. A row whose cut splits a
    /// surrogate pair carries `d1` (the decided form: the half character becomes U+FFFD, computed by the
    /// generator); Rust asserts `d1` where present, else the hand-written `expected`.
    #[test]
    fn truncate_utf16_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        let mut d1_rows = 0;
        for r in rows("truncate-utf16.json") {
            let name = str_at(&r, "/name");
            let text = str_at(&r, "/input/text");
            let max = usize::try_from(r["input"]["max"].as_u64().unwrap()).unwrap();
            let got = match str_at(&r, "/input/mode") {
                "slice" => utf16_prefix(text, max),
                "word" => crate::agents::title::truncate_on_word(text, max),
                other => panic!("{name}: unknown mode {other}"),
            };
            let want = r
                .get("d1")
                .map_or_else(|| str_at(&r, "/expected"), |_| str_at(&r, "/d1"));
            d1_rows += usize::from(r.get("d1").is_some());
            assert_eq!(got, want, "{name}");
        }
        assert_eq!(d1_rows, 4, "the four straddling rows carry d1");
    }
}
