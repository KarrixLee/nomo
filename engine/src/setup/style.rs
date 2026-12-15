//! Colour, the banner and line fitting for `nomo setup`.
//!
//! One colour decision for the whole run, so `NO_COLOR` turns off the banner and the bold/dim runs together
//! instead of half of them. `NO_COLOR` is honoured as the convention defines it (set and non-empty disables);
//! `FORCE_COLOR` is the counterweight for a caller that wants ANSI down a pipe anyway (`0` still means off).
//! `--json` never colours: stdout is data there and the human text goes to stderr.

use std::fmt::Write as _;

use std::io::IsTerminal as _;

use crate::base::paths::process_env;

/// Is colour on for this run?
pub fn color_wanted(json: bool) -> bool {
    if json || process_env("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    (std::io::stdout().is_terminal() && escapes_shown())
        || process_env("FORCE_COLOR").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Does this terminal show ANSI escapes as colour? Everywhere but Windows, yes. On Windows the classic console
/// (a PowerShell or cmd window outside Windows Terminal) prints them as text unless the program switches it
/// over, which needs a console call the engine makes no `unsafe` for: colour only where a terminal says it
/// reads them (Windows Terminal's `WT_SESSION`, mintty's or VS Code's `TERM` / `TERM_PROGRAM`, `ConEmu`'s
/// `ConEmuANSI=ON`).
fn escapes_shown() -> bool {
    let set = |v: &str| process_env(v).is_some_and(|x| !x.is_empty());
    !cfg!(windows)
        || set("WT_SESSION")
        || set("TERM")
        || set("TERM_PROGRAM")
        || process_env("ConEmuANSI").as_deref() == Some("ON")
}

/// The width of the terminal on stdout (`process.stdout.columns`), or `None` when stdout is not one.
pub fn columns() -> Option<usize> {
    #[cfg(unix)]
    {
        let out = std::io::stdout();
        if !out.is_terminal() {
            return None;
        }
        rustix::termios::tcgetwinsize(&out)
            .ok()
            .map(|w| usize::from(w.ws_col))
            .filter(|c| *c > 0)
    }
    #[cfg(windows)]
    {
        None
    }
}

/// Bold and dim, or the text as is.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub color: bool,
}

impl Style {
    pub fn bold(self, s: &str) -> String {
        if self.color {
            format!("\u{1b}[1m{s}\u{1b}[0m")
        } else {
            s.to_owned()
        }
    }
    pub fn dim(self, s: &str) -> String {
        if self.color {
            format!("\u{1b}[2m{s}\u{1b}[0m")
        } else {
            s.to_owned()
        }
    }
}

// ── the banner ───────────────────────────────────────────────────────────────────────────────────
//
// TYPOGRAPHIC, not pictorial: the Nomo mark is a soft pastel gradient with no strong silhouette, so what
// survives at terminal resolution is its COLOUR: the coral→periwinkle sweep across the wordmark and a rule.

const CORAL: [f64; 3] = [222.0, 152.0, 131.0];
const PERI: [f64; 3] = [150.0, 158.0, 240.0];
/// Both tones are pale enough to vanish on a white terminal: at 0.78 the worst letter clears 4.5 : 1 against
/// white AND against #1a1b1e, so ONE banner ships for light and dark terminals both.
const SWEEP_DIM: f64 = 0.78;
pub const TAGLINE: &str = "Nomo plugin installer";

/// `s` painted with the icon's gradient, one 24-bit escape per character.
#[expect(
    clippy::many_single_char_names,
    reason = "a colour ramp: index, step, channel, the usual maths names"
)]
fn sweep(s: &str, bold: bool) -> String {
    let count = s.chars().count();
    let n = f64::from(u32::try_from(count.saturating_sub(1).max(1)).unwrap_or(u32::MAX));
    let mut out = String::from(if bold { "\u{1b}[1m" } else { "" });
    for (i, ch) in s.chars().enumerate() {
        let i = f64::from(u32::try_from(i).unwrap_or(u32::MAX));
        let c = |k: usize| {
            let a = CORAL.get(k).copied().unwrap_or_default();
            let b = PERI.get(k).copied().unwrap_or_default();
            js_round((a + (b - a) * i / n) * SWEEP_DIM)
        };
        let _ = write!(out, "\u{1b}[38;2;{};{};{}m{ch}", c(0), c(1), c(2));
    }
    out.push_str("\u{1b}[0m");
    out
}

/// `Math.round` for a colour channel in 0..=255.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is a colour channel already inside 0..=255; floor(x + 0.5) is Math.round there"
)]
fn js_round(x: f64) -> u8 {
    (x + 0.5).floor().clamp(0.0, 255.0) as u8
}

/// The banner lines. Not a TTY (a pipe, a CI log), `NO_COLOR`, or a window too narrow for the rule: the one-liner.
pub fn banner(style: Style, version: &str) -> Vec<String> {
    let wide = columns().unwrap_or(0) >= TAGLINE.len() + 4;
    if !style.color || !wide {
        return vec![format!(
            "{} {} — {TAGLINE}",
            style.bold("nomo-ai"),
            style.dim(version)
        )];
    }
    vec![
        String::new(),
        format!("  {} {}", sweep("nomo-ai", true), style.dim(version)),
        format!("  {}", sweep(&"─".repeat(TAGLINE.len()), false)),
        format!("  {}", style.dim(TAGLINE)),
    ]
}

/// One terminal row per line (`fit`): ANSI runs are copied through and cost no width; a longer line is cut
/// with `…`. Returns the line and its visible width.
pub fn fit(s: &str, w: usize, color: bool) -> (String, usize) {
    let mut out = String::with_capacity(s.len());
    let mut n = 0;
    let mut chars = s.char_indices();
    while let Some((i, ch)) = chars.next() {
        if ch == '\u{1b}' {
            let Some(end) = s.get(i..).and_then(|rest| rest.find('m')) else {
                break;
            };
            out.push_str(s.get(i..=i + end).unwrap_or_default());
            // Skip what was copied.
            for _ in 0..s.get(i..i + end).map_or(0, |r| r.chars().count()) {
                chars.next();
            }
        } else if n < w {
            out.push(ch);
            n += 1;
        } else {
            out.push_str(if color { "\u{1b}[0m…" } else { "…" });
            return (out, n + 1);
        }
    }
    (out, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_escapes_free_and_cuts_with_an_ellipsis() {
        assert_eq!(fit("abc", 5, false), ("abc".to_owned(), 3));
        assert_eq!(fit("abcdef", 3, false), ("abc…".to_owned(), 4));
        assert_eq!(
            fit("\u{1b}[1mab\u{1b}[0m", 2, true),
            ("\u{1b}[1mab\u{1b}[0m".to_owned(), 2)
        );
        assert_eq!(
            fit("\u{1b}[2mabc\u{1b}[0m", 2, true),
            ("\u{1b}[2mab\u{1b}[0m…".to_owned(), 3)
        );
    }

    #[test]
    fn the_sweep_runs_coral_to_periwinkle_darkened() {
        let s = sweep("ab", false);
        // 222*0.78 = 173.16, 152*0.78 = 118.56, 131*0.78 = 102.18 → 173;119;102; the last letter is PERI*0.78.
        assert!(s.starts_with("\u{1b}[38;2;173;119;102ma"));
        assert!(s.contains("\u{1b}[38;2;117;123;187mb"));
        assert!(s.ends_with("\u{1b}[0m"));
    }
}
