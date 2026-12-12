//! "Has the user answered this at the Mac?" (`permission.ts` `localAnswerProbe`), polled alongside the
//! worker each round, never instead of it.
//!
//! Claude Code renders its own picker for `AskUserQuestion` and `ExitPlanMode` while this hook polls, and
//! moves the turn on without signalling the hook when the user answers there (field trace 2026-08-25: an
//! orphaned hold kept an actionable phone card for 3 m 40 s). When the probe fires, the hold prints
//! nothing, settles the row as working and withdraws the card (`/v1/cc/decision/resolve`): the terminal
//! answer must resolve the hold.
//!
//! THE FAIL-SAFE DIRECTION IS DELIBERATE: the probe stays false until the transcript has been SEEN with the
//! pending tool use at least once (a late or truncated transcript never releases), and an unreadable
//! transcript is never evidence of an answer. A missed local answer costs what it cost before (the
//! worker's expiry); a false positive would steal a live card mid-question.

use std::path::PathBuf;

use crate::agents::Agent;
use crate::agents::claude::{tail_has_tool_result, tail_pending_approval, tail_pending_tool_use};
use crate::base::fsx;
use crate::base::json::JsonObject;

/// Transcript tail read per round: the answer is at the END of the file by construction.
pub const LOCAL_ANSWER_TAIL_BYTES: usize = 64_000;

/// The local-answer watch for one hold.
#[derive(Debug)]
pub struct LocalAnswerProbe {
    /// `None` = disabled (not Claude, not a racing tool, or no transcript).
    transcript: Option<PathBuf>,
    saw_pending: bool,
}

impl LocalAnswerProbe {
    pub fn new(agent: Agent, tool_name: &str, transcript_path: &str) -> Self {
        let racing = is_racing_tool(tool_name);
        Self {
            transcript: (agent == Agent::Claude && racing && !transcript_path.is_empty())
                .then(|| PathBuf::from(transcript_path)),
            saw_pending: false,
        }
    }

    /// One round: true once the pending tool use, seen before, is gone.
    pub fn answered_at_the_mac(&mut self) -> bool {
        let Some(path) = &self.transcript else {
            return false;
        };
        let Ok(tail) = fsx::read_suffix(path, LOCAL_ANSWER_TAIL_BYTES) else {
            return false; // a transcript we cannot read is not evidence of an answer
        };
        if tail_pending_approval(&tail) {
            self.saw_pending = true;
            return false;
        }
        self.saw_pending
    }
}

/// The two tools whose picker Claude Code renders itself: [`LocalAnswerProbe`] watches them.
fn is_racing_tool(tool_name: &str) -> bool {
    matches!(tool_name, "AskUserQuestion" | "ExitPlanMode")
}

/// The terminal-answer watch for every OTHER Claude tool: its own `tool_result` in the transcript.
///
/// WHY (Windows device pass, 2026-12-12): on macOS Claude Code ends a waiting `PermissionRequest` hook with
/// SIGTERM when the user answers in the terminal, and the hold withdraws its card at once. On Windows it does
/// not end it at all: a `PowerShell` hold answered Yes in the terminal kept polling for 60 s (17 rounds) and
/// left only on the worker's `superseded` at turn end, while the phone kept a live Deny. No signal, no stdin
/// and no parent change reaches the hook there, so the one evidence left is the transcript: Claude Code
/// writes the call's `tool_result` once the tool ran (Yes) or was refused (No).
///
/// THE SAME FAIL-SAFE DIRECTION as [`LocalAnswerProbe`]: the probe first has to SEE this prompt's own call
/// waiting (same name, same input, no result, and the only such call: [`tail_pending_tool_use`]), and only
/// that call's result releases it. A call it cannot find or tell apart (a subagent's, whose rows live in
/// another file; one cut by the tail; an input Claude Code rewrote for the hook; identical calls waiting in
/// parallel) leaves it silent forever, which is what every hold did before.
///
/// THE RESULT IS READ FROM WHERE THE FILE ENDED AT ARMING, not from a fixed tail: a result row can be far larger
/// than 64 KB (an image: ~7% of result rows), and a tail would cut its start, the id with it. Everything
/// written after arming is read, up to [`RESULT_WINDOW_BYTES`]; past that the probe stays silent.
#[derive(Debug)]
pub struct ToolResultProbe<'t> {
    /// `None` = disabled (not Claude, a racing tool, or no transcript).
    transcript: Option<PathBuf>,
    tool_name: &'t str,
    tool_input: &'t JsonObject,
    /// The waiting call, once seen.
    armed: Option<Armed>,
}

