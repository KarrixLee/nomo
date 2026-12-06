//! Phone commands: the relay's reply body (`extract_commands`) and a decrypted command plaintext
//! (`parse_command_payload`) are parsed without panicking, and the per-response cap always holds.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::helper::commands::{COMMANDS_PER_RESPONSE_MAX, extract_commands, parse_command_payload};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    assert!(extract_commands(&text).len() <= COMMANDS_PER_RESPONSE_MAX);
    let _ = parse_command_payload(&text);
});
