//! App-server JSON-RPC, hostile: arbitrary text through the message classification, the
//! `requestUserInput` params validation (and the question shape and answer mapping built on it), and the
//! thread status parser. Nothing may panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::codex_bridge::client::{Incoming, classify, parse_thread_status, parse_user_input_params};
use nomo::codex_bridge::shape::renderable_codex_user_input;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return };
    match classify(&value) {
        Incoming::UserInput { params, .. } => {
            if let Some(parsed) = parse_user_input_params(params) {
                if let Ok(questions) = serde_json::to_value(&parsed.questions) {
                    let _ = renderable_codex_user_input(&questions);
                }
            }
        }
        Incoming::Response { outcome: Ok(result), .. } => {
            let _ = parse_thread_status(result);
            if let Some(status) = result.get("thread").and_then(|t| t.get("status")) {
                let _ = parse_thread_status(status);
            }
        }
        _ => {}
    }
    let _ = parse_thread_status(&value);
    let _ = parse_user_input_params(&value);
    let _ = renderable_codex_user_input(&value);
});
