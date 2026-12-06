//! Hook stdin from an agent: the bounded reader, the JSON.parse repairs, the typed parse, the planner
//! and the tool detail. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::hook::HookInput;
use nomo::hook::plan::{detail_for_hook, has_running_background_agent, is_permission_notification, plan_op};

fuzz_target!(|data: &[u8]| {
    let Some(text) = nomo::hook::read_stdin_event(data) else { return };
    let mut scratch = None;
    let Some(input) = HookInput::parse(&text, &mut scratch) else { return };
    let _ = input.session();
    let _ = plan_op(&input, false);
    let _ = plan_op(&input, true);
    let _ = is_permission_notification(&input);
    let _ = has_running_background_agent(&input);
    let _ = detail_for_hook(input.event(), input.tool_name.get(), input.tool_input);
});
