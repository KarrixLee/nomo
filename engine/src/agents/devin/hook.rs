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
use crate::activity::sqlite::{DevinSessionMeta, devin_session_meta, devin_sessions_db};
use crate::agents::Agent;
use crate::agents::cursor::UNKNOWN_OWNER_PID;
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::load_config;
use crate::base::json::{LenientStr, Present};
use crate::base::paths::{EnvLookup, devin_config_dir};
use crate::base::procs::Pid;
use crate::hook::plan::OpPlan;
use crate::hook::{HookEnv, stamp_liveness};
use crate::session::SessionId;
use crate::session::marker::{
    InterruptFlag, clear_interrupt_flag, devin_grants_path, interrupt_flag_set,
};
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

/// The platform pick every hook line starts with (plan 4.1): `PICK` in plugin/scripts/devin-install.mjs.
const DIRECT_PICK: &str = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";

/// One of Nomo's two commands as `nomo-ai --devin` writes them, in either shape (`OWNED` and
/// `OWNED_DIRECT` in plugin/scripts/devin-install.mjs; TypeScript `DEVIN_INSTALLER_COMMAND[_DIRECT]`): the
/// checkout root (with its trailing slash) when it matches.
pub fn installer_command_root(value: &str) -> Option<&str> {
    old_installer_command_root(value).or_else(|| direct_installer_command_root(value))
}

/// 2.5.5's shape: `<pick>[ -x '<root>bin/'"$NOMOB" ] && `, the stamp test `[ "$HOME/.config/cc-status/engine-ok"'<root>bin/'"$NOMOB" -nt
/// '<root>bin/'"$NOMOB" ] && ` (NOM-250; optional, as 2.5.5 builds before it wrote none), then
/// `exec '<root>bin/'"$NOMOB" devin-status; ` or `{ '<root>bin/'"$NOMOB" devin-approve; exit 0; }; `, then the
/// old command for the SAME root and entry (status without, approve with its `; exit 0`).
fn direct_installer_command_root(value: &str) -> Option<&str> {
    let test = value.strip_prefix(DIRECT_PICK)?.strip_prefix("[ -x ")?;
    // The root holds no quote (the installer refuses such a path), so it ends at the first `bin/'`.
    let quoted = test.strip_prefix('\'')?;
    let root = quoted.get(..quoted.find("bin/'")?)?;
    if root.is_empty() || !root.ends_with('/') {
        return None;
    }
    let bin = format!("'{root}bin/'\"$NOMOB\"");
    let rest = test.strip_prefix(bin.as_str())?.strip_prefix(" ] && ")?;
    let stamp =
        format!("[ \"$HOME/.config/cc-status/engine-ok\"'{root}bin/'\"$NOMOB\" -nt {bin} ] && ");
    let rest = rest.strip_prefix(stamp.as_str()).unwrap_or(rest);
    let (kind, rest) = if let Some(r) = rest.strip_prefix(&format!("exec {bin} devin-status; ")) {
        ("status", r)
    } else {
        let r = rest.strip_prefix(&format!("{{ {bin} devin-approve; exit 0; }}; "))?;
        ("approve", r)
    };
    let old = old_installer_command_root(rest)?;
    let wanted_tail = if kind == "status" {
        "dist/devin-status.mjs'"
    } else {
        "dist/devin-approve.mjs'; exit 0"
    };
    (old == root && rest.ends_with(wanted_tail)).then_some(root)
}

/// `^'([^']+\/)scripts\/run\.sh' '\1dist\/devin-(status|approve)\.mjs'(; exit 0)?$`: 2.5.4's shape (a twin
/// of OWNED in plugin/scripts/devin-install.mjs). By hand: `regex` has no back-references.
fn old_installer_command_root(value: &str) -> Option<&str> {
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

#[derive(serde::Serialize)]
struct InterruptTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    result: &'static str,
}

