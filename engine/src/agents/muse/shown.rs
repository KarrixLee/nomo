//! Text out of a Muse Code request, as the phone may show it: every character that hides, or that reorders
//! what is around it, is written out as `⟨U+202E⟩`. A card must read as what would really run.

use std::borrow::Cow;
use std::fmt::Write as _;

/// Never visible, or changes how its neighbours are shown.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
        | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffc}' | '\u{e0000}'..='\u{e0fff}')
}

/// `c` belongs where it stands: a line's own whitespace, or what joins emoji and letters of scripts that need it.
fn at_home(before: Option<char>, c: char, after: Option<char>) -> bool {
    let beyond_ascii = |c: Option<char>| c.is_some_and(|c| !c.is_ascii() && !c.is_whitespace());
    match c {
        '\n' | '\t' => true,
        '\r' => after == Some('\n'),
        '\u{200c}' | '\u{200d}' => beyond_ascii(before) && beyond_ascii(after),
        '\u{fe0f}' => beyond_ascii(before),
        _ => false,
    }
}

/// `text` with its hidden characters written out.
pub fn shown(text: &str) -> Cow<'_, str> {
    if text.is_ascii() && !text.contains(|c: char| hidden(c) && !matches!(c, '\n' | '\t')) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if hidden(c) && !at_home(before, c, chars.peek().copied()) {
            let _ = write!(out, "⟨U+{:04X}⟩", u32::from(c));
        } else {
            out.push(c);
        }
        before = Some(c);
    }
    Cow::Owned(out)
}

/// [`shown`] on one line: a line break is written out too, so a fact cannot pretend to be two.
pub fn shown_line(text: &str) -> String {
    shown(text)
        .replace('\r', "⟨U+000D⟩")
        .replace('\n', "⟨U+000A⟩")
        .replace('\t', " ")
}

/// A name that is plain letters everywhere (a tool, a host): every other character is written out, so no
/// look-alike letter can pass for the one it copies. So is a space nobody would notice: at an end, or after
/// another one.
pub fn shown_name(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let between = before.is_some_and(|b| b != ' ') && chars.peek().is_some();
        if c.is_ascii_graphic() || (c == ' ' && between) {
            out.push(c);
        } else {
            let _ = write!(out, "⟨U+{:04X}⟩", u32::from(c));
        }
        before = Some(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_hides_is_written_out_and_ordinary_text_stays() {
        for same in [
            "git push\n\tx\r\ny",
            "naïve 日本語 עברית",
            "👩\u{200d}💻 ❤\u{fe0f}",
            "می\u{200c}خواهم",
            "",
        ] {
            assert_eq!(shown(same), same);
        }
        for (text, want) in [
            ("a\u{202e}b", "a⟨U+202E⟩b"),
            ("rm\u{200b} x", "rm⟨U+200B⟩ x"),
            ("a\u{200d}b", "a⟨U+200D⟩b"),
            ("a\rb", "a⟨U+000D⟩b"),
            ("\u{1b}[2K", "⟨U+001B⟩[2K"),
            ("\u{feff}x", "⟨U+FEFF⟩x"),
            ("x\u{e0041}", "x⟨U+E0041⟩"),
            ("a\u{2800}b\u{fffc}", "a⟨U+2800⟩b⟨U+FFFC⟩"),
        ] {
            assert_eq!(shown(text), want);
        }
        assert_eq!(shown_line("a\nb\tc"), "a⟨U+000A⟩b c");
        assert_eq!(shown_name("B\u{430}sh x\n"), "B⟨U+0430⟩sh x⟨U+000A⟩");
        assert_eq!(shown_name(" a  b "), "⟨U+0020⟩a ⟨U+0020⟩b⟨U+0020⟩");
    }
}