/// The waiting call's id and the transcript's length when it was seen waiting: its result starts after that.
#[derive(Debug)]
struct Armed {
    id: String,
    from: u64,
}

/// The most transcript read after arming. A result is written right after its call ends, so a window that
/// overflowed means the session moved on with rows this probe cannot afford to scan: silent.
pub const RESULT_WINDOW_BYTES: usize = 1 << 20;

impl<'t> ToolResultProbe<'t> {
    pub fn new(
        agent: Agent,
        tool_name: &'t str,
        tool_input: &'t JsonObject,
        transcript_path: &str,
    ) -> Self {
        let watched =
            agent == Agent::Claude && !is_racing_tool(tool_name) && !transcript_path.is_empty();
        Self {
            transcript: watched.then(|| PathBuf::from(transcript_path)),
            tool_name,
            tool_input,
            armed: None,
        }
    }

    /// Has this prompt's own call been seen waiting (the watch is armed)?
    pub fn armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Look for this prompt's call waiting, until it is found. Called once before the card goes up too: a
    /// quick Yes in the terminal can run the tool before the first poll round, and a call first seen WITH its
    /// result is never taken as this prompt's (it may be an earlier identical one).
    pub fn arm(&mut self) {
        let Some(path) = &self.transcript else {
            return;
        };
        if self.armed.is_some() {
            return;
        }
        // The length BEFORE the tail is read: a row appended in between is then read again later, never missed.
        let Ok(from) = std::fs::metadata(path).map(|m| m.len()) else {
            return;
        };
        let Ok(tail) = fsx::read_suffix(path, LOCAL_ANSWER_TAIL_BYTES) else {
            return;
        };
        self.armed = tail_pending_tool_use(&tail, self.tool_name, self.tool_input)
            .map(|id| Armed { id, from });
    }

    /// One round: true once the call seen waiting has its result (an unarmed probe tries to arm instead).
    pub fn answered_at_the_terminal(&mut self) -> bool {
        if self.armed.is_none() {
            self.arm();
            return false;
        }
        self.result_written()
    }

    /// Is the armed call's result in what was written since arming? A transcript we cannot read, or one that
    /// grew past the window, is not evidence of an answer.
    fn result_written(&self) -> bool {
        let (Some(path), Some(armed)) = (&self.transcript, &self.armed) else {
            return false;
        };
        matches!(
            fsx::read_from(path, armed.from, RESULT_WINDOW_BYTES),
            Ok(Some(since)) if tail_has_tool_result(&since, &armed.id)
        )
    }

    /// Resolves once the armed call's result has landed, checked every [`TOOL_RESULT_TICK`] between poll
    /// rounds so the card leaves within ~0.5 s of the tool's end, not a whole ~3.4 s round. COST per tick: one
    /// `stat` of the transcript; what was written since arming (usually a few KB while a prompt waits, at most
    /// [`RESULT_WINDOW_BYTES`]) is read on a round's first tick and then only when the size or mtime moved, and
    /// only lines naming this call's id are parsed. Never resolves while unarmed or disabled: the round's own
    /// check arms it.
    pub async fn result_landed(&self) {
        let (Some(path), true) = (&self.transcript, self.armed()) else {
            return std::future::pending().await;
        };
        let stamp = || {
            std::fs::metadata(path)
                .ok()
                .map(|m| (m.len(), m.modified().ok()))
        };
        // The first tick always reads: a result landing between the round's own check and here moved nothing
        // a stamp taken now could see.
        let mut seen = None;
        loop {
            tokio::time::sleep(TOOL_RESULT_TICK).await;
            let now = stamp();
            if now.is_some() && now == seen {
                continue;
            }
            seen = now;
            if self.result_written() {
                return;
            }
        }
    }
}