/// One hook invocation, start to finish (`runDevinHook`). Prints only the phone-interrupt line; never
/// fails. The order is the contract: object check → `DEVIN_PROJECT_DIR` present → stamp → kind/id →
/// flag clear / grants delete / interrupt print (even unpaired, before any network) → pairing → foreign
/// row → plan → frame.
#[expect(
    clippy::too_many_lines,
    reason = "the gates run in one fixed order (the contract); split up, the order would be spread over helpers"
)]
pub fn run_hook(env: &HookEnv, lookup: &impl EnvLookup, raw: &str, out: &mut impl std::io::Write) {
    let mut scratch = None;
    let Some(input) = DevinInput::parse(raw, &mut scratch) else {
        return;
    };
    // Present, even empty: Devin is calling (an empty value just gives no folder).
    let Some(project_dir) = lookup("DEVIN_PROJECT_DIR") else {
        return;
    };
    let now = env.seams.clock.now();
    stamp_liveness(env, Agent::Devin);
    let (Some(kind), Some(session)) = (event_kind(&input), input.session()) else {
        return;
    };
    let sessions_dir = env.paths.sessions_dir();
    // PHONE INTERRUPT, before every other gate and any network call. A turn boundary retires the flag so
    // it can never reach the next turn.
    let mut interrupted = false;
    match kind {
        DevinEventKind::Prompt | DevinEventKind::Stop | DevinEventKind::End => {
            clear_interrupt_flag(&sessions_dir, &session, InterruptFlag::Claude);
            if kind == DevinEventKind::End {
                // The session is over: its Always-allow grants go with it.
                crate::base::fsx::remove_if_present(&devin_grants_path(&sessions_dir, &session));
            }
        }
        DevinEventKind::Tool
            if interrupt_flag_set(&sessions_dir, &session, now, InterruptFlag::Claude) =>
        {
            interrupted = true;
            crate::hook::interrupt::write_interrupt_line(out, INTERRUPT_LINE);
            env.trace.write(
                now,
                &InterruptTrace {
                    event: "interrupt",
                    session_id: session.as_str(),
                    agent: Agent::Devin.as_str(),
                    result: "stopped",
                },
            );
        }
        _ => {}
    }
    let Some(config) = load_config(&env.paths) else {
        return; // not paired: inert
    };
    let record = Record::read(&sessions_dir, &session);
    if record
        .as_ref()
        .is_some_and(|r| r.agent_literal() != Some(Agent::Devin.as_str()))
    {
        return; // another agent's row is not ours to rewrite
    }
    // An interrupted turn gets no Stop hook, so the tool event that stopped it stands in for one.
    let planned_kind = if interrupted {
        DevinEventKind::Stop
    } else {
        kind
    };
    let Some(plan) = plan(planned_kind, &input, record.as_ref(), now) else {
        return;
    };
    // Devin's own title/model, only on frames going out anyway after the prompt: never on the prompt
    // (Devin waits on it, and a new session has no title yet).
    let meta = if matches!(kind, DevinEventKind::Prompt | DevinEventKind::End) {
        DevinSessionMeta::default()
    } else {
        devin_session_meta(session.as_str(), &devin_sessions_db(lookup))
    };
    let machine = env.machine(config.machine_name.as_deref());
    let cwd = Some(project_dir.as_str())
        .filter(|d| !d.is_empty())
        .or(meta.cwd.as_deref());
    let title = meta
        .title
        .or_else(|| record.as_ref().and_then(Record::title).map(str::to_owned))
        .or_else(|| {
            input
                .prompt
                .get()
                .and_then(super::super::title::display_title_from_user_text)
        });
    let model = meta
        .model
        .as_deref()
        .or_else(|| record.as_ref().and_then(Record::model));
    let started_at = record
        .as_ref()
        .and_then(Record::session_started_at)
        .unwrap_or(now);
    // The owner is resolved once, when the row is created (the ancestor walk is the slow part).
    let pid = record.as_ref().and_then(Record::pid).unwrap_or_else(|| {
        owner_pid(&super::super::owner::ancestor_chain(env))
            .filter(|p| crate::base::procs::alive(*p))
            .unwrap_or(UNKNOWN_OWNER_PID)
    });
    let hook_event_name = if interrupted {
        "Stop"
    } else {
        input.hook_event_name.non_empty().unwrap_or(kind.as_str())
    };
    let frame = super::super::producer::Frame {
        agent: Agent::Devin,
        session: &session,
        plan: OpPlan {
            op: plan.op,
            prio: plan.prio,
            status: plan.status,
        },
        record: record.as_ref(),
        cwd,
        // Allow-listed: the event name, so a PostToolUse seals detail "thinking".
        hook_event_name: Some(hook_event_name),
        machine: &machine,
        title: title.as_deref(),
        model,
        started_at,
        turn_started_at: plan.turn_started_at,
        turn_id: plan.prompt_id,
        transcript: "",
        pid,
        origin_event: hook_event_name,
        send_event: Some(hook_event_name),
        extra: None,
    };
    super::super::producer::emit(env, &config, &frame, || {});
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
    fn installer_commands_are_recognised_in_both_shapes() {
        let pick = DIRECT_PICK;
        let bin = "'/r/p/bin/'\"$NOMOB\"";
        let status = format!(
            "{pick}[ -x {bin} ] && exec {bin} devin-status; '/r/p/scripts/run.sh' '/r/p/dist/devin-status.mjs'"
        );
        let approve = format!(
            "{pick}[ -x {bin} ] && {{ {bin} devin-approve; exit 0; }}; '/r/p/scripts/run.sh' '/r/p/dist/devin-approve.mjs'; exit 0"
        );
        assert_eq!(installer_command_root(&status), Some("/r/p/"));
        assert_eq!(installer_command_root(&approve), Some("/r/p/"));
        // With the stamp test the installer writes since NOM-250, for the same root only.
        let stamp = format!(
            "[ -x {bin} ] && [ \"$HOME/.config/cc-status/engine-ok\"'/r/p/bin/'\"$NOMOB\" -nt {bin} ] && "
        );
        let stamped = [
            status.replacen(&format!("[ -x {bin} ] && "), &stamp, 1),
            approve.replacen(&format!("[ -x {bin} ] && "), &stamp, 1),
        ];
        for line in &stamped {
            assert_eq!(installer_command_root(line), Some("/r/p/"), "{line}");
            let other = line.replacen("engine-ok\"'/r/p/", "engine-ok\"'/x/", 1);
            assert_eq!(installer_command_root(&other), None, "{other}");
        }
        assert_eq!(
            installer_command_root("'/r/p/scripts/run.sh' '/r/p/dist/devin-status.mjs'"),
            Some("/r/p/")
        );
        // Mixed roots, a swapped entry, or a status line with the approval's tail are not ours.
        for bad in [
            status.replace("'/r/p/scripts", "'/other/scripts"),
            status.replace("exec '/r/p/bin", "exec '/x/bin"),
            approve.replace("devin-approve.mjs", "devin-status.mjs"),
            format!("{status}; exit 0"),
            status.replacen("if [ -d", "if  [ -d", 1),
        ] {
            assert_eq!(installer_command_root(&bad), None, "{bad}");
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

    #[test]
    fn ledger_agent_devin_vectors() {
        for r in rows("ledger-agent-devin.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let (func, _) = name.split_once('/').unwrap();
            let got = match func {
                "devinEventKind" => {
                    let text = i.to_string();
                    let mut scratch = None;
                    let input = DevinInput::parse(&text, &mut scratch).unwrap();
                    json!(event_kind(&input).map(DevinEventKind::as_str))
                }
                "devinOwnerPid" => json!(owner_pid(&chain_of(i)).map(|p| p.0)),
                "devinPluginInstalled" => json!(plugin_installed(i.as_str().unwrap())),
                "planDevin" => {
                    let text = i["input"].to_string();
                    let mut scratch = None;
                    let input = DevinInput::parse(&text, &mut scratch).unwrap();
                    assert!(i["record"].is_null(), "{name}: only record-less rows");
                    let kind = match str_at(i, "/kind") {
                        "prompt" => DevinEventKind::Prompt,
                        "tool" => DevinEventKind::Tool,
                        "permission" => DevinEventKind::Permission,
                        "stop" => DevinEventKind::Stop,
                        other => panic!("unhandled kind {other}"),
                    };
                    let now = UnixMillis(i["now"].as_i64().unwrap());
                    match plan(kind, &input, None, now) {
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
                "devinInstallerActive" => {
                    let live = i["liveCheckouts"].as_array().unwrap();
                    json!(installer_active(str_at(i, "/text"), &|p| live
                        .iter()
                        .any(|e| e.as_str() == Some(p))))
                }
                other => panic!("unhandled function {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    /// `ledger-adapter-host-agents`: TS `cursorHostInvocation`, `devinHostInvocation` (payload
    /// `"<undefined>"` = none; only an object payload has keys) and `devinSessionMeta` over a
    /// `sessions.db` built from the row's rows (`"<missing>"` = a db that does not exist).
    #[test]
    fn ledger_adapter_host_agents_vectors() {
        use crate::activity::sqlite::devin_session_meta;
        use crate::agents::cursor::{self, CursorInput};
        use crate::base::fsx::testdir::TestDir;
        for r in rows("ledger-adapter-host-agents.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let text = if i["payload"] == "<undefined>" {
                String::new()
            } else {
                i["payload"].to_string()
            };
            let got = match name.split(' ').next() {
                Some("cursorHostInvocation") => {
                    let mut scratch = None;
                    let has_key =
                        CursorInput::parse(&text, &mut scratch).is_some_and(|p| p.cursor_version.0);
                    json!({ "host": cursor::host_invocation(has_key, &env_of(&i["env"])) })
                }
                Some("devinHostInvocation") => {
                    let mut scratch = None;
                    let host = DevinInput::parse(&text, &mut scratch)
                        .is_some_and(|p| host_invocation(p.transcript_path.0, &env_of(&i["env"])));
                    json!({ "host": host })
                }
                Some("devinSessionMeta") => {
                    let dir = TestDir::new("ledger-devin-db");
                    let db = dir.path().join("sessions.db");
                    let c = rusqlite::Connection::open(&db).unwrap();
                    c.execute_batch("create table sessions(id text primary key, working_directory text, model text, title text)")
                        .unwrap();
                    for row in i["rows"].as_array().unwrap() {
                        let cells: Vec<Option<&str>> =
                            row.as_array().unwrap().iter().map(Value::as_str).collect();
                        c.execute(
                            "insert into sessions values (?1, ?2, ?3, ?4)",
                            rusqlite::params_from_iter(cells),
                        )
                        .unwrap();
                    }
                    drop(c);
                    let path = if i["db"] == "<missing>" {
                        dir.path().join("nope.db")
                    } else {
                        db
                    };
                    let m = devin_session_meta(str_at(i, "/sessionId"), &path);
                    let mut meta = serde_json::Map::new();
                    for (k, v) in [("title", m.title), ("model", m.model), ("cwd", m.cwd)] {
                        if let Some(v) = v {
                            meta.insert(k.to_owned(), v.into());
                        }
                    }
                    json!({ "meta": meta })
                }
                _ => panic!("unknown function in row {name}"),
            };
            assert_eq!(got.to_string(), r["expected"].to_string(), "{name}");
        }
    }

    /// AG-293: the turn anchor is read from the record only when `turnStartedAt` is a finite number;
    /// anything else (a string, null, a bool, an object, a non-finite `1e400`, D11) carries no anchor.
    #[test]
    fn a_non_number_turn_anchor_is_omitted() {
        let raw = r#"{"hook_event_name":"Stop","session_id":"d1"}"#;
        let mut scratch = None;
        let input = DevinInput::parse(raw, &mut scratch).unwrap();
        let now = UnixMillis(1_800_000_000_000);
        let anchor = |value: &str| {
            let record = Record::parse(&format!(
                r#"{{"agent":"devin","lastEvent":"working","op":"update","ts":1799999999000,"turnStartedAt":{value}}}"#
            ))
            .unwrap();
            let stop = plan(DevinEventKind::Stop, &input, Some(&record), now).unwrap();
            let end = plan(DevinEventKind::End, &input, Some(&record), now).unwrap();
            assert_eq!(stop.turn_started_at, end.turn_started_at, "{value}");
            stop.turn_started_at
        };
        assert_eq!(anchor("1799999000"), Some(UnixSeconds(1_799_999_000)));
        for bad in [
            r#""1799999000""#,
            "null",
            "true",
            r#"{"s":1}"#,
            "[1]",
            "1e400",
        ] {
            assert_eq!(anchor(bad), None, "{bad}");
        }
    }
}
