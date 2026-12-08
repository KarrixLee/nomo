//! The agent picker: an arrow-key list on a raw terminal, and the numbered prompt for a terminal that cannot go
//! raw (or `NOMO_TEST_NUMBERED_PROMPT=1`). Hand-rolled on termios + ANSI with std and rustix only: no TUI crate
//! for one list.
//!
//! Keys: ↑/k ↓/j move, space ticks, 1-9 ticks that row, Enter installs the ticked agents, q / Esc / Ctrl-D quit,
//! Ctrl-C (a byte in raw mode, not a signal) interrupts. A lone Esc is told from the first byte of an arrow key
//! by waiting 50 ms for a continuation (half a second of nothing after a keypress reads as a hang).

use std::io::BufRead as _;

use super::agents::{ALL, AgentId};
use super::ctx::Ctx;
#[cfg(unix)]
use super::style::fit;
use crate::base::paths::process_env;

/// How the prompt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Install,
    Quit,
    Interrupt,
}

/// THE one interactivity gate: both ends a terminal. With stdin piped there is nobody to answer; with stdout
/// piped the menu is painted into a file.
pub fn interactive() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// One line from stdin, or `None` at end of input (Ctrl-D on an empty line, a closed pipe).
pub fn ask(ctx: &Ctx, prompt: &str) -> Option<String> {
    ctx.out.raw(prompt);
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_owned()),
    }
}

impl Ctx {
    /// The plan as numbered rows (the non-interactive render, and the numbered prompt's screen).
    pub fn render(&self, selected: &[AgentId]) {
        self.say("");
        for (i, a) in ALL.into_iter().enumerate() {
            let on = selected.contains(&a);
            let missing = if self.detect(a) {
                String::new()
            } else {
                self.dim("  (not detected)")
            };
            self.say(&format!(
                "  {}. [{}] {}{missing}",
                i + 1,
                if on { "*" } else { " " },
                self.bold(a.label())
            ));
            if on {
                for line in self.plan(a).iter() {
                    self.say(&format!("         {}", self.dim(line)));
                }
            }
        }
        self.say("");
    }

    pub fn choose(&self, selected: &mut Vec<AgentId>) -> Choice {
        if interactive() && process_env("NOMO_TEST_NUMBERED_PROMPT").as_deref() != Some("1") {
            #[cfg(unix)]
            if let Some(choice) = arrows::choose(self, selected) {
                return choice;
            }
        }
        if self.choose_numbered(selected) {
            Choice::Install
        } else {
            Choice::Quit
        }
    }

    /// The pre-arrow prompt, kept for a terminal that cannot go raw. The tty stays canonical and does the echo
    /// and the backspace in the kernel.
    fn choose_numbered(&self, selected: &mut Vec<AgentId>) -> bool {
        loop {
            self.render(selected);
            let prompt = format!(
                "{} to install the ticked agents, a number to tick/untick, {} to quit: ",
                self.bold("Enter"),
                self.bold("q")
            );
            let Some(line) = ask(self, &prompt) else {
                self.say("");
                return false;
            };
            let answer = line.trim();
            if answer.is_empty() {
                return !selected.is_empty();
            }
            if answer == "q" || answer == "quit" {
                return false;
            }
            let mut understood = false;
            for tok in answer.split(|c: char| c == ',' || c.is_whitespace()) {
                if let Ok(n) = tok.parse::<usize>()
                    && let Some(a) = n.checked_sub(1).and_then(|i| ALL.get(i)).copied()
                {
                    toggle(selected, a);
                    understood = true;
                }
            }
            if !understood {
                self.say(&format!(
                    "  {}",
                    self.dim(&format!("not a choice: {answer}"))
                ));
            }
        }
    }

    /// The frame as lines. `cursor` `None` is the settled frame left on screen after the prompt ends: same
    /// list, no marker, no key hints. Unix only: the arrow picker is termios (the numbered prompt elsewhere).
    #[cfg(unix)]
    fn frame(&self, selected: &[AgentId], detected: &[bool], cursor: Option<usize>) -> Vec<String> {
        let mut rows = vec![String::new()];
        for (i, a) in ALL.into_iter().enumerate() {
            let on = selected.contains(&a);
            let here = cursor == Some(i);
            let label = if detected.get(i).copied().unwrap_or(false) {
                format!("{}{}", self.bold(a.label()), self.dim("  (detected)"))
            } else {
                self.dim(&format!("{}  (not detected)", a.label()))
            };
            rows.push(format!(
                "  {} {} [{}] {label}",
                if here {
                    self.bold("❯")
                } else {
                    " ".to_owned()
                },
                self.dim(&format!("{}.", i + 1)),
                if on { "*" } else { " " }
            ));
            // The plan follows the CURSOR as well as the tick.
            if on || here {
                for line in self.plan(a).iter() {
                    rows.push(format!("         {}", self.dim(line)));
                }
            }
        }
        rows.push(String::new());
        if cursor.is_some() {
            rows.push(format!(
                "  {}",
                self.dim("enter install the ticked agents · space tick/untick · ↑↓ move · q quit")
            ));
        }
        rows
    }
}

