//! A LAN request body from anyone on the network, through the WHOLE authentication path under a fixed test
//! `K_lan`: the outer `{"p"}`, the GCM open, the envelope, freshness and the op's payload parser. Half the
//! inputs are first SEALED under the key, so arbitrary inner JSON reaches the envelope and payload parsers
//! too. Must never panic, and unsealed bytes must never authenticate.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::base::clock::UnixMillis;
use nomo::crypto::{SymmetricKey, blob};
use nomo::lan::listener::{open_inner, read_outer};
use nomo::lan::ops::check_payload;
use nomo::lan::wire::{envelope_is_fresh, parse_envelope};

fn walk(key: &SymmetricKey, body: &str, must_fail_open: bool) {
    let Ok(p) = read_outer(body) else { return };
    let Ok(plain) = open_inner(key, &p) else { return };
    assert!(!must_fail_open, "unsealed bytes authenticated");
    let mut scratch = None;
    let Ok(envelope) = parse_envelope(&plain, &mut scratch) else { return };
    let _ = envelope_is_fresh(envelope.op, envelope.ts, UnixMillis(1_800_000_000_000));
    let _ = check_payload(envelope.op, envelope.payload);
}

fuzz_target!(|data: &[u8]| {
    let Ok(key) = SymmetricKey::from_slice(&[7; 32]) else { return };
    let Some((mode, rest)) = data.split_first() else { return };
    let text = String::from_utf8_lossy(rest);
    if mode & 1 == 0 {
        walk(&key, &text, true);
    } else {
        let Ok(sealed) = blob::seal(&key, text.as_bytes()) else { return };
        walk(&key, &format!(r#"{{"p":"{sealed}"}}"#), false);
    }
});
