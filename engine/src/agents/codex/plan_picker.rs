//! Codex's client-side "Implement this plan?" picker (`adapter.ts` `codexPlanPickerTailAnalysis`,
//! `codexPidPlanPickerEvidence`).
//!
//! The picker emits no hook and no approval event. The rollout keeps a precise fingerprint instead: the
//! final assistant message is wrapped in `<proposed_plan>…</proposed_plan>`, then `task_complete` closes
//! the turn, and while the picker is open no later `task_started` or user message exists. Requiring the
//! complete wrapper keeps this precision-biased: an ordinary finished turn is never held in
//! needsAttention because its TUI stays open at the prompt.

use std::path::Path;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::rollout::{self, EventPayload};
use crate::base::fsx;
use crate::base::json::{LenientStr, from_json_text, from_object_text};
use crate::base::jsstr::js_trim;
use crate::base::procs::{self, Pid};

/// A final proposed plan is one JSONL line that can be much larger than a turn boundary; the read must
/// hold the WHOLE line (a sliced plan line fails closed: a normal done).
const PLAN_PICKER_TAIL_BYTES: usize = 64 * 1024;

/// What the picker probe saw (`CodexPlanPickerState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerState {
    /// A completed plan episode with no later progress: the picker is the next action.
    Pending,
    /// The exact final wrapper is durable but `task_complete` is not appended yet (retry signal).
    Incomplete,
    /// Later turn or user progress proves the picker was answered.
    Resolved,
    /// No completed plan episode (the common normal done).
    None,
    /// The TUI process is gone.
    Exited,
    /// The rollout could not be located or read.
    Unknown,
}

impl PickerState {
    /// The wire word used in `dbg` and the `plan-picker` trace.
    pub const fn as_str(self) -> &'static str {
        match self {
            PickerState::Pending => "pending",
            PickerState::Incomplete => "incomplete",
            PickerState::Resolved => "resolved",
            PickerState::None => "none",
            PickerState::Exited => "exited",
            PickerState::Unknown => "unknown",
        }
    }
}

/// The state, and the plan markdown when (and only when) pending, from ONE tail read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerEvidence {
    pub state: PickerState,
    pub plan: Option<String>,
}

/// Does this agent classify a client-side wait after a completed turn (`adapter.completedTurnWaitState`)?
/// Codex only: its TUI Plan picker.
pub fn has_completed_turn_wait(agent: &str) -> bool {
    agent == "codex"
}

/// `codexProposedPlanMarkdown`: the inner markdown of an exact `<proposed_plan>…</proposed_plan>`
/// message (trimmed outside and inside the wrapper).
pub fn proposed_plan_markdown(text: &str) -> Option<&str> {
    const OPEN: &str = "<proposed_plan>";
    const CLOSE: &str = "</proposed_plan>";
    let trimmed = js_trim(text);
    let inner = trimmed.strip_prefix(OPEN)?.strip_suffix(CLOSE)?;
    Some(js_trim(inner))
}

/// `codexFinalProposedPlan`: a `final_answer` assistant message (either rollout form: a `response_item`
/// message's `output_text` parts joined, or an `event_msg` `agent_message`) that is an exact plan wrapper.
fn final_proposed_plan(row: &Row<'_>) -> Option<String> {
    #[derive(Deserialize)]
    struct Payload<'a> {
        #[serde(borrow, default)]
        phase: LenientStr<'a>,
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        role: LenientStr<'a>,
        #[serde(borrow, default)]
        content: Option<&'a RawValue>,
        #[serde(borrow, default)]
        message: LenientStr<'a>,
    }
    #[derive(Deserialize)]
    struct Part<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        text: LenientStr<'a>,
    }
    let mut scratch = None;
    let payload = from_object_text::<Payload<'_>>(row.payload?.get(), &mut scratch)?;
    if payload.phase.get() != Some("final_answer") {
        return None;
    }
    let text = match (row.kind.get(), payload.kind.get()) {
        (Some("response_item"), Some("message")) if payload.role.get() == Some("assistant") => {
            let mut list_scratch = None;
            let parts: Vec<&RawValue> = from_json_text(payload.content?.get(), &mut list_scratch)?;
            let mut text = String::new();
            for raw_part in parts {
                let mut part_scratch = None;
                if let Some(part) = from_object_text::<Part<'_>>(raw_part.get(), &mut part_scratch)
                    && part.kind.get() == Some("output_text")
                    && let Some(t) = part.text.get()
                {
                    text.push_str(t);
                }
            }
            text
        }
        (Some("event_msg"), Some("agent_message")) => {
            payload.message.get().unwrap_or("").to_owned()
        }
        _ => return None,
    };
    proposed_plan_markdown(&text).map(str::to_owned)
}

#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LenientStr<'a>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
}

/// The tail's verdict before the liveness/locate wrapper.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TailAnalysis {
    state: PickerState,
    plan: Option<String>,
    incomplete_final_plan: bool,
}

