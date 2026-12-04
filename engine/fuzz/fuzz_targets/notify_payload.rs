//! The Codex notify payload (the last argument of `codex-notify`): any program that can run Codex's notify
//! reaches it. Parse, synthesise the Stop input, read the fallback title, plan and compose the frame.
//! Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::agents::Agent;
use nomo::base::clock::UnixMillis;
use nomo::hook::notify::NotifyPayload;
use nomo::hook::plan::{HookEvent, compose_frame};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut scratch = None;
    let Some(payload) = NotifyPayload::parse(&text, &mut scratch) else { return };
    let title = payload.fallback_title();
    let Some(input) = payload.stop_input() else { return };
    let _ = input.session();
    let _ = compose_frame(&HookEvent {
        input: &input,
        agent: Agent::Codex,
        machine: "m",
        title: title.as_deref(),
        now: UnixMillis(1_700_000_000_000),
        sent_done: false,
        started_at: None,
        turn_started_at: None,
        pin: None,
        model: None,
        plan_override: None,
        attention_override: None,
        proposed_plan: None,
        dbg_override: None,
        detail_override: None,
        extra: None,
    });
});
