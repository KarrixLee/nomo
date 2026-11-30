//! The relay's `/pair/status` reply the helper's pairing self-heal reads: any body parses without panicking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::helper::pairing_heal::read_status_reply;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut scratch = None;
    let _ = read_status_reply(&text, &mut scratch);
});
