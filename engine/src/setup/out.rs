//! Where `nomo setup` prints. People read stdout; with `--json` stdout carries only the one JSON result per
//! agent, so every human line (and every child's output: git, `claude plugin …`) goes to stderr instead.
//! A closed stdout or stderr (EPIPE) is not an error: the reader is gone.

use std::io::Write as _;
use std::process::Stdio;

/// The printer every part of `nomo setup` shares.
#[derive(Debug, Clone, Copy, Default)]
pub struct Out {
    json: bool,
}

impl Out {
    pub const fn new(json: bool) -> Self {
        Self { json }
    }

    /// Is this the machine-readable run (`--json`)?
    pub const fn json(self) -> bool {
        self.json
    }

    /// A line for people (`console.log`).
    pub fn say(self, line: &str) {
        if self.json {
            self.err(line);
        } else {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        }
    }

    /// Text for people with no newline added (a prompt, a picker frame).
    pub fn raw(self, text: &str) {
        if self.json {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(text.as_bytes()).and_then(|()| err.flush());
        } else {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
        }
    }

    /// An error line (`console.error`).
    pub fn err(self, line: &str) {
        let mut err = std::io::stderr().lock();
        let _ = writeln!(err, "{line}").and_then(|()| err.flush());
    }

    /// A machine-readable line: stdout, in `--json` mode only.
    pub fn result(self, line: &str) {
        if self.json {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        }
    }

    /// A child's stdout: ours, or stderr in `--json` mode.
    pub fn child_stdout(self) -> Stdio {
        if self.json {
            std::io::stderr().into()
        } else {
            Stdio::inherit()
        }
    }
}
