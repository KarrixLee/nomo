//! Rows from the agents' SQLite stores as the activity scanner reads them: Antigravity's protobuf blobs
//! (`gen_metadata`, `steps`), OpenCode's message `data` JSON, and Devin's extracted cells. Must never panic.
#![no_main]

use std::collections::{HashMap, HashSet};

use libfuzzer_sys::fuzz_target;
use nomo::activity::antigravity::{ag_model, decode, generation};
use nomo::activity::devin::row_event;
use nomo::activity::opencode::message_event;
use nomo::activity::sqlite::SqlValue;

fuzz_target!(|data: &[u8]| {
    let _ = decode(data);
    let steps: HashMap<u64, f64> = HashMap::from([(0, 1.0), (2f64.to_bits(), 5.0)]);
    let blob = SqlValue::Blob(data.to_vec());
    let _ = generation("u", &SqlValue::Integer(1), &blob, &steps, Some(3.0));
    let text = String::from_utf8_lossy(data).into_owned();
    let _ = ag_model(Some(&text), 1318.0);
    let cell = SqlValue::Text(text.clone());
    for ty in [None, Some(&SqlValue::Text("assistant".into())), Some(&SqlValue::Text("user".into()))] {
        let _ = message_event(&cell, &cell, &cell, ty, &cell, &SqlValue::Null);
    }
    // Devin's 15 cells, each from a slice of the input.
    let parts: Vec<SqlValue> = text
        .split('\u{1}')
        .chain(std::iter::repeat(""))
        .take(15)
        .enumerate()
        .map(|(i, p)| match i % 3 {
            0 => SqlValue::Text(p.to_owned()),
            1 => p.parse::<i64>().map_or(SqlValue::Null, SqlValue::Integer),
            _ => p.parse::<f64>().map_or(SqlValue::Text(p.to_owned()), SqlValue::Real),
        })
        .collect();
    let _ = row_event(&parts, &mut HashSet::new());
});
