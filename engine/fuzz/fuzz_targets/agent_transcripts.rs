//! Agent-owned text the status hooks scan on every event: Claude transcripts, Codex rollouts, the session
//! index, `config.toml` (model and notify line), process command lines, transcript timestamps. Every
//! scanner and classifier over them. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::agents::codex::{ghost, plan_picker, rollout};
use nomo::agents::{claude, title};
use nomo::base::procs::{Pid, redact_command_line};
use nomo::hook::notify_wire;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let t = text.as_ref();
    let _ = claude::session_title(t);
    let _ = claude::last_assistant_model(t);
    let _ = claude::first_assistant_model(t);
    let _ = rollout::session_title(t);
    let _ = rollout::thread_name(t, "s1");
    let _ = rollout::model_from_rollout(t);
    let _ = rollout::config_model(t);
    let _ = rollout::rollout_meta_cwd(t);
    let _ = plan_picker::state_from_tail(t);
    let _ = ghost::creation_evidence(t);
    let _ = title::clean_prompt_title(t);
    let _ = title::display_title_from_user_text(t);
    let _ = title::parse_iso_ms(t);
    let _ = nomo::hook::run::transcript_start_ms(t);
    let redacted = redact_command_line(t);
    assert_eq!(redact_command_line(&redacted), redacted, "redaction is idempotent");
    for tok in redacted.split(' ') {
        // No `NAME=value` survives: the only `=` left is a kept flag's redacted value.
        assert!(!tok.contains('=') || (tok.starts_with('-') && tok.ends_with("=‹…›")), "{tok}");
    }
    let _ = claude::fork_resume_predecessor(Some(t));
    let _ = claude::headless_invocation(Some(t), &[Some(t.to_owned())], None);
    let _ = ghost::is_codex_app_server(t);
    let _ = ghost::companion_broker_evidence(Pid(2), Some(t), &[(Pid(3), Some(t.to_owned()))]);
    let line = notify_wire::parse_notify_from_toml(t);
    if let notify_wire::NotifyLine::Array(arr) = line {
        let wired = notify_wire::wire_notify_array(Some(&arr), "/h/.config/cc-status/hook-shim.sh");
        let _ = notify_wire::replace_notify_in_toml(t, &wired);
    }
    let _ = notify_wire::toml_may_need_notify_repair(t, "/h/.config/cc-status/hook-shim.sh");
});
