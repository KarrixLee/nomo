//! A Windows command line split into arguments exactly as `CommandLineToArgvW` splits it, then joined by single
//! spaces like `ps -o args=` joins argv (NOM-374). Pure and safe: the direct process read
//! (`windows_direct.rs`) hands over the kernel's raw text, and this split replaces the shell32 call sysinfo
//! made, which loaded shell32 (and user32, gdi32, combase with it) into every hook that checked the helper.
//!
//! The rules are `CommandLineToArgvW`'s, not the C runtime's (which std's own `args()` follows): they differ on
//! the program name and on `""` inside quotes, and the text every matcher reads must stay byte for byte what
//! sysinfo gave (the Windows test `the_split_matches_command_line_to_argv` checks real command lines against
//! the shell32 call itself):
//! - the program name: a leading `"` runs to the next `"` (nothing escapes), else it runs to the first space or
//!   tab; quotes elsewhere in it are kept;
//! - then space and tab separate arguments, except inside quotes;
//! - backslashes are literal unless a `"` follows them: then 2n backslashes give n and the quote opens or closes,
//!   2n + 1 give n and a literal `"`;
//! - after a quote, every third quote in an unbroken run is a literal `"` and leaves quote mode (`"a""b"` reads
//!   `a"b`, now outside quotes), and a run that closed and reopened ends outside quotes.

/// Space and tab, the only separators `CommandLineToArgvW` knows.
fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// The command line in `raw` (UTF-16, up to its first NUL) as its arguments joined by single spaces; `None` when
/// it is empty (`CommandLineToArgvW` would answer with OUR program's path, which says nothing about the process).
/// Unpaired surrogates read as U+FFFD, as sysinfo's per-argument `to_string_lossy` gave them: no separator is
/// ever part of a surrogate pair, so decoding the whole line first is the same.
pub(super) fn joined_args(raw: &[u16]) -> Option<String> {
    let end = raw.iter().position(|u| *u == 0).unwrap_or(raw.len());
    let line = String::from_utf16_lossy(raw.get(..end)?);
    let mut chars = line.chars().peekable();
    chars.peek()?;
    let mut out = String::with_capacity(line.len());
    if chars.next_if_eq(&'"').is_some() {
        out.extend(chars.by_ref().take_while(|c| *c != '"'));
    } else {
        while let Some(c) = chars.next_if(|c| !is_blank(*c)) {
            out.push(c);
        }
    }
    while chars.next_if(|c| is_blank(*c)).is_some() {}
    if chars.peek().is_none() {
        return Some(out);
    }
    out.push(' ');
    // `quotes`: 0 outside quotes, 1 inside, 2 just closed (a third quote in the same run is a literal one).
    // `backslashes`: how many backslashes `out` ends with since the last other character.
    let (mut quotes, mut backslashes) = (0u8, 0usize);
    while let Some(c) = chars.next() {
        match c {
            c if is_blank(c) && quotes == 0 => {
                backslashes = 0;
                while chars.next_if(|c| is_blank(*c)).is_some() {}
                if chars.peek().is_some() {
                    out.push(' ');
                }
            }
            '\\' => {
                out.push('\\');
                backslashes += 1;
            }
            '"' => {
                // Each backslash is one byte, so cutting `drop` bytes removes exactly that many of them.
                let escaped = backslashes % 2 == 1;
                let drop = backslashes / 2 + usize::from(escaped);
                out.truncate(out.len().saturating_sub(drop));
                if escaped {
                    out.push('"');
                } else {
                    quotes += 1;
                }
                backslashes = 0;
                while chars.next_if_eq(&'"').is_some() {
                    quotes += 1;
                    if quotes == 3 {
                        out.push('"');
                        quotes = 0;
                    }
                }
                if quotes == 2 {
                    quotes = 0;
                }
            }
            c => {
                out.push(c);
                backslashes = 0;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::joined_args;

    fn split(line: &str) -> Option<String> {
        joined_args(&line.encode_utf16().collect::<Vec<u16>>())
    }

    #[test]
    fn the_program_name_follows_its_own_rule() {
        assert_eq!(
            split(r#""C:\Program Files\nomo.exe" cc-watchdog"#).as_deref(),
            Some(r"C:\Program Files\nomo.exe cc-watchdog")
        );
        assert_eq!(
            split(r"C:\nomo\nomo.exe cc-watchdog").as_deref(),
            Some(r"C:\nomo\nomo.exe cc-watchdog")
        );
        // Backslashes before a quote escape nothing in the program name, and a quote ends it.
        assert_eq!(split(r#""C:\dir\"x y"#).as_deref(), Some(r"C:\dir\ x y"));
        assert_eq!(split(r#""a"b c"#).as_deref(), Some("a b c"));
        // Unquoted, it runs to the first blank, quotes and all.
        assert_eq!(split(r#"a"b c"d"#).as_deref(), Some(r#"a"b cd"#));
        assert_eq!(
            split(r#""unterminated name"#).as_deref(),
            Some("unterminated name")
        );
        assert_eq!(split("\tlead").as_deref(), Some(" lead"));
        assert_eq!(split("exe").as_deref(), Some("exe"));
        assert_eq!(split("exe   ").as_deref(), Some("exe"));
    }

    /// Microsoft's examples for `CommandLineToArgvW` (the arguments after a program name).
    #[test]
    fn the_documented_examples() {
        for (line, joined) in [
            (r#"exe "abc" d e"#, "exe abc d e"),
            (r#"exe a\\b d"e f"g h"#, r"exe a\\b de fg h"),
            (r#"exe a\\\"b c d"#, r#"exe a\"b c d"#),
            (r#"exe a\\\\"b c" d e"#, r"exe a\\b c d e"),
            (r"exe a\\\b d", r"exe a\\\b d"),
        ] {
            assert_eq!(split(line).as_deref(), Some(joined), "{line}");
        }
    }

    /// `""` inside quotes: a literal quote that leaves quote mode (the C runtime would stay in it).
    #[test]
    fn doubled_quotes_follow_shell32_not_the_c_runtime() {
        for (line, joined) in [
            (r#"exe a"b"" c d"#, r#"exe ab" c d"#),
            (r#"exe "a""b c""#, r#"exe a"b c"#),
            (r#"exe "" x"#, "exe  x"),
            (r#"exe """ x"#, r#"exe " x"#),
            (r#"exe """" x y"#, r#"exe " x y"#),
            (r#"exe """""""#, r#"exe """#),
            (r#"exe """""#, r#"exe ""#),
            (r#"exe "a b"#, "exe a b"),
            (r#"exe ""#, "exe "),
            (r#"exe \"" x"#, r#"exe " x"#),
        ] {
            assert_eq!(split(line).as_deref(), Some(joined), "{line}");
        }
    }

    #[test]
    fn blanks_nuls_and_bad_text() {
        assert_eq!(split("exe  a \t b  "), Some("exe a b".to_owned()));
        assert_eq!(split(""), None);
        assert_eq!(joined_args(&[0, 0x61]), None);
        let mut raw: Vec<u16> = "exe a".encode_utf16().collect();
        raw.extend([0, 0x62]);
        assert_eq!(
            joined_args(&raw).as_deref(),
            Some("exe a"),
            "the text ends at its first NUL"
        );
        let lone = [0x65, 0x20, 0xD800, 0x20, 0x66];
        assert_eq!(joined_args(&lone).as_deref(), Some("e \u{FFFD} f"));
        assert_eq!(
            split("exe ünï cødé 日本").as_deref(),
            Some("exe ünï cødé 日本")
        );
    }
}
