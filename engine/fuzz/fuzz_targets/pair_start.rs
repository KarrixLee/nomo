//! The relay's `/pair/start` reply `pair` reads its code channel from: any body parses without panicking,
//! and a channel it accepts always prints as a JavaScript integer of at least one.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::commands::pair::{code_string, start_channel};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Some(channel) = start_channel(&text) {
        assert!(channel >= 1.0 && channel.fract() == 0.0);
        let code = code_string(channel, &["abandon"]);
        assert!(code.ends_with("-abandon"));
    }
});
