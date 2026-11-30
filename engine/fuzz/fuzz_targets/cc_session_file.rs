//! Claude Code's own `~/.claude/sessions/<pid>.json` (undocumented, unversioned, written by another
//! program) and its `procStart` rendering, through the LAN state machine's gates. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::base::clock::UnixMillis;
use nomo::session::state::{CcJoin, cc_opinion, parse_cc_proc_start, parse_cc_session_file};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = parse_cc_proc_start(&text);
    if let Some(file) = parse_cc_session_file(&text) {
        let join = CcJoin {
            pid: Some(file.pid),
            session_id: &file.session_id,
            proc_started_at: file.started_at,
        };
        let now = file
            .status_updated_at
            .and_then(UnixMillis::from_js)
            .unwrap_or(UnixMillis(0));
        let _ = cc_opinion(Some(&file), &join, now);
    }
});
