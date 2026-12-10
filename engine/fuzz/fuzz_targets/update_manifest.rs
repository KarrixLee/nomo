//! Nomo Desktop's self-update file (NOM-368), fetched from nomo.gg or GitHub: the envelope check must never
//! panic on any bytes, and neither may the JSON parse behind it (reached here directly: random bytes never
//! carry a valid signature).
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::desktop::update_manifest::{DEV_TEST_KEY, open, parse_verified_json};

fuzz_target!(|data: &[u8]| {
    let _ = open(data, &[DEV_TEST_KEY]);
    let _ = parse_verified_json(data, "fuzz");
});
