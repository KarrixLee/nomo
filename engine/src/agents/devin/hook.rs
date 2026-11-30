//! Devin (CLI + Desktop's "Devin Local") status hook: reading its Claude-shaped payload, the state
//! mapping, the owning process, the phone-interrupt line and the "one install wins" rule (`core/devin.ts`,
//! `devinHostInvocation` in `core/adapter.ts`).
//!
//! ```text
//!   Devin hook event                   → row status on the phone
//!   SessionStart                       not registered (only a prompt creates a row)
//!   UserPromptSubmit                   start (no row yet) / update · working, new turn anchor
//!   PostToolUse                        update · working (detail thinking), keep-alive ≤ every 15 s;
//!                                      clears a needs-attention row at once;
//!                                      phone Interrupt pending → prints the stop line, done
//!   PreToolUse ^ask_user_question$,    update prio 1 · needsAttention (devin-approve holds the question
//!     approvals paused                 and delegates here only while approvals are paused)
//!   PermissionRequest, approvals paused  update prio 1 · needsAttention (devin-approve delegates here)
//!   Stop                               done
//!   SessionEnd                         end (row retired; the session's Always-allow grants deleted)
//! ```
//!
//! THE CONTRACT WITH DEVIN: observe, with ONE exception. It prints nothing (never a decision, a blocked
//! prompt or a rewritten tool call), always exits 0, swallows every error. THE EXCEPTION, the phone
//! Interrupt (verified devin 3000.11.234, docs/devin-spike-2026-11-07.md): the helper stamps
//! `<sessions>/<id>.interrupt`, and the next `PostToolUse` prints exactly [`INTERRUPT_LINE`]. Devin ends the
//! turn right after that tool, fires NO Stop (so that `PostToolUse` is reported as the done), and the session
//! stays resumable. `{"stop":…}` is ignored by Devin. The flag is not consumed (a parallel tool in the
//! same message must stop too); a prompt, Stop or `SessionEnd` clears it.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::super::cursor::KEEPALIVE_MS;
use super::super::owner::{Ancestor, argv0};
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::json::{LenientStr, Present};
use crate::base::paths::{EnvLookup, devin_config_dir};
use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::record::Record;
use crate::wire::blob::Status;
use crate::wire::envelope::{Op, Prio};

/// The `PostToolUse` line that ends a Devin turn (spike D): `{"continue":false,"stopReason":…}`.
pub const INTERRUPT_LINE: &str = r#"{"continue":false,"stopReason":"Interrupted from Nomo"}"#;

/// The one `PreToolUse` Nomo registers (the installer's matcher, on the APPROVAL hook): Devin asking the user
/// a question.
pub const ASK_TOOL: &str = "ask_user_question";

/// The plugin hooks' marker argv (root hooks.json).
pub const PLUGIN_FLAG: &str = "--via=devin-plugin";

/// The fields of a Devin hook payload this hook and the approval hold read (lenient, borrowed).
#[derive(Default, Deserialize)]
pub struct DevinInput<'a> {
    #[serde(borrow, default)]
    pub hook_event_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub session_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub prompt_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_input: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub prompt: LenientStr<'a>,
    #[serde(default)]
    pub transcript_path: Present,
}

/// The prompt and the tool's input are user content: `Debug` says only whether they are there.
impl std::fmt::Debug for DevinInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevinInput")
            .field("hook_event_name", &self.hook_event_name.get())
            .field("session_id", &self.session_id.get())
            .field("tool_name", &self.tool_name.get())
            .field("tool_input", &self.tool_input.map(|_| "<redacted>"))
            .field("prompt", &self.prompt.get().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl<'a> DevinInput<'a> {
    /// Parse hook stdin. Not a JSON object → `None`.
    pub fn parse(stdin: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        crate::base::json::from_object_text(stdin, scratch)
    }

    /// The session id when it has the conservative shape (it becomes a file name).
    pub fn session(&self) -> Option<SessionId> {
        self.session_id
            .non_empty()
            .and_then(super::super::hook_safe_id)
    }
}

/// Is this hook running INSIDE DEVIN rather than the agent whose entry it is? Devin reads
/// `~/.claude/settings.json` hooks and `.claude-plugin` manifests and runs them with its own payloads, so
/// Nomo's CLAUDE entries can fire inside a Devin session. `DEVIN_PROJECT_DIR` is set for every Devin hook,
/// but it is also INHERITED by anything a Devin `exec` launches, including a real `claude`, whose payloads
/// always carry `transcript_path` (Devin's never do, verified 3000.11.234). So: the env var present AND an
/// object payload without `transcript_path` (the caller has already parsed an object).
pub fn host_invocation(payload_has_transcript_path: bool, env: &impl EnvLookup) -> bool {
    env("DEVIN_PROJECT_DIR").is_some() && !payload_has_transcript_path
}

/// What a Devin hook event means to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevinEventKind {
    Prompt,
    Tool,
    Ask,
    Permission,
    Stop,
    End,
}

