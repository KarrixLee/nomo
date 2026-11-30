//! The entry table. Names are the frozen `dist/<name>.mjs` / `hook-shim.sh` names (plan section 3.1).
//!
//! Every entry exits 0 whatever happens (the hook contract). An entry not implemented yet still drains its
//! stdin and exits 0; `--entries` names only the implemented ones (the contract with the behaviour suite).

use std::ffi::OsString;

use serde::Serialize;

use crate::agents::Agent;
use crate::base::paths::{StatePaths, process_env};
use crate::base::seams::Seams;
use crate::base::trace::TraceFile;
use crate::base::version::PLUGIN_VERSION;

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
/// listed here). Add a name only when that entry passes its cases.
const IMPLEMENTED: &[&str] = &["cc-status", "codex-status", "codex-notify"];

pub fn run(entry: Option<&str>, args: impl Iterator<Item = OsString>) -> i32 {
    install_panic_hook(entry.unwrap_or(""));
    match entry {
        Some("--entries") => {
            write_lines(IMPLEMENTED.iter().copied());
            0
        }
        // Exactly the plugin version (what `x-cc-version` and the pidfile carry), nothing else.
        Some("--version") => {
            write_lines(std::iter::once(PLUGIN_VERSION));
            0
        }
        Some(name @ ("cc-status" | "codex-status" | "codex-notify")) => {
            let args: Vec<OsString> = args.collect();
            // `--check` prints the entry's usage and reads nothing. For the notify backstop only as the SOLE
            // argument: a chained notify program's own arguments may say `--check`.
            let check = if name == "codex-notify" {
                args.len() == 1 && args.first().is_some_and(|a| a == "--check")
            } else {
                args.iter().any(|a| a == "--check")
            };
            if check {
                write_lines(std::iter::once(usage(name)));
                return 0;
            }
            match name {
                "cc-status" => run_status_hook(Agent::Claude),
                "codex-status" => run_status_hook(Agent::Codex),
                _ => run_notify_backstop(args),
            }
            0
        }
        Some(name) if STDIN_ENTRIES.contains(&name) => {
            // Errors are swallowed: a hook exits 0 whatever happens (the hook contract).
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            0
        }
        // The other entries (codex-notify, cc-watchdog, the commands, opencode-bridge) never read
        // stdin: the helper is detached and a command may sit on a terminal. Not implemented yet:
        // exit 0. Unknown or missing entry: exit 0 in silence.
        _ => 0,
    }
}

/// The `--check` usage line of an implemented hook entry.
fn usage(entry: &str) -> &'static str {
    match entry {
        "cc-status" => {
            "usage: cc-status  — the Claude Code status hook: reads one hook event (JSON) on stdin, prints nothing (but a phone interrupt's stop line), always exits 0"
        }
        "codex-status" => {
            "usage: codex-status  — the Codex status hook: reads one hook event (JSON) on stdin, prints nothing, always exits 0"
        }
        _ => {
            "usage: codex-notify [-- <chained notify program…>] <json>  — the Codex turn-complete backstop: the payload is the last argument; prints nothing, always exits 0"
        }
    }
}

/// `codex-notify`: the payload is the LAST argument (Codex appends exactly one JSON argument; `hook-shim.sh`
/// may put a chained program before it).
fn run_notify_backstop(args: Vec<OsString>) {
    let payload = args.into_iter().last().unwrap_or_default();
    crate::hook::notify::run_notify(
        &crate::hook::HookEnv::from_process(),
        &payload.to_string_lossy(),
    );
}

/// `cc-status` / `codex-status`: read the event from stdin (bounded, plan 5.6 D13) and run the pipeline.
fn run_status_hook(agent: Agent) {
    let Some(raw) = crate::hook::read_stdin_event(std::io::stdin().lock()) else {
        return;
    };
    let env = crate::hook::HookEnv::from_process();
    crate::hook::run::run_hook(&env, agent, &raw, &mut std::io::stdout().lock());
}

/// The one trace line a panic leaves. Only the entry and the source location: never the panic message,
/// which could carry data from the event (a title, a path) or worse (RUST-STYLE section 6).
#[derive(Serialize)]
struct PanicTrace<'a> {
    event: &'static str,
    entry: &'a str,
    at: Option<String>,
}

/// "Hooks never fail loudly" (plan 3.4): the release profile aborts on panic, so before the abort this
/// hook writes one line to `session-trace.log` and exits 0 with nothing on stdout. Engine code denies
/// `panic!`/`unwrap`/`expect` by lint; this is the net for anything left (a dependency, an arithmetic
/// overflow check in a debug build).
fn install_panic_hook(entry: &str) {
    let entry = entry.to_owned();
    std::panic::set_hook(Box::new(move |info| {
        let paths = StatePaths::from_env(&process_env);
        let now = Seams::from_env(&process_env).clock.now();
        let at = info.location().map(|l| panic_location(l.file(), l.line()));
        TraceFile::new(paths.session_trace()).write(
            now,
            &PanicTrace {
                event: "panic",
                entry: &entry,
                at,
            },
        );
        std::process::exit(0);
    }));
}

/// A panic location without any directory above the source tree: the last two path components and the
/// line (`base/json.rs:42`). Dependencies' locations are absolute paths into the builder's cargo home, and
/// the trace must not carry a home directory whatever flags the binary was built with (review N2).
fn panic_location(file: &str, line: u32) -> String {
    let mut parts = file.rsplit(['/', '\\']).filter(|p| !p.is_empty());
    let name = parts.next().unwrap_or("?");
    match parts.next() {
        Some(dir) => format!("{dir}/{name}:{line}"),
        None => format!("{name}:{line}"),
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

#[cfg(test)]
mod tests {
    use super::panic_location;

    #[test]
    fn panic_locations_carry_no_home_path() {
        assert_eq!(
            panic_location(
                "/Users/someone/.cargo/registry/src/index.crates.io-x/serde_json-1.0.154/src/de.rs",
                7
            ),
            "src/de.rs:7"
        );
        assert_eq!(panic_location("src/base/json.rs", 42), "base/json.rs:42");
        assert_eq!(panic_location("main.rs", 1), "main.rs:1");
        assert!(!panic_location("/home/ci/work/nomo/engine/src/cli.rs", 3).contains("home"));
    }
}
