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
use crate::agents::claude::tail_pending_approval;
use crate::base::fsx;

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
        let racing = matches!(tool_name, "AskUserQuestion" | "ExitPlanMode");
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