impl DevinEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            DevinEventKind::Prompt => "prompt",
            DevinEventKind::Tool => "tool",
            DevinEventKind::Ask => "ask",
            DevinEventKind::Permission => "permission",
            DevinEventKind::Stop => "stop",
            DevinEventKind::End => "end",
        }
    }
}

/// Classify one payload; anything unrecognised is ignored, never guessed into a state.
pub fn event_kind(input: &DevinInput<'_>) -> Option<DevinEventKind> {
    Some(match input.hook_event_name.non_empty()? {
        "PreToolUse" => {
            return (input.tool_name.get() == Some(ASK_TOOL)).then_some(DevinEventKind::Ask);
        }
        "UserPromptSubmit" => DevinEventKind::Prompt,
        "PostToolUse" => DevinEventKind::Tool,
        "PermissionRequest" => DevinEventKind::Permission,
        "Stop" => DevinEventKind::Stop,
        "SessionEnd" => DevinEventKind::End,
        _ => return None,
    })
}

/// What one event does to the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevinPlan<'a> {
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
    /// Epoch SECONDS: re-stamped by a prompt, else the cached anchor.
    pub turn_started_at: Option<UnixSeconds>,
    /// The turn's `prompt_id`, parked in the record's `turnId`. Only a prompt sets a new one.
    pub prompt_id: Option<&'a str>,
}

/// The state mapping, pure. ONLY A PROMPT CREATES A ROW (Cursor's rule). A tool event on a done row
/// re-arms it only when it names the SAME `prompt_id` the prompt stamped: a Stop hook that blocked kept that
/// turn going, or the helper's idle reap guessed done mid-turn. Anything else is a straggler.
pub fn plan<'a>(
    kind: DevinEventKind,
    input: &'a DevinInput<'a>,
    record: Option<&'a Record>,
    now: UnixMillis,
) -> Option<DevinPlan<'a>> {
    let prompt_id = input.prompt_id.non_empty();
    let now_sec = now.to_seconds();
    let Some(record) = record else {
        return (kind == DevinEventKind::Prompt).then_some(DevinPlan {
            op: Op::Start,
            prio: Prio::Normal,
            status: Status::Working,
            turn_started_at: Some(now_sec),
            prompt_id,
        });
    };
    let cached_turn = record.turn_started_at();
    let turn = record.turn_id().filter(|t| !t.is_empty());
    let is_done = record.op() == Some(Op::Done) || record.last_event() == Some("done");
    let same_prompt = prompt_id.is_some() && prompt_id == turn;
    let carried = |op, prio, status| DevinPlan {
        op,
        prio,
        status,
        turn_started_at: cached_turn,
        prompt_id: turn,
    };
    let working = carried(Op::Update, Prio::Normal, Status::Working);
    match kind {
        DevinEventKind::Prompt => Some(DevinPlan {
            turn_started_at: Some(now_sec),
            prompt_id,
            ..working
        }),
        DevinEventKind::Tool => {
            if is_done {
                return same_prompt.then_some(working);
            }
            if record.last_event() == Some("needsAttention") {
                return Some(working);
            }
            if record.ts().is_some_and(|ts| now.0 - ts.0 < KEEPALIVE_MS) {
                return None;
            }
            Some(working)
        }
        DevinEventKind::Ask | DevinEventKind::Permission => (!is_done || same_prompt)
            .then(|| carried(Op::Update, Prio::High, Status::NeedsAttention)),
        // A second Stop for a turn already reported done (and delivered) adds nothing.
        DevinEventKind::Stop => (!is_done || record.done_pending())
            .then(|| carried(Op::Done, Prio::Normal, Status::Done)),
        DevinEventKind::End => Some(carried(Op::End, Prio::Normal, Status::Done)),
    }
}

