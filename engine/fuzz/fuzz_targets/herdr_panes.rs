//! `herdr pane list` stdout (another program's JSON) through the pane parser and the correlation, plus
//! the tty text `ps` reports. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::focus::{FocusContext, correlate_herdr_pane, parse_herdr_panes, tty_device_path};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = tty_device_path(Some(&text));
    if let Some(panes) = parse_herdr_panes(&text) {
        for agent in ["claude", "codex", "opencode"] {
            let ctx = FocusContext {
                agent: agent.to_owned(),
                session_id: "abbf78fa-47d0-4bb4-bb97-e98981e20c60".to_owned(),
                title: Some("Fix the LAN feed…".to_owned()),
                origin_cwd: Some("/w".to_owned()),
            };
            let _ = correlate_herdr_pane(&ctx, &panes);
        }
    }
});
