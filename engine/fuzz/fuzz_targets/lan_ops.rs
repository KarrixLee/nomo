//! Every LAN op's payload parser (command, answer, answer-poll, frames, state, read) and the envelope parser
//! on arbitrary JSON text. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::lan::ops::check_payload;
use nomo::lan::wire::{
    LanOp, parse_answer, parse_command, parse_envelope, parse_frames_request, parse_read_request,
    parse_request_id,
};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut scratch = None;
    let _ = parse_envelope(&text, &mut scratch);
    let Ok(raw) = serde_json::value::RawValue::from_string(text.into_owned()) else { return };
    let _ = parse_command(&raw);
    let _ = parse_answer(&raw);
    let _ = parse_request_id(&raw);
    let _ = parse_frames_request(&raw);
    let _ = parse_read_request(&raw);
    for op in [
        LanOp::Ping, LanOp::Command, LanOp::Answer, LanOp::AnswerPoll, LanOp::Frames, LanOp::State,
        LanOp::Read, LanOp::Unknown,
    ] {
        let _ = check_payload(op, &raw);
    }
});
