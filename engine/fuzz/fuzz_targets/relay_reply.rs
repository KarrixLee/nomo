//! A relay reply: any status with any body is classified without panicking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::wire::relay::{Response, classify};

fuzz_target!(|data: &[u8]| {
    let Some((status, body)) = data.split_first_chunk::<2>() else { return };
    let response = Response { status: u16::from_be_bytes(*status), body: body.to_vec() };
    let _ = classify(&response);
});