/// The session's owner out of the hook's ancestor chain (nearest first): the nearest process whose
/// EXECUTABLE is `devin` (the CLI's `devin acp` agent server in practice: it lives exactly as long as the
/// session). `None` → the caller records the unknown-owner pid and the idle nets retire the row.
pub fn owner_pid(chain: &[Ancestor]) -> Option<Pid> {
    chain
        .iter()
        .find(|a| {
            a.command.as_deref().is_some_and(|c| {
                let exe = argv0(c);
                exe == "devin" || exe.ends_with("/devin")
            })
        })
        .map(|a| a.pid)
}

// ── one install wins: the `nomo-ai --devin` hooks, or the native Devin plugin ─────────────────────

/// `^'([^']+\/)scripts\/run\.sh' '\1dist\/devin-(status|approve)\.mjs'(; exit 0)?$`: one of Nomo's two
/// commands as `nomo-ai --devin` writes them (a twin of OWNED in plugin/scripts/devin-install.mjs). The
/// checkout root (with its trailing slash) when it matches. By hand: `regex` has no back-references.
pub fn installer_command_root(value: &str) -> Option<&str> {
    let rest = value.strip_prefix('\'')?;
    let close = rest.find('\'')?;
    let first = rest.get(..close)?;
    let root = first.strip_suffix("scripts/run.sh")?;
    if root.is_empty() || !root.ends_with('/') {
        return None;
    }
    let tail = rest.get(close..)?.strip_prefix("' '")?.strip_prefix(root)?;
    let tail = tail.strip_prefix("dist/devin-")?;
    let tail = tail
        .strip_prefix("status")
        .or_else(|| tail.strip_prefix("approve"))?;
    matches!(tail, ".mjs'" | ".mjs'; exit 0").then_some(root)
}

/// Every match of `/"((?:[^"\\]|\\.)*)"/g` in `text`: the inside of each double-quoted literal, found the
/// way the regex scans (a quote that starts no complete literal is skipped and the scan moves one on). `.`
/// does not match a line terminator, so a backslash before one ends the attempt.
fn quoted_literals(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text.get(from..).and_then(|t| t.find('"')) {
        let start = from + rel;
        let body_start = start + 1;
        let mut chars = text.get(body_start..).unwrap_or("").char_indices();
        let mut end = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    end = Some(body_start + i);
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, n)) if !crate::base::jsstr::is_js_line_terminator(n) => {}
                    _ => break,
                },
                _ => {}
            }
        }
        match end {
            Some(e) => {
                out.push(text.get(body_start..e).unwrap_or(""));
                from = e + 1;
            }
            None => from = body_start,
        }
    }
    out
}

/// Does this Devin config.json text carry a LIVE `nomo-ai --devin` install: one of our commands whose
/// checkout still has its run.sh? A dead checkout is no install (the plugin must not go quiet behind hooks
/// that can no longer run). Every JSON string literal is checked, so a JSONC file needs no parser.
/// ponytail: a commented-out command line still counts; `--uninstall` is the off switch.
pub fn installer_active(config_text: &str, exists: &impl Fn(&str) -> bool) -> bool {
    quoted_literals(config_text).into_iter().any(|inner| {
        let quoted = format!("\"{inner}\"");
        let mut scratch = None;
        let Some(value) = crate::base::json::from_json_text::<String>(&quoted, &mut scratch) else {
            return false;
        };
        installer_command_root(&value).is_some_and(|root| exists(&format!("{root}scripts/run.sh")))
    })
}

/// Is the Nomo Devin plugin (manifest name `nomo`) installed, per Devin's `lock.json` text?
pub fn plugin_installed(lock_text: &str) -> bool {
    #[derive(Deserialize)]
    struct Lock {
        #[serde(default)]
        resolved: Option<serde_json::Value>,
    }
    let mut scratch = None;
    let Some(lock) = crate::base::json::from_object_text::<Lock>(lock_text, &mut scratch) else {
        return false;
    };
    lock.resolved
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .is_some_and(|list| {
            list.iter()
                .any(|r| r.get("name").and_then(serde_json::Value::as_str) == Some("nomo"))
        })
}