fn toggle(selected: &mut Vec<AgentId>, a: AgentId) {
    if let Some(at) = selected.iter().position(|x| *x == a) {
        selected.remove(at);
    } else {
        selected.push(a);
    }
}

#[cfg(unix)]
mod arrows {
    use std::io::Read as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::termios::{
        InputModes, LocalModes, OptionalActions, OutputModes, Termios, tcgetattr, tcsetattr,
    };

    use std::fmt::Write as _;
    use std::io::Write as _;

    use super::{ALL, AgentId, Choice, Ctx, fit, toggle};

    const HIDE_CURSOR: &str = "\u{1b}[?25l";
    const SHOW_CURSOR: &str = "\u{1b}[?25h";

    /// The terminal as it was, put back on every way out (Enter, q, Ctrl-C, a signal, an error, a panic).
    struct Raw {
        saved: Termios,
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, &self.saved);
            let mut out = std::io::stdout().lock();
            let _ = out
                .write_all(SHOW_CURSOR.as_bytes())
                .and_then(|()| out.flush());
        }
    }

    /// Raw mode as libuv's `setRawMode(true)` sets it: no echo, no line editing, no signals from keys, but
    /// OUTPUT processing kept (so `\n` still returns the carriage).
    fn enter_raw() -> Option<Raw> {
        let stdin = std::io::stdin();
        let saved = tcgetattr(&stdin).ok()?;
        let mut raw = saved.clone();
        raw.input_modes -= InputModes::BRKINT
            | InputModes::ICRNL
            | InputModes::INPCK
            | InputModes::ISTRIP
            | InputModes::IXON;
        raw.output_modes |= OutputModes::ONLCR;
        raw.local_modes -=
            LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN | LocalModes::ISIG;
        raw.control_modes |= rustix::termios::ControlModes::CS8;
        tcsetattr(&stdin, OptionalActions::Now, &raw).ok()?;
        Some(Raw { saved })
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Key {
        Up,
        Down,
        Space,
        Enter,
        Quit,
        CtrlC,
        Digit(usize),
        Other,
    }

    /// Wait up to `ms` for stdin to have bytes.
    fn readable(ms: i64) -> bool {
        let stdin = std::io::stdin();
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: ms / 1000,
            tv_nsec: (ms % 1000) * 1_000_000,
        };
        poll(&mut fds, Some(&timeout)).is_ok_and(|n| n > 0)
    }

    /// Decode the keys in `buf` (one read's worth). A lone trailing Esc waits 50 ms for its continuation.
    fn decode(buf: &mut Vec<u8>, keys: &mut Vec<Key>) {
        let mut i = 0;
        while let Some(&b) = buf.get(i) {
            i += 1;
            let key = match b {
                0x1b => {
                    if buf.get(i).is_none() && readable(50) {
                        let mut more = [0_u8; 64];
                        if let Ok(n) = std::io::stdin().lock().read(&mut more) {
                            buf.extend_from_slice(more.get(..n).unwrap_or_default());
                        }
                    }
                    match (buf.get(i).copied(), buf.get(i + 1).copied()) {
                        (Some(b'[' | b'O'), Some(c)) => {
                            i += 2;
                            // Skip the parameters of a longer CSI sequence (`ESC [ 1 ; 5 A`).
                            let mut last = c;
                            while last.is_ascii_digit() || last == b';' {
                                match buf.get(i).copied() {
                                    Some(n) => {
                                        last = n;
                                        i += 1;
                                    }
                                    None => break,
                                }
                            }
                            match last {
                                b'A' => Key::Up,
                                b'B' => Key::Down,
                                _ => Key::Other,
                            }
                        }
                        // Esc + a key is that key with meta (what node's decoder reports): Esc + q still quits.
                        (Some(_), _) => continue,
                        (None, _) => Key::Quit,
                    }
                }
                b'\r' | b'\n' => Key::Enter,
                b' ' => Key::Space,
                b'q' | 0x04 => Key::Quit,
                0x03 => Key::CtrlC,
                b'k' => Key::Up,
                b'j' => Key::Down,
                b'1'..=b'9' => Key::Digit(usize::from(b - b'0')),
                _ => Key::Other,
            };
            keys.push(key);
        }
        buf.clear();
    }

    struct Painter {
        /// The visible width of every line on screen (not a count: after a resize those differ).
        painted: Vec<usize>,
        color: bool,
    }

    impl Painter {
        /// Redraw in place: back up over the last frame, overwrite it line by line, erase what the old frame
        /// had below the new one. Never a screen clear: the banner above survives, the scrollback stays clean.
        /// ponytail: assumes the emulator reflows on resize (Terminal.app, iTerm2, VS Code, Ghostty, vte do);
        /// one that clips instead (xterm) loses the banner for one frame.
        fn paint(&mut self, rows: &[String]) {
            let cols = super::super::style::columns().unwrap_or(80).max(1);
            let up: usize = self.painted.iter().map(|w| w.div_ceil(cols).max(1)).sum();
            let lines: Vec<(String, usize)> = rows
                .iter()
                .map(|r| fit(r, cols.saturating_sub(2).max(8), self.color))
                .collect();
            self.painted = lines.iter().map(|(_, w)| *w).collect();
            let mut text = String::new();
            if up > 0 {
                let _ = write!(text, "\u{1b}[{up}A");
            }
            text.push('\r');
            let body: Vec<String> = lines.iter().map(|(l, _)| format!("\u{1b}[2K{l}")).collect();
            text.push_str(&body.join("\n"));
            text.push_str("\n\u{1b}[0J");
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
        }
    }

    /// The arrow list, or `None` when the terminal will not go raw (the caller falls back to numbers).
    pub fn choose(ctx: &Ctx, selected: &mut Vec<AgentId>) -> Option<Choice> {
        let detected: Vec<bool> = ALL.iter().map(|a| ctx.detect(*a)).collect();
        let hold = ctx.sigint.hold(); // a `kill -INT` from elsewhere: put the terminal back, then 130
        let raw = enter_raw()?;
        let resized = Arc::new(AtomicBool::new(false));
        let winch =
            signal_hook::flag::register(signal_hook::consts::SIGWINCH, Arc::clone(&resized));
        let mut painter = Painter {
            painted: Vec::new(),
            color: ctx.style.color,
        };
        {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(HIDE_CURSOR.as_bytes());
        }
        // Open on the first agent this machine has (already ticked), so its plan is the one on screen.
        let mut cursor = detected.iter().position(|d| *d).unwrap_or(0);
        painter.paint(&ctx.frame(selected, &detected, Some(cursor)));
        let n = ALL.len();
        let result = 'outer: loop {
            if ctx.sigint.seen() {
                break Choice::Interrupt;
            }
            if resized.swap(false, Ordering::Relaxed) {
                painter.paint(&ctx.frame(selected, &detected, Some(cursor)));
            }
            if !readable(100) {
                continue;
            }
            let mut chunk = [0_u8; 256];
            let got = std::io::stdin().lock().read(&mut chunk);
            let mut buf = match got {
                // Stdin ENDED (pty hangup): the same "no" as q.
                Ok(0) | Err(_) => break Choice::Quit,
                Ok(k) => chunk.get(..k).unwrap_or_default().to_vec(),
            };
            let mut keys = Vec::new();
            decode(&mut buf, &mut keys);
            let mut changed = false;
            for key in keys {
                match key {
                    Key::CtrlC => break 'outer Choice::Interrupt,
                    Key::Enter => {
                        break 'outer if selected.is_empty() {
                            Choice::Quit
                        } else {
                            Choice::Install
                        };
                    }
                    Key::Quit => break 'outer Choice::Quit,
                    Key::Up => cursor = (cursor + n - 1) % n,
                    Key::Down => cursor = (cursor + 1) % n,
                    Key::Space => {
                        if let Some(a) = ALL.get(cursor) {
                            toggle(selected, *a);
                        }
                    }
                    // The numbered list this replaced is muscle memory.
                    Key::Digit(d) if d <= n => {
                        cursor = d - 1;
                        if let Some(a) = ALL.get(cursor) {
                            toggle(selected, *a);
                        }
                    }
                    Key::Digit(_) | Key::Other => continue, // no repaint, no noise
                }
                changed = true;
            }
            if changed {
                painter.paint(&ctx.frame(selected, &detected, Some(cursor)));
            }
        };
        painter.paint(&ctx.frame(selected, &detected, None));
        // SIGWINCH's default is to ignore it, which is what an unregistered handler leaves.
        if let Ok(id) = winch {
            signal_hook::low_level::unregister(id);
        }
        drop(raw);
        drop(hold);
        Some(result)
    }
}
