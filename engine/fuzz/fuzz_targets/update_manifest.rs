//! Nomo Desktop's self-update file (NOM-368), fetched from nomo.gg or GitHub: the envelope check must never
//! panic on any bytes, and neither may the JSON parse behind it. Random bytes never carry a valid signature, so
//! the parse is reached through `parse_verified_json`, which exists only under `cargo fuzz` (`--cfg fuzzing`).
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::desktop::update_manifest::{DEV_TEST_KEY, Platform, open};

fuzz_target!(|data: &[u8]| {
    let _ = open(data, &[DEV_TEST_KEY], Platform::Windows);
    let _ = open(data, &[DEV_TEST_KEY], Platform::Macos);
    #[cfg(fuzzing)]
    let _ = nomo::desktop::update_manifest::parse_verified_json(data);
});
