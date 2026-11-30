//! The Codex policy inputs: `requirements.toml` (the prompt-user rule scan) and a rollout's lines (session
//! meta and turn context) are parsed from any bytes without panicking.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::hold::codex_policy::{prompt_user_rule_matches_text, rollout_session_id, turn_policy_from_rollout};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (command, file) = text.split_once('\u{0}').unwrap_or(("git push origin", &text));
    let _ = prompt_user_rule_matches_text(command, file);
    let _ = rollout_session_id(&text);
    let _ = turn_policy_from_rollout(&text, "t1");
});
