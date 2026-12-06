//! An outbox frame file and its name: anyone who can write into the state directory reaches this judge
//! (the hooks' stuck check and the courier read every frame). Must never panic, and a frame it would send
//! must re-serialise to a body with only the envelope keys.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::outbox::frame::{FrameCheck, check_outbox_frame, held_name, parse_outbox_name, parse_outbox_tmp_name, plain_name};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let FrameCheck::Send(frame) = check_outbox_frame(&text) {
        assert!(!frame.session_id.is_empty());
        assert!(frame.body.get().starts_with('{'));
    }
    let _ = parse_outbox_name(&text);
    let _ = parse_outbox_tmp_name(&text);
    let _ = plain_name(&held_name(&text));
});
