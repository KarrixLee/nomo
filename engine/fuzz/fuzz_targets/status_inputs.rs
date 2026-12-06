//! The files `status-cmd` reads that a stranger (or a corrupt write) could plant: the session trace's LAN
//! lines, Codex's `hooks.json` and `config.toml`. Any text parses and renders without panicking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::commands::status::read_planted_text;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = read_planted_text(&text, 1_700_000_000_000.0);
});
