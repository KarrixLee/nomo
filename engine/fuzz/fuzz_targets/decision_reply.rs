//! The relay's decision replies an approval hold reads: a poll's 2xx body, a decision POST's body, and the
//! phone's sealed answer once opened (any bytes, under the pairing key), never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::hold::poll::{parse_poll_reply, parse_post_reply};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_poll_reply(&text);
    let _ = parse_post_reply(&text);
    let mut scratch = None;
    let _ = nomo::hold::emit::parse_phone_answer(&text, &mut scratch);
});