/// `codexPlanPickerTailAnalysis`: pending / resolved / none over a rollout tail. A later completed plan
/// supersedes an older resolved one, so repeated Plan turns classify correctly.
fn tail_analysis(tail: &str) -> TailAnalysis {
    let mut state = PickerState::None;
    let mut plan: Option<String> = None;
    let mut final_plan_in_turn: Option<String> = None;
    for line in tail.split('\n') {
        if js_trim(line).is_empty()
            || (!line.contains("event_msg") && !line.contains("response_item"))
        {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        if let Some(final_plan) = final_proposed_plan(&row) {
            final_plan_in_turn = Some(final_plan);
            continue;
        }
        if row.kind.get() != Some("event_msg") {
            continue;
        }
        let mut payload_scratch = None;
        let Some(event) = row
            .payload
            .and_then(|p| from_object_text::<EventPayload<'_>>(p.get(), &mut payload_scratch))
        else {
            continue;
        };
        match event.kind.get() {
            Some("task_complete") => {
                if let Some(p) = final_plan_in_turn.take() {
                    state = PickerState::Pending;
                    plan = Some(p);
                }
            }
            kind if kind == Some("task_started") || event.is_user_message() => {
                if state == PickerState::Pending {
                    state = PickerState::Resolved;
                    plan = None;
                }
                final_plan_in_turn = None;
            }
            Some("turn_aborted") => final_plan_in_turn = None,
            _ => {}
        }
    }
    TailAnalysis {
        plan: if state == PickerState::Pending {
            plan
        } else {
            None
        },
        state,
        incomplete_final_plan: final_plan_in_turn.is_some(),
    }
}

/// `codexPlanPickerStateFromTail`.
pub fn state_from_tail(tail: &str) -> PickerState {
    tail_analysis(tail).state
}

/// `codexPidPlanPickerEvidence`: the picker state for a Codex TUI pid. Liveness is part of the proof (a
/// dead process waits on no picker); the rollout is `transcript_path` when the caller knows it, else the
/// pid's open rollout, else the newest rollout for its cwd. Any failure is `Unknown`, never a guess.
pub fn pid_evidence(pid: Pid, transcript_path: &str, codex_home: &str) -> PickerEvidence {
    let unknown = PickerEvidence {
        state: PickerState::Unknown,
        plan: None,
    };
    if !procs::alive(pid) {
        return PickerEvidence {
            state: PickerState::Exited,
            plan: None,
        };
    }
    let rollout = if transcript_path.is_empty() {
        rollout::rollout_for_pid(pid, codex_home)
    } else {
        Some(Path::new(transcript_path).to_path_buf())
    };
    let Some(rollout) = rollout else {
        return unknown;
    };
    let Ok(tail) = fsx::read_suffix(&rollout, PLAN_PICKER_TAIL_BYTES) else {
        return unknown;
    };
    let analysis = tail_analysis(&tail);
    if analysis.incomplete_final_plan {
        PickerEvidence {
            state: PickerState::Incomplete,
            plan: None,
        }
    } else {
        PickerEvidence {
            state: analysis.state,
            plan: analysis.plan,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"<proposed_plan>\n# Plan\n"},{"type":"output_text","text":"step</proposed_plan>"}]}}"#;
    const DONE: &str = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
    const STARTED: &str = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;

    #[test]
    fn tail_states() {
        let pending = tail_analysis(&[PLAN, DONE].join("\n"));
        assert_eq!(pending.state, PickerState::Pending);
        assert_eq!(pending.plan.as_deref(), Some("# Plan\nstep"));
        assert_eq!(
            state_from_tail(&[PLAN, DONE, STARTED].join("\n")),
            PickerState::Resolved
        );
        assert_eq!(
            state_from_tail(&[PLAN, DONE, STARTED, PLAN, DONE].join("\n")),
            PickerState::Pending
        );
        for (item, state) in [
            ("UserMessage", PickerState::Resolved),
            ("Plan", PickerState::Pending),
        ] {
            let row = format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","turn_id":"t","item":{{"type":"{item}"}}}}}}"#
            );
            assert_eq!(
                state_from_tail(&[PLAN, DONE, row.as_str()].join("\n")),
                state,
                "{item}"
            );
        }
        assert_eq!(state_from_tail(DONE), PickerState::None);
        let incomplete = tail_analysis(PLAN);
        assert!(incomplete.incomplete_final_plan);
        assert_eq!(incomplete.state, PickerState::None);
        let agent_message = r#"{"type":"event_msg","payload":{"type":"agent_message","phase":"final_answer","message":" <proposed_plan>x</proposed_plan> "}}"#;
        assert_eq!(
            tail_analysis(&[agent_message, DONE].join("\n"))
                .plan
                .as_deref(),
            Some("x")
        );
        let aborted = [
            PLAN,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#,
            DONE,
        ]
        .join("\n");
        assert_eq!(state_from_tail(&aborted), PickerState::None);
    }

    #[cfg(unix)] // Windows: process facts, not built yet
    #[test]
    fn a_dead_pid_is_exited() {
        let ev = pid_evidence(Pid(0), "/nowhere", "/nowhere");
        assert_eq!(ev.state, PickerState::Exited);
    }
}