/// How often [`ToolResultProbe::result_landed`] looks at the transcript between poll rounds.
pub const TOOL_RESULT_TICK: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    #[test]
    fn latches_on_pending_then_fires_when_gone() {
        let dir = TestDir::new("local-answer");
        let t = dir.path().join("t.jsonl");
        let ask = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"AskUserQuestion"}]}}"#;
        let answer =
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        let path = t.to_string_lossy().into_owned();

        // Already answered when the hold began: never fires.
        std::fs::write(&t, format!("{ask}\n{answer}\n")).unwrap();
        let mut probe = LocalAnswerProbe::new(Agent::Claude, "AskUserQuestion", &path);
        assert!(!probe.answered_at_the_mac());

        std::fs::write(&t, format!("{ask}\n")).unwrap();
        let mut probe = LocalAnswerProbe::new(Agent::Claude, "AskUserQuestion", &path);
        assert!(!probe.answered_at_the_mac());
        std::fs::write(&t, format!("{ask}\n{answer}\n")).unwrap();
        assert!(probe.answered_at_the_mac());

        // Disabled for other tools and agents (the classifier only knows the two racing tools).
        assert!(!LocalAnswerProbe::new(Agent::Claude, "Bash", &path).answered_at_the_mac());
        assert!(
            !LocalAnswerProbe::new(Agent::Codex, "AskUserQuestion", &path).answered_at_the_mac()
        );
        std::fs::remove_file(&t).unwrap();
        assert!(
            !probe.answered_at_the_mac(),
            "an unreadable transcript never releases"
        );
    }

    /// The Windows terminal answer (device pass 2026-12-12): a `PowerShell` prompt answered in the terminal
    /// releases once its call's result lands, never before its call was seen waiting, and never for a racing
    /// tool, another agent or no transcript. Runs on the engine-windows CI job like every unit test.
    #[test]
    fn a_tool_result_releases_a_call_seen_waiting() {
        let dir = TestDir::new("tool-result");
        let t = dir.path().join("t.jsonl");
        let path = t.to_string_lossy().into_owned();
        let input =
            crate::base::json::parse_object(r#"{"command":"Set-Content test.txt hello"}"#).unwrap();
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_9","name":"PowerShell","input":{"command":"Set-Content test.txt hello"}}]}}"#;
        let done = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":""}]}}"#;

        // Already answered when the hold began: never armed, never fires.
        std::fs::write(&t, format!("{call}\n{done}\n")).unwrap();
        let mut probe = ToolResultProbe::new(Agent::Claude, "PowerShell", &input, &path);
        assert!(!probe.answered_at_the_terminal());
        assert!(!probe.armed());

        std::fs::write(&t, format!("{call}\n")).unwrap();
        let mut probe = ToolResultProbe::new(Agent::Claude, "PowerShell", &input, &path);
        assert!(!probe.answered_at_the_terminal());
        assert!(probe.armed());
        assert!(!probe.answered_at_the_terminal(), "still waiting");
        std::fs::remove_file(&t).unwrap();
        assert!(
            !probe.answered_at_the_terminal(),
            "an unreadable transcript never releases"
        );
        std::fs::write(&t, format!("{call}\n{done}\n")).unwrap();
        assert!(probe.answered_at_the_terminal());

        for (agent, tool, p) in [
            (Agent::Codex, "PowerShell", path.as_str()),
            (Agent::Claude, "AskUserQuestion", path.as_str()),
            (Agent::Claude, "PowerShell", ""),
        ] {
            let mut off = ToolResultProbe::new(agent, tool, &input, p);
            assert!(
                !off.answered_at_the_terminal() && !off.armed(),
                "{agent:?} {tool}"
            );
        }
    }

    /// A result row far over the 64 KB tail (an image, ~7% of result rows) whose id sits at its START is still
    /// seen: the probe reads from where the file ended at arming. Past the 1 MB window it stays silent.
    #[test]
    fn a_result_row_over_the_tail_is_seen_from_the_arming_offset() {
        use std::io::Write as _;
        let dir = TestDir::new("tool-result-big");
        let t = dir.path().join("t.jsonl");
        let path = t.to_string_lossy().into_owned();
        let input = crate::base::json::parse_object(r#"{"action":"screenshot"}"#).unwrap();
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_img","name":"mcp__chrome__computer","input":{"action":"screenshot"}}]}}"#;
        let big = |id: &str, bytes: usize| {
            format!(
                r#"{{"type":"user","message":{{"content":[{{"tool_use_id":"{id}","type":"tool_result","content":[{{"type":"image","source":{{"data":"{}"}}}}]}}]}}}}"#,
                "A".repeat(bytes)
            )
        };
        let append = |text: &str| {
            let mut f = std::fs::OpenOptions::new().append(true).open(&t).unwrap();
            writeln!(f, "{text}").unwrap();
        };
        std::fs::write(&t, format!("{call}\n")).unwrap();
        let mut probe = ToolResultProbe::new(Agent::Claude, "mcp__chrome__computer", &input, &path);
        probe.arm();
        assert!(probe.armed());
        append(&big("toolu_img", 300_000));
        assert!(
            !tail_has_tool_result(
                &fsx::read_suffix(&t, LOCAL_ANSWER_TAIL_BYTES).unwrap(),
                "toolu_img"
            ),
            "the 64 KB tail alone cuts the row's start"
        );
        assert!(probe.answered_at_the_terminal());

        std::fs::write(&t, format!("{call}\n")).unwrap();
        let mut probe = ToolResultProbe::new(Agent::Claude, "mcp__chrome__computer", &input, &path);
        probe.arm();
        append(&big("toolu_other", RESULT_WINDOW_BYTES));
        append(&big("toolu_img", 10));
        assert!(!probe.answered_at_the_terminal(), "past the window: silent");
    }

    /// Between poll rounds the armed probe wakes the wait within a tick of the result landing; an unarmed one
    /// never does (the round's own check arms it first).
    #[test]
    fn a_landed_result_wakes_the_wait_between_rounds() {
        use std::time::{Duration, Instant};
        let dir = TestDir::new("tool-result-tick");
        let t = dir.path().join("t.jsonl");
        let path = t.to_string_lossy().into_owned();
        let input =
            crate::base::json::parse_object(r#"{"command":"Set-Content test.txt hello"}"#).unwrap();
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_9","name":"PowerShell","input":{"command":"Set-Content test.txt hello"}}]}}"#;
        let done = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_9","content":""}]}}"#;
        std::fs::write(&t, format!("{call}\n")).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();

        let unarmed = ToolResultProbe::new(Agent::Claude, "PowerShell", &input, &path);
        let waited = runtime.block_on(async {
            tokio::time::timeout(Duration::from_millis(700), unarmed.result_landed()).await
        });
        assert!(waited.is_err(), "an unarmed probe never wakes the wait");

        let mut probe = ToolResultProbe::new(Agent::Claude, "PowerShell", &input, &path);
        probe.arm();
        assert!(probe.armed());
        let started = Instant::now();
        runtime.block_on(async {
            let write = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                std::fs::write(&t, format!("{call}\n{done}\n")).unwrap();
            };
            let (landed, ()) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(5), probe.result_landed()),
                write
            );
            assert!(landed.is_ok(), "the landed result woke the wait");
        });
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// `spec/vectors/ledger-decision-local-answer.json`: `localAnswerProbe` call by call. The vector's
    /// transcript path stands for a temp file holding each read's tail (a `{throws}` read = no file); the
    /// expected reads are checked as "one `LOCAL_ANSWER_TAIL_BYTES` read of that path per call, or none".
    #[test]
    fn ledger_decision_local_answer_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        let dir = TestDir::new("ledger-local-answer");
        let t = dir.path().join("t.jsonl");
        for r in rows("ledger-decision-local-answer.json") {
            let name = str_at(&r, "/name");
            let path = str_at(&r, "/input/transcriptPath");
            let local = if path.is_empty() {
                String::new()
            } else {
                t.to_string_lossy().into_owned()
            };
            let mut probe = LocalAnswerProbe::new(
                Agent::parse(str_at(&r, "/input/agent")).unwrap(),
                str_at(&r, "/input/toolName"),
                &local,
            );
            let mut results = Vec::new();
            let mut read_calls = Vec::new();
            for read in r["input"]["reads"].as_array().unwrap() {
                match read.as_str() {
                    Some(tail) => std::fs::write(&t, tail).unwrap(),
                    None => {
                        let _ = std::fs::remove_file(&t);
                    }
                }
                if probe.transcript.is_some() {
                    assert_eq!(probe.transcript.as_deref(), Some(t.as_path()), "{name}");
                    read_calls.push(
                        serde_json::json!({"path": path, "maxBytes": LOCAL_ANSWER_TAIL_BYTES}),
                    );
                }
                results.push(probe.answered_at_the_mac());
            }
            assert_eq!(
                serde_json::json!({"results": results, "readCalls": read_calls}),
                r["expected"],
                "{name}"
            );
        }
    }
}
