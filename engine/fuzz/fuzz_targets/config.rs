//! `config.json`, completed or pending. Must never panic, whatever the file holds.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = nomo::base::config::parse_config(text);
    let _ = nomo::base::config::parse_pending_config(text);
});
