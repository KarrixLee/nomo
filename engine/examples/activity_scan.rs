//! Development driver (never shipped): one activity scan of the real agent data on this computer into a
//! given state dir, with no upload. The other half of `tools/activity-scan-ts.ts` for the plan 6.5 step 5
//! differential, and the process whose peak footprint plan section 7 measures.
//!
//! `cargo run --release --example activity_scan -- <state dir> <now ms> [--wait]`
//!
//! Reads `<state dir>/activity-days.json` and `activity-cursor.json` when present (a seeded run), scans
//! every agent root the environment names (`HOME`, `CODEX_HOME`, `XDG_DATA_HOME`, `CLAUDE_CONFIG_DIR`),
//! freezes, and writes both files back. `--wait` keeps the process alive after the save until stdin
//! closes, so `footprint -p <pid>` can read its `phys_footprint_peak`.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::time::Instant;

use nomo::activity::Roots;
use nomo::activity::scan::{Cursor, parse_cursor, scan_all, serialize_cursor};
use nomo::activity::state::{State, Zone};
use nomo::base::fsx::{MODE_OWNER_ONLY, atomic_write};
use nomo::base::paths::process_env;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(dir), Some(now)) = (
        args.first(),
        args.get(1).and_then(|n| n.parse::<f64>().ok()),
    ) else {
        let _ = writeln!(
            std::io::stderr(),
            "usage: activity_scan <state dir> <now ms> [--wait]"
        );
        std::process::exit(2);
    };
    let dir = PathBuf::from(dir);
    let days = dir.join("activity-days.json");
    let cursor_path = dir.join("activity-cursor.json");
    let started = Instant::now();
    let mut state = State::parse(
        &std::fs::read_to_string(&days).unwrap_or_default(),
        Zone::system(),
    );
    let mut cursor: Cursor =
        std::fs::read_to_string(&cursor_path).map_or_else(|_| Cursor::new(), |t| parse_cursor(&t));
    let save = |s: &State, c: &Cursor| {
        let a = atomic_write(&days, s.serialize().as_bytes(), Some(MODE_OWNER_ONLY));
        let b = atomic_write(
            &cursor_path,
            serialize_cursor(c).as_bytes(),
            Some(MODE_OWNER_ONLY),
        );
        a.and(b)
    };
    let mut checkpoint = |s: &State, c: &Cursor| {
        let _ = save(s, c);
    };
    scan_all(
        &mut state,
        &mut cursor,
        &Roots::from_env(&process_env),
        now,
        &std::sync::atomic::AtomicBool::new(false),
        &mut checkpoint,
    );
    state.freeze(now);
    let saved = save(&state, &cursor);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "rust scan: {} rows, {} cursor entries, {} ms, saved: {}",
        state.len(),
        cursor.len(),
        started.elapsed().as_millis(),
        saved.is_ok()
    );
    let _ = writeln!(
        out,
        "upload: {} chars before sealing",
        state.build_payload(now, None).text.len()
    );
    if args.iter().any(|a| a == "--wait") {
        let _ = writeln!(out, "done {}", std::process::id());
        let _ = out.flush();
        drop(out);
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    }
}
