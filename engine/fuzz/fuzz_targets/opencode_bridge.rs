//! A line on the OpenCode bridge's stdin (plan 3.9): the plugin runs in another process, so every request
//! type is parsed as hostile — hello (with its protocol version), send (frame + 2.x extra keys), hold (request id, card extras),
//! cancel, resolve, receipt, take and trace — the line reader that splits stdin under its 1 MiB cap, and
//! the id read from the head of an over-long line (NOM-259). Half
//! the inputs are wrapped as each request type's JSON so the typed validation behind the tag is reached.
//! Must never panic.
#![no_main]

use std::io::BufReader;

use libfuzzer_sys::fuzz_target;
use nomo::opencode_bridge::{LINE_MAX, overlong_id, parse, read_capped_line};

const TYPES: [&str; 8] = ["hello", "send", "hold", "cancel", "resolve", "receipt", "take", "trace"];

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse(&text);
    let _ = overlong_id(data);
    // The raw bytes as a field set of every request type (an object body, or a JSON value spliced in).
    if let Some((&first, rest)) = data.split_first() {
        let kind = TYPES[usize::from(first) % TYPES.len()];
        let body = String::from_utf8_lossy(rest);
        let _ = parse(&format!(r#"{{"type":"{kind}","id":1,{body}}}"#));
        let _ = parse(&format!(
            r#"{{"type":"{kind}","id":1,"proto":1,"pid":2,"ppid":1,"requestId":"0f8fad5b-d9cb-469f-a165-70867728950e","input":"{{}}","sessionId":"ses_1","mid":"abcd1234","state":"d","frame":{body},"extra":{body},"cardExtra":{body},"event":{body}}}"#
        ));
    }
    // The stdin splitter: small caps make every boundary reachable.
    for cap in [0, 1, 7, LINE_MAX] {
        let mut reader = BufReader::with_capacity(3, data);
        let mut line = Vec::new();
        for _ in 0..data.len() + 2 {
            match read_capped_line(&mut reader, &mut line, cap) {
                Ok(nomo::opencode_bridge::LineRead::Eof) | Err(_) => break,
                Ok(_) => assert!(line.len() <= cap),
            }
        }
    }
});
