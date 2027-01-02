//! Lines the agents write that the activity scanner reads: Claude Code transcripts, Muse Code logs, Codex rollouts
//! (plain and `.jsonl.zst`, so the zstd decoder sees hostile frames too), and a fork's parent keys. A
//! stranger can put anything in a transcript (a pasted prompt, a hand-made file). Must never panic.
#![no_main]

use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;
use nomo::activity::claude::parse_claude_line;
use nomo::activity::codex::{CodexFileState, parse_codex_line};
use nomo::activity::muse::{Log, parse_muse_line};
use nomo::activity::scan::{LineBuffers, ZstdDecoder, for_each_line, zstd_reader};

fuzz_target!(|data: &[u8]| {
    let parent: HashSet<String> = ["100|80|0|20".to_owned()].into();
    let mut st = CodexFileState::new("11111111-1111-4111-8111-111111111111");
    let mut feed = |line: &str| {
        let _ = parse_claude_line(line);
        let _ = parse_muse_line(line, Log { session: "s", subagent: false }, &mut true);
        let keys = |_: &str| Some(&parent);
        let _ = parse_codex_line(line, &mut st, &keys);
    };
    let mut bufs = LineBuffers::default();
    let _ = for_each_line(data, false, &mut bufs, &mut feed);
    let mut dec = ZstdDecoder::new();
    let _ = for_each_line(zstd_reader(data, &mut dec), true, &mut bufs, &mut |line| {
        let _ = parse_claude_line(line);
    });
});
