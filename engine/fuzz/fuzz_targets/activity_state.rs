//! The activity scanner's own state files, `activity-days.json` and `activity-cursor.json` (a corrupted
//! or hand-edited file, or one planted in the state folder). Parsing must never panic, and what is written
//! back must read back as the same state.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::activity::scan::{parse_cursor, serialize_cursor};
use nomo::activity::state::{State, Zone};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let Some(zone) = Zone::named("UTC") else { return };
    let state = State::parse(&text, zone.clone());
    let once = state.serialize();
    assert_eq!(State::parse(&once, zone).serialize(), once, "state round trip");
    let _ = state.build_payload(1.0, Some("m"));
    let cursor = serialize_cursor(&parse_cursor(&text));
    assert_eq!(serialize_cursor(&parse_cursor(&cursor)), cursor, "cursor round trip");
});
