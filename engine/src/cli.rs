//! The entry table. Names are the frozen `dist/<name>.mjs` / `hook-shim.sh` names (plan section 3.1).
//!
//! M0 spike: every hook entry reads stdin to EOF and exits 0; nothing else happens yet.

use std::ffi::OsString;

/// Entries that receive the agent's hook event on stdin. They must drain it: an agent that writes
/// the event into a pipe nobody reads can block or see EPIPE.
const STDIN_ENTRIES: &[&str] = &[
    "cc-status",
    "cc-permission",
    "codex-status",
    "codex-permission",
    "cursor-status",
    "antigravity-status",
    "antigravity-approve",
    "devin-status",
    "devin-approve",
];

/// Entries this build really implements, one per line on `nomo --entries` (the M2 contract with the
/// behaviour suite, plan section 6.2: a case runs under `NOMO_ENGINE=rust` only when every entry it uses is
/// listed here). Add a name only when that entry passes its cases. M0 spike: none.
const IMPLEMENTED: &[&str] = &[];

pub fn run(entry: Option<&str>, _args: impl Iterator<Item = OsString>) -> i32 {
    match entry {
        Some("--entries") => {
            write_lines(IMPLEMENTED.iter().copied());
            0
        }
        Some("--version") => {
            write_lines(std::iter::once(concat!("nomo ", env!("CARGO_PKG_VERSION"))));
            0
        }
        Some(name) if STDIN_ENTRIES.contains(&name) => {
            // Errors are swallowed: a hook exits 0 whatever happens (the hook contract).
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            0
        }
        // The other entries (codex-notify, cc-watchdog, the commands, opencode-bridge) never read
        // stdin: the helper is detached and a command may sit on a terminal. Spike: no-op. Unknown
        // or missing entry: exit 0 in silence.
        _ => 0,
    }
}

/// Write lines to stdout on purpose, ignoring a closed pipe. `println!` panics when the reader has
/// gone (EPIPE), and an engine entry must never fail loudly (RUST-STYLE.md section 2).
fn write_lines<'a>(lines: impl Iterator<Item = &'a str>) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    for line in lines {
        if writeln!(out, "{line}").is_err() {
            return;
        }
    }
    let _ = out.flush();
}