/// Devin's config file: `NOMO_DEVIN_CONFIG` (test seam, a `devin --config <file>` run), else
/// `<devin config dir>/config.json`.
pub fn devin_config_path(env: &impl EnvLookup) -> String {
    env("NOMO_DEVIN_CONFIG").unwrap_or_else(|| format!("{}/config.json", devin_config_dir(env)))
}

/// The most of Devin's config.json read for the stand-down check (a real one is a few KB).
const DEVIN_CONFIG_READ_LIMIT: usize = 4 * 1024 * 1024;

/// Should this invocation stay silent? Only a PLUGIN hook (argv carries [`PLUGIN_FLAG`]), and only while
/// the installer's hooks are live in Devin's config: they run on the same events, so the plugin firing
/// too would double every frame and every phone card. Unreadable config: the plugin copy runs.
pub fn plugin_stands_down<S: AsRef<str>>(args: &[S], env: &impl EnvLookup) -> bool {
    if !args.iter().any(|a| a.as_ref() == PLUGIN_FLAG) {
        return false;
    }
    crate::base::fsx::read_limited_following(
        std::path::Path::new(&devin_config_path(env)),
        DEVIN_CONFIG_READ_LIMIT,
    )
    .is_ok_and(|text| installer_active(&text, &|p| std::path::Path::new(p).exists()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::cursor::tests::{chain_of, env_of, plan_value};
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::{Value, json};

    #[test]
    fn devin_hook_vectors() {
        for r in rows("m5-devin-hook.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let text = i["input"].to_string();
            let mut scratch = None;
            let parsed = DevinInput::parse(&text, &mut scratch);
            let got = match str_at(&r, "/input/kind") {
                "interrupt-line" => json!(INTERRUPT_LINE),
                "kind" => json!(event_kind(&parsed.unwrap()).map(DevinEventKind::as_str)),
                "host" => json!(
                    parsed
                        .is_some_and(|p| host_invocation(p.transcript_path.0, &env_of(&i["env"])))
                ),
                "owner" => json!(owner_pid(&chain_of(&i["chain"])).map(|p| p.0)),
                "installer" => {
                    let exists: Vec<String> = i["exists"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    json!(installer_active(str_at(&r, "/input/text"), &|p| exists
                        .iter()
                        .any(|e| e == p)))
                }
                "lock" => json!(plugin_installed(str_at(&r, "/input/text"))),
                "plan" => {
                    let input = parsed.unwrap();
                    let record = (!i["record"].is_null())
                        .then(|| Record::parse(&i["record"].to_string()).unwrap());
                    let kind = match str_at(&r, "/input/event") {
                        "prompt" => DevinEventKind::Prompt,
                        "tool" => DevinEventKind::Tool,
                        "ask" => DevinEventKind::Ask,
                        "permission" => DevinEventKind::Permission,
                        "stop" => DevinEventKind::Stop,
                        _ => DevinEventKind::End,
                    };
                    let now = UnixMillis(i["now"].as_i64().unwrap());
                    match plan(kind, &input, record.as_ref(), now) {
                        None => Value::Null,
                        Some(p) => plan_value(
                            p.op,
                            p.prio,
                            p.status,
                            p.turn_started_at,
                            &[("promptId", p.prompt_id)],
                        ),
                    }
                }
                other => panic!("unhandled row kind {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    #[test]
    fn stands_down_only_for_the_plugin_copy_behind_a_live_install() {
        let dir = crate::base::fsx::testdir::TestDir::new("devinstand");
        let root = format!("{}/", dir.path().display());
        std::fs::create_dir_all(dir.path().join("scripts")).unwrap();
        std::fs::write(dir.path().join("scripts/run.sh"), "").unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(
            &config,
            serde_json::to_string(
                &json!({"x": format!("'{root}scripts/run.sh' '{root}dist/devin-status.mjs'")}),
            )
            .unwrap(),
        )
        .unwrap();
        let path = config.display().to_string();
        let env = move |k: &str| (k == "NOMO_DEVIN_CONFIG").then(|| path.clone());
        assert!(plugin_stands_down(&["x", PLUGIN_FLAG], &env));
        assert!(
            !plugin_stands_down(&["x"], &env),
            "the installer's own copy never stands down"
        );
        let missing =
            |k: &str| (k == "NOMO_DEVIN_CONFIG").then(|| "/no/such/config.json".to_owned());
        assert!(!plugin_stands_down(&[PLUGIN_FLAG], &missing));
    }
}
