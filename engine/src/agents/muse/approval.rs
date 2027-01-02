//! The fallback: answering Muse Code from the phone on Windows, where no session can be attached to (`muse
//! attach` is macOS and Linux only). Muse's `PermissionRequest` hook is then held for the phone's Allow, Deny or
//! Deny with a note, and nothing else: Always allow, questions, messages and Interrupt have no route here. On
//! macOS and Linux this never holds, and the installer does not even register it: a Muse that offers no
//! connection there only shows as "needs you".
//!
//! WHAT IT COSTS, and why it is not the main route: while the hook runs, Muse shows no dialog in the terminal,
//! and it runs before Muse's own Auto-review. So it returns at once, with no opinion, whenever the phone cannot
//! really be asked (not paired, an app that cannot draw Muse, approvals paused, a free pairing, no network), and
//! Muse asks as if Nomo were not there. Esc in the terminal stops Muse's turn, ends the hook and clears the card.
//!
//! THE LENGTH is five minutes at most, however far the answer is: then the card is taken back and Muse gets no
//! opinion, so its own dialog appears.
//!
//! The wire is Claude Code's own (`hookSpecificOutput.decision.behavior`, checked with Muse 1.5.5), so the
//! hold's line goes out as it is, without the keys only Claude Code knows.

use serde::Serialize;

use super::ask::{Held, Said, hold};
use super::card::call_card;
use super::hook::{self, MuseInput};
use crate::base::clock::UnixMillis;
use crate::base::json::{parse_object, to_js_json};
use crate::hook::HookEnv;

/// The hook's `timeout`, when the card is taken back, and when the process leaves whatever it is doing: each
/// strictly inside the one before, with room for the last look and the withdrawal.
pub const APPROVE_TIMEOUT_S: u32 = 300;
pub const HOLD_DEADLINE_MS: u32 = 275_000;
pub const ENTRY_CAP_MS: u32 = 295_000;

const DENIED: &str = "Denied from phone";

/// The one line for Muse, or nothing (no opinion).
pub fn decision(held: &Held) -> String {
    #[derive(Serialize)]
    struct Line<'a> {
        #[serde(rename = "hookSpecificOutput")]
        output: Output<'a>,
    }
    #[derive(Serialize)]
    struct Output<'a> {
        #[serde(rename = "hookEventName")]
        event: &'static str,
        decision: Decision<'a>,
    }
    #[derive(Serialize)]
    struct Decision<'a> {
        behavior: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<&'a str>,
    }
    let (behavior, message) = match held {
        // Always allow is not offered here; an old tap on it is a plain yes to this one request.
        Held::Said(Said::Allow | Said::Always) => ("allow", None),
        Held::Said(Said::Deny(note)) => ("deny", Some(note.as_deref().unwrap_or(DENIED))),
        Held::Said(Said::Answers(_)) | Held::Gone | Held::NotAsked | Held::NoAnswer => {
            return String::new();
        }
    };
    to_js_json(&Line {
        output: Output {
            event: "PermissionRequest",
            decision: Decision { behavior, message },
        },
    })
    .unwrap_or_default()
}

/// `muse-approve`: one `PermissionRequest`. The returned line (maybe empty) is printed as it is.
pub fn run_approval(
    env: &HookEnv,
    lookup: &dyn Fn(&str) -> Option<String>,
    raw: &str,
    parent_gone: &mut dyn FnMut() -> bool,
    hold_deadline_ms: f64,
) -> String {
    let mut scratch = None;
    let Some(input) = MuseInput::parse(raw, &mut scratch) else {
        return String::new();
    };
    crate::hook::stamp_liveness(env, crate::agents::Agent::Muse);
    let (Some("PermissionRequest"), Some(session)) = (input.hook_event_name.get(), input.session())
    else {
        return String::new();
    };
    // A session that can be attached to is asked about only once Muse waits for a person (ask.rs).
    if hook::attaches(env) {
        return String::new();
    }
    let Some(ready) = hook::ready(env, &session) else {
        return String::new();
    };
    if ready.record.is_none() {
        return String::new();
    }
    let Some(tool) = input.tool_name.non_empty() else {
        return String::new();
    };
    let folder = input.cwd.get().unwrap_or("");
    // Arguments nobody can read, or nothing to show: Muse asks itself.
    let Some(card) = input
        .tool_input
        .and_then(|raw| parse_object(raw.get()))
        .and_then(|args| call_card(tool, args, folder))
    else {
        return String::new();
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget of minutes, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(env.seams.clock.now().0 + hold_deadline_ms as i64);
    let turn = input.turn_id.non_empty().filter(|_| !input.subagent());
    hook::before_request(env, &input, &session, turn);
    let held = hold(
        env,
        lookup,
        &session,
        folder,
        &card,
        deadline_at,
        parent_gone,
    );
    hook::after_request(env, &input, &session);
    decision(&held)
}
