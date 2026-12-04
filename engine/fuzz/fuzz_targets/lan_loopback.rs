//! A LAN loopback reply and `lan.json`: any local process can bind a port and write `lan.json`, so both are
//! stranger-reachable. Any status and body is judged without panicking, and only a reply sealed under the
//! LAN key and echoing our nonce can ever be an answer.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::crypto::SymmetricKey;
use nomo::hold::loopback::{ReplyVerdict, parse_lan_state, read_answer_poll_reply};

fuzz_target!(|data: &[u8]| {
    let _ = parse_lan_state(&String::from_utf8_lossy(data));
    let Some((status, body)) = data.split_first_chunk::<2>() else { return };
    let Ok(key) = SymmetricKey::from_slice(&[7; 32]) else { return };
    let verdict = read_answer_poll_reply(&key, u16::from_be_bytes(*status), body, "fuzz-nonce");
    // Unsealed input can never pass the GCM tag: an answer from random bytes would be a forgery.
    assert!(!matches!(verdict, ReplyVerdict::Answered(_)));
});
