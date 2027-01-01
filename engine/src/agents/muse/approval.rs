//! The fallback: answering Muse Code from the phone where its session cannot be attached to. That is every
//! session on Windows (`muse attach` is macOS and Linux only), and on the other systems a Muse whose account or
//! version has the feature off. Muse's `PermissionRequest` hook is then held for the phone's Allow, Deny or Deny
//! with a note, and nothing else: Always allow, questions, messages and Interrupt have no route here.
//!
//! WHAT IT COSTS, and why it is not the main route: while the hook runs, Muse shows no dialog in the terminal,
//! and it runs before Muse's own Auto-review. So it returns at once, with no opinion, whenever the phone cannot
//! really be asked (not paired, an app that cannot draw Muse, approvals paused, a free pairing, no network), and
//! Muse asks as if Nomo were not there. Esc in the terminal ends the hook and clears the card.
//!
//! THE LENGTH is the one every Nomo approval hook has (Cursor, Antigravity, Devin): one day less ten minutes,
//! then no opinion, so Muse's own dialog takes over. A shorter one would take the card off a phone that was
//! only in a pocket.
//!
//! The wire is Claude Code's own (`hookSpecificOutput.decision.behavior`, checked with Muse 1.5.5), so the
//! hold's line goes out as it is, without the keys only Claude Code knows.

use serde::Serialize;
use serde_json::Value;

use super::ask::{Card, Held, Said, hold};
use super::hook::{self, MuseInput};
use crate::base::clock::UnixMillis;
use crate::base::json::{JsonObject, parse_object, to_js_json};
use crate::base::jsstr::utf16_prefix;
use crate::hook::HookEnv;

/// The detail of a card for a tool that is not a shell command.
const DETAIL_MAX: usize = 4000;
const DENIED: &str = "Denied from phone";

/// The card for a `PermissionRequest`'s own tool call.
pub fn card(tool: &str, input: JsonObject) -> Card {
    let command = input.get("command").and_then(Value::as_str);
    let (tool_name, detail) = match command {
        // Muse names its shell tool `bash` (PowerShell on Windows); the app draws `Bash` as a command.
        Some(c) if !c.is_empty() => ("Bash", None),
        _ => {
            let path = ["file_path", "path"]
                .iter()
                .find_map(|k| input.get(*k).and_then(Value::as_str));
            let text = path.map_or_else(|| to_js_json(&input).unwrap_or_default(), str::to_owned);
            (tool, Some(utf16_prefix(&text, DETAIL_MAX).into_owned()))
        }
    };
    Card {
        tool_name: tool_name.to_owned(),
        tool_input: if detail.is_some() {
            JsonObject::new()
        } else {
            input
        },
        detail,
        project_grant: None,
        controls: hook::controls(false),
    }
}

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
    let Some(ready) = hook::ready(env, &session) else {
        return String::new();
    };
    // A session that can be attached to is asked about only once Muse waits for a person (ask.rs).
    if ready.record.is_none() || hook::attach_known(ready.record.as_ref()) {
        return String::new();
    }
    let Some(tool) = input.tool_name.non_empty() else {
        return String::new();
    };
    let card = card(
        tool,
        input
            .tool_input
            .and_then(|raw| parse_object(raw.get()))
            .unwrap_or_default(),
    );
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a millisecond budget below a day, from a whole-number seam"
    )]
    let deadline_at = UnixMillis(env.seams.clock.now().0 + hold_deadline_ms as i64);
    decision(&hold(
        env,
        lookup,
        &session,
        input.cwd.get().unwrap_or(""),
        &card,
        deadline_at,
        parent_gone,
    ))
}
