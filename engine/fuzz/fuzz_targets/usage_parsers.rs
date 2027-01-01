//! The usage collector's parsers (NOM-307/308): `agy usage --json` and `agy --version` output and
//! Muse Code's `muse usage --json` (a local program's, but read as hostile input), and `usage-state.json` (a corrupted, hand-edited or planted
//! state file). Parsing must never panic, its caps must hold, and the state file must read back as written.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::usage::antigravity::{BUCKETS_MAX, GROUPS_MAX, parse_usage};
use nomo::usage::tool::parse_version;
use nomo::usage::{STR_MAX, UsageState, muse};

fuzz_target!(|data: &[u8]| {
    if let Ok(groups) = parse_usage(data) {
        assert!(groups.len() <= GROUPS_MAX);
        assert!(groups.iter().map(|g| g.buckets.len()).sum::<usize>() <= BUCKETS_MAX);
        for b in groups.iter().flat_map(|g| &g.buckets) {
            assert!(b.id.chars().count() <= STR_MAX);
            assert!(b.left.is_none_or(|f| (0.0..=1.0).contains(&f)));
        }
    }
    for b in muse::parse_usage(data).iter().flat_map(|r| &r.groups).flat_map(|g| &g.buckets) {
        assert!(b.left.is_some_and(|f| (0.0..=1.0).contains(&f)));
    }
    let text = String::from_utf8_lossy(data);
    let _ = parse_version(&text);
    let state = UsageState::parse(&text);
    let Ok(once) = serde_json::to_string(&state) else { return };
    assert_eq!(UsageState::parse(&once), state, "state round trip");
});
