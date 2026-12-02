//! `command-nonces.json`, the phone-command replay set (plan D85): any bytes in the state folder parse
//! without panicking, and a parse never yields more than the bound or an expired entry.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::base::clock::UnixMillis;
use nomo::helper::command_nonces::{COMMAND_NONCES_MAX, parse_live};

fuzz_target!(|data: &[u8]| {
    let now = UnixMillis(1_800_000_000_000);
    if let Some(live) = parse_live(&String::from_utf8_lossy(data), now) {
        assert!(live.len() <= COMMAND_NONCES_MAX);
        assert!(live.values().all(|until| *until >= now.0));
    }
});
