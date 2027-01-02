//! Cursor, Devin, Muse Code and Antigravity hook stdin: the typed parses, every classifier and planner over a few
//! record states, the Claude-shaped approval stdin, the permission-rule gate, the retry key and the
//! answer lines. Must never panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::agents::antigravity::{approval as agy_approval, hook as agy};
use nomo::agents::cursor;
use nomo::agents::devin::{approval as devin_approval, hook as devin};
use nomo::agents::muse::{
    ask as muse_ask, card as muse_card, hook as muse, msp, question as muse_question,
};
use nomo::base::clock::UnixMillis;
use nomo::session::record::Record;

const RECORDS: [&str; 4] = [
    r#"{"op":"update","lastEvent":"working","turnId":"g1","ts":1795960972221,"turnStartedAt":1795960000}"#,
    r#"{"op":"done","lastEvent":"done","turnId":"g1","stoppedGeneration":"","donePending":true}"#,
    r#"{"op":"update","lastEvent":"needsAttention","ts":"x","turnStartedAt":1e400}"#,
    r#"{"lastEvent":"done"}"#,
];

fuzz_target!(|data: &[u8]| {
    let Some(text) = nomo::hook::read_stdin_event(data) else { return };
    let now = UnixMillis(1_795_960_992_221);
    let records: Vec<Record> = RECORDS.iter().filter_map(|r| Record::parse(r)).collect();

    let mut scratch = None;
    if let Some(input) = cursor::CursorInput::parse(&text, &mut scratch) {
        let _ = cursor::session_ids(&input);
        let _ = cursor::model(&input);
        let _ = input.cwd();
        if let Some(kind) = cursor::event_kind(&input) {
            let _ = cursor::plan(kind, &input, None, now);
            for r in &records {
                let _ = cursor::plan(kind, &input, Some(r), now);
            }
        }
    }

    let mut scratch = None;
    if let Some(input) = devin::DevinInput::parse(&text, &mut scratch) {
        let _ = input.session();
        if let Some(kind) = devin::event_kind(&input) {
            let _ = devin::plan(kind, &input, None, now);
            for r in &records {
                let _ = devin::plan(kind, &input, Some(r), now);
            }
        }
        if let Some(stdin) = devin_approval::permission_stdin(&input, Some("/w")) {
            let _ = stdin.to_json();
            let _ = devin_approval::is_own_exec(&stdin, "/r/plugin");
            let _ = devin_approval::request_touches_lifecycle(&stdin);
            let _ = devin_approval::grant_text(stdin.tool_name, &stdin.tool_input);
            let grant = devin_approval::grant_for(stdin.tool_name, &stdin.tool_input);
            let _ = serde_json::to_string(&grant);
        }
        let _ = devin_approval::decision(Some(&text), true);
        let _ = devin_approval::decision(Some(&text), false);
        let _ = devin_approval::grants_always(Some(&text));
    }

    let mut scratch = None;
    if let Some(input) = muse::MuseInput::parse(&text, &mut scratch) {
        let _ = input.session();
        if let Some(kind) = muse::event_kind(&input) {
            let _ = muse::plan(kind, &input, None, now);
            for r in &records {
                let _ = muse::plan(kind, &input, Some(r), now);
            }
        }
    }
    // What a Muse session says it is waiting for, and the phone's answer to it.
    if let Ok(approval) = serde_json::from_str::<msp::Approval>(&text)
        && let Some(offered) = muse_card::choices(&approval)
    {
        let _ = muse_card::approval_card(&approval, &offered, "/w");
    }
    if let Ok(asked) = serde_json::from_str::<msp::UserInput>(&text) {
        let _ = muse_question::question_card(&asked);
    }
    let _ = muse_ask::said(&text);

    let mut scratch = None;
    if let Some(input) = agy::AgyInput::parse(&text, &mut scratch) {
        let _ = input.session();
        let _ = input.cwd();
        let _ = input.model();
        for arg in [None, Some("PreInvocation"), Some("Stop")] {
            if let Some(kind) = agy::event_kind(arg, &input) {
                let _ = agy::plan(kind, None, now);
                for r in &records {
                    let _ = agy::plan(kind, Some(r), now);
                }
            }
        }
        let call = agy_approval::ToolCall::of(&input);
        let rules = agy_approval::Rules {
            allow: vec!["command(npm test)".into(), "write_file(src)".into()],
            ask: vec!["command(regex:git(?=.*push))".into()],
            deny: vec!["command(rm)".into(), "write_file(/etc)".into()],
        };
        if let Some(req) = agy_approval::approval_request(&input, &call, &rules, &["/r/plugin", "/h/.config/cc-status"]) {
            let _ = serde_json::to_string(&req.stdin());
            if let Some(c) = req.command() {
                let _ = agy_approval::is_nomo_skill_command(c, "/r/plugin");
            }
        }
        let _ = agy_approval::retry_key(&input, &call);
        let _ = agy_approval::decision(Some(&text));
    }
    let _ = agy::file_url_path(&text);
    let _ = agy::inject_line([text.as_str(), "x"]);
});
