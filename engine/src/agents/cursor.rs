//! Cursor (desktop app + `cursor-agent` CLI): reading its hook payload, the state mapping, the owning
//! process and the background-agent ignore markers (`core/cursor.ts`, `cursorHostInvocation` /
//! `cursorModel` in `core/adapter.ts`). READ-ONLY v1: this producer observes and never answers.
//!
//! Why not the Claude pipeline: Cursor's hooks are camelCase events with their own payload
//! (`conversation_id`, `generation_id`, `workspace_roots`, …), and three of its rules have no Claude
//! equivalent: only a PROMPT may create a row, the title is Cursor's own chat name (the FIRST prompt until
//! that exists), and the owning pid is not the hook's parent.
//!
//! PRIVACY: Cursor's payloads carry `user_email`. [`CursorInput`] has no such field, and everything sealed
//! or recorded is built from the allow-listed fields below, so a new personal field upstream cannot leak.

use std::path::Path;

use serde::Deserialize;

use super::Agent;
use super::owner::{Ancestor, argv0, basename, is_app_main_binary};
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::load_config;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{LenientFirstStr, LenientStr, LenientTrue, Present};
use crate::base::jsstr::{js_trim, utf16_prefix};
use crate::base::paths::EnvLookup;
use crate::base::procs::Pid;
use crate::hook::plan::OpPlan;
use crate::hook::{HookEnv, stamp_liveness};
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};
use crate::wire::blob::Status;
use crate::wire::envelope::{Op, Prio};

/// The record pid used when no owner process was found in the hook's ancestry. pid 1 is always alive, so
/// the helper's dead-pid reap never fires on a guess: the row lives by its hooks alone and is retired by
/// the idle nets, like a Claude session whose terminal the helper cannot see. Shared by Devin and
/// Antigravity (`CURSOR_UNKNOWN_OWNER_PID`).
pub const UNKNOWN_OWNER_PID: Pid = Pid(1);

/// How long an "owner not found" verdict stands before a prompt may look again. The ancestor walk is the
/// slow part of this hook, and a chain with no Cursor process in it does not grow one.
pub const OWNER_RETRY_MS: i64 = 600_000;

/// Inside this window a `working` row is not re-sent by another tool event: a turn fires several hooks per
/// tool call, all saying "still working" (also what keeps the hook fast). Shared by Devin.
pub const KEEPALIVE_MS: i64 = 15_000;

/// Background-agent markers older than a day are pruned (on the next background-agent event only).
pub const IGNORED_TTL_MS: u64 = 86_400_000;

/// The fields of a Cursor hook payload this producer reads, all lenient (a wrong type reads as absent)
/// and borrowed from stdin. Field naming has varied across Cursor versions, so both spellings are read
/// where Cursor has used both.
#[derive(Default, Deserialize)]
pub struct CursorInput<'a> {
    #[serde(borrow, default)]
    pub hook_event_name: LenientStr<'a>,
    #[serde(borrow, default, rename = "hookEventName")]
    pub hook_event_name_camel: LenientStr<'a>,
    #[serde(borrow, default)]
    pub prompt: LenientStr<'a>,
    #[serde(borrow, default)]
    pub reason: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub status: LenientStr<'a>,
    #[serde(borrow, default)]
    pub conversation_id: LenientStr<'a>,
    #[serde(borrow, default, rename = "conversationId")]
    pub conversation_id_camel: LenientStr<'a>,
    #[serde(borrow, default)]
    pub session_id: LenientStr<'a>,
    #[serde(borrow, default, rename = "sessionId")]
    pub session_id_camel: LenientStr<'a>,
    #[serde(borrow, default)]
    pub generation_id: LenientStr<'a>,
    #[serde(borrow, default, rename = "generationId")]
    pub generation_id_camel: LenientStr<'a>,
    #[serde(borrow, default)]
    pub workspace_roots: LenientFirstStr<'a>,
    #[serde(borrow, default)]
    pub cwd: LenientStr<'a>,
    #[serde(borrow, default)]
    pub model: LenientStr<'a>,
    #[serde(borrow, default)]
    pub model_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub transcript_path: LenientStr<'a>,
    #[serde(default)]
    pub is_background_agent: LenientTrue,
    #[serde(default)]
    pub cursor_version: Present,
}

/// The prompt is user content: `Debug` says only whether it is there.
impl std::fmt::Debug for CursorInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorInput")
            .field("hook_event_name", &self.hook_event_name.get())
            .field("conversation_id", &self.conversation_id.get())
            .field("session_id", &self.session_id.get())
            .field("prompt", &self.prompt.get().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl<'a> CursorInput<'a> {
    /// Parse hook stdin. Not a JSON object → `None` (the hook exits 0 in silence).
    pub fn parse(stdin: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        crate::base::json::from_object_text(stdin, scratch)
    }

    /// The first workspace root, else `cwd` (both non-empty strings only).
    pub fn cwd(&self) -> Option<&str> {
        self.workspace_roots
            .0
            .non_empty()
            .or_else(|| self.cwd.non_empty())
    }

    /// `generation_id`, else `generationId`.
    pub fn generation(&self) -> Option<&str> {
        self.generation_id
            .non_empty()
            .or_else(|| self.generation_id_camel.non_empty())
    }
}

/// Is this really Cursor calling? `CURSOR_VERSION` in the env, or a `cursor_version` key in the payload,
/// PRESENT counts (even empty or null). ONE definition: it is the predicate the Claude entries stand DOWN
/// on (`cursorHostInvocation`); were this one stricter, a payload could make both entries exit and nobody
/// report the session.
pub fn host_invocation(payload_has_cursor_version: bool, env: &impl EnvLookup) -> bool {
    env("CURSOR_VERSION").is_some() || payload_has_cursor_version
}

/// What a Cursor hook event MEANS to a status row. `Start` is deliberately inert (see [`plan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorEventKind {
    Start,
    Prompt,
    Tool,
    Stop,
    End,
}

impl CursorEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            CursorEventKind::Start => "start",
            CursorEventKind::Prompt => "prompt",
            CursorEventKind::Tool => "tool",
            CursorEventKind::Stop => "stop",
            CursorEventKind::End => "end",
        }
    }

    /// The 11 mapped names (8 are registered; three are mapped but never installed).
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "sessionStart" => CursorEventKind::Start,
            "beforeSubmitPrompt" => CursorEventKind::Prompt,
            "postToolUse"
            | "postToolUseFailure"
            | "afterShellExecution"
            | "afterFileEdit"
            | "afterMCPExecution"
            | "afterAgentThought"
            | "afterAgentResponse" => CursorEventKind::Tool,
            "stop" => CursorEventKind::Stop,
            "sessionEnd" => CursorEventKind::End,
            _ => return None,
        })
    }
}

/// Classify one payload. `hook_event_name` has been absent in some Cursor versions, so a missing name falls
/// back to the payload's shape; a PRESENT but unknown name is final (nothing is guessed into a state).
pub fn event_kind(input: &CursorInput<'_>) -> Option<CursorEventKind> {
    if let Some(name) = input
        .hook_event_name
        .non_empty()
        .or_else(|| input.hook_event_name_camel.non_empty())
    {
        return CursorEventKind::from_name(name);
    }
    if input.prompt.get().is_some() {
        Some(CursorEventKind::Prompt)
    } else if input.reason.get().is_some() {
        Some(CursorEventKind::End)
    } else if input.tool_name.get().is_some() {
        Some(CursorEventKind::Tool)
    } else if input.status.get().is_some() {
        Some(CursorEventKind::Stop)
    } else {
        None
    }
}

/// Every candidate session id, de-duplicated, in KEYING order: `conversation_id` FIRST (Cursor lists it on
/// EVERY event, `session_id` only on sessionStart/sessionEnd), so a new row is keyed by the id every later
/// event of the chat carries. The caller still prefers a candidate that is already tracked.
pub fn session_ids(input: &CursorInput<'_>) -> Vec<SessionId> {
    let mut out: Vec<SessionId> = Vec::new();
    for field in [
        &input.conversation_id,
        &input.conversation_id_camel,
        &input.session_id,
        &input.session_id_camel,
    ] {
        if let Some(id) = field.get().and_then(super::hook_safe_id)
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// Cursor's model id: `model` (on every event), else `model_id`; trimmed, capped at 80 UTF-16 units (it
/// comes off stdin and rides every sealed blob). `None` → the blob omits the key.
pub fn model<'a>(input: &'a CursorInput<'a>) -> Option<std::borrow::Cow<'a, str>> {
    [&input.model, &input.model_id]
        .into_iter()
        .filter_map(|f| f.get().map(js_trim))
        .find(|v| !v.is_empty())
        .map(|v| utf16_prefix(v, 80))
}

/// The macOS app's MAIN executable (helpers deliberately do not match: they may not outlive the turn).
/// New installs are named "Grok Build.app" (seen in the 3.32.25 to 3.36.4 packages); the binary inside is
/// still `Cursor`, and an app that updated itself keeps its old name.
const APP_BUNDLES: [&str; 2] = [
    "/Cursor.app/Contents/MacOS/Cursor",
    "/Grok Build.app/Contents/MacOS/Cursor",
];

/// The background process that runs the app's agents since 3.33, started detached, so no app is above it.
/// Node's `process.title` replaces its whole command line with this bare name: a path or an argument that
/// ends in it is something else. One process for all chats, like the app.
const AGENTS_PROCESS: &str = "grok-agents";

/// `/\/cursor-agent\/versions\/[^/]+\/[^/]+$/`: the CLI's bundled-node layout, as argv[0].
fn is_cli_bundled(exe: &str) -> bool {
    let mut parts = exe.rsplitn(5, '/');
    let (Some(binary), Some(version), Some(versions), Some(dir), Some(_before)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    !binary.is_empty() && !version.is_empty() && versions == "versions" && dir == "cursor-agent"
}

/// Is this process the `cursor-agent` CLI? Judged on the EXECUTABLE only. The CLI also installs itself as
/// plain `agent`; far too generic to trust, so it counts only when it RESOLVES (symlinks followed) into a
/// `cursor-agent` directory.
fn is_cli_process(command: &str, resolve: &impl Fn(&str) -> Option<String>) -> bool {
    let exe = argv0(command);
    let name = basename(exe);
    if name == "cursor-agent" || is_cli_bundled(exe) {
        return true;
    }
    name == "agent" && resolve(exe).is_some_and(|real| real.contains("/cursor-agent/"))
}

/// The desktop app: a macOS bundle path, its background agents process, or (Linux) an executable whose
/// basename is `cursor`/`Cursor`.
fn is_app_process(command: &str) -> bool {
    let exe = argv0(command);
    APP_BUNDLES
        .iter()
        .any(|bundle| is_app_main_binary(command, bundle))
        || exe == AGENTS_PROCESS
        || matches!(basename(exe), "cursor" | "Cursor")
}

/// The process that OWNS this session, out of the hook's ancestor chain (nearest first): the NEAREST
/// `cursor-agent` (it dies with the terminal session: exactly the liveness wanted), else the OUTERMOST
/// desktop-app process (the app itself, not a per-window helper), else `None` (the caller records
/// [`UNKNOWN_OWNER_PID`]). CLI first, so a `cursor-agent` run inside Cursor's own terminal is owned by the
/// CLI. `resolve` (an absolute path → its real path) only ever unlocks the `agent` alias.
pub fn owner_pid(chain: &[Ancestor], resolve: &impl Fn(&str) -> Option<String>) -> Option<Pid> {
    if let Some(cli) = chain.iter().find(|a| {
        a.command
            .as_deref()
            .is_some_and(|c| is_cli_process(c, resolve))
    }) {
        return Some(cli.pid);
    }
    chain
        .iter()
        .rev()
        .find(|a| a.command.as_deref().is_some_and(is_app_process))
        .map(|a| a.pid)
}

/// The real path of an ABSOLUTE argv[0] (a bare `agent` was found through a PATH we cannot see).
pub fn resolve_real_path(path: &str) -> Option<String> {
    if !path.starts_with('/') {
        return None;
    }
    std::fs::canonicalize(path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// What one event does to the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPlan<'a> {
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
    /// Epoch SECONDS: re-stamped by a prompt, else the record's cached anchor.
    pub turn_started_at: Option<UnixSeconds>,
    /// The turn's `generation_id` as the PROMPT stamped it (parked in the record's `turnId`); every
    /// other plan carries the record's forward.
    pub generation: Option<&'a str>,
    /// Set by a `stop` plan only: the generation that stopped (`""` when unknown).
    pub stopped_generation: Option<&'a str>,
}

/// The state mapping, pure:
///
/// ```text
///   beforeSubmitPrompt                  → start (no record yet) / update · working, new turn anchor
///   tool events, row working            → update · working, at most once per KEEPALIVE_MS
///   tool events, row done by a stop     → nothing
///   tool events, row done, NO stop seen → re-arm, unless the event names a different generation
///   stop (completed | aborted | error)  → done      (an aborted turn is still a finished turn)
///   stop for another generation         → nothing
///   sessionEnd                          → end
///   sessionStart, or anything else      → nothing
/// ```
///
/// ONLY A PROMPT CREATES A ROW (sessionStart is no proof anyone asked anything; a tool/stop for an id no
/// prompt opened may be a subagent or an inline edit) and ONLY A PROMPT STARTS A TURN. Cursor runs the
/// after-hooks fire-and-forget and subagents under generations of their own, so events arrive late and
/// from generations no prompt of ours opened: a tool event on a row a STOP finished is dropped (re-arming
/// would leave "working" with no stop to retract it; accepted cost: a stop-hook followup that fires no
/// beforeSubmitPrompt stays "done"); a tool event on a row done WITHOUT a stop (the helper's 30-min idle
/// reap guessed mid-turn) re-arms it, unless it names another generation; a keep-alive never changes the
/// generation; a stop naming another generation is the PREVIOUS turn's and is ignored, while a stop with
/// no generation, or on a row whose prompt carried none, ends the turn.
pub fn plan<'a>(
    kind: CursorEventKind,
    input: &'a CursorInput<'a>,
    record: Option<&'a Record>,
    now: UnixMillis,
) -> Option<CursorPlan<'a>> {
    let generation = input.generation();
    let now_sec = now.to_seconds();
    let working = |turn_started_at, generation| CursorPlan {
        op: Op::Update,
        prio: Prio::Normal,
        status: Status::Working,
        turn_started_at,
        generation,
        stopped_generation: None,
    };
    let Some(record) = record else {
        return (kind == CursorEventKind::Prompt).then_some(CursorPlan {
            op: Op::Start,
            ..working(Some(now_sec), generation)
        });
    };
    let cached_turn = record.turn_started_at();
    let is_done = record.op() == Some(Op::Done) || record.last_event() == Some("done");
    let turn = record.turn_id().filter(|t| !t.is_empty());
    let stop_seen = record.stopped_generation().is_some();
    // The event names a generation, the prompt stamped one, and they differ.
    let foreign = matches!((generation, turn), (Some(g), Some(t)) if g != t);
    match kind {
        CursorEventKind::Prompt => Some(working(Some(now_sec), generation)),
        CursorEventKind::Tool => {
            if is_done {
                return (!stop_seen && !foreign).then(|| working(cached_turn, turn));
            }
            if record.ts().is_some_and(|ts| now.0 - ts.0 < KEEPALIVE_MS) {
                return None;
            }
            Some(working(cached_turn, turn))
        }
        CursorEventKind::Stop => {
            // A second stop for a turn already reported done (and delivered) adds nothing.
            if foreign || (is_done && stop_seen && !record.done_pending()) {
                return None;
            }
            Some(CursorPlan {
                op: Op::Done,
                status: Status::Done,
                stopped_generation: Some(generation.or(turn).unwrap_or("")),
                ..working(cached_turn, turn)
            })
        }
        CursorEventKind::End => Some(CursorPlan {
            op: Op::End,
            status: Status::Done,
            ..working(cached_turn, turn)
        }),
        CursorEventKind::Start => None,
    }
}

/// Park background-agent ids. `is_background_agent` rides sessionStart/sessionEnd only, and rows are
/// created by the PROMPT hook, which does not carry it, so the verdict has to outlive the sessionStart
/// process: one empty 0600 file per id, then a prune of markers older than a day.
pub fn mark_ignored(dir: &Path, ids: &[SessionId], now: UnixMillis) {
    if crate::base::fsx::create_private_dir_all(dir).is_err() {
        return;
    }
    for id in ids {
        // Best effort, like every marker write: the next background event writes it again.
        let _ = fsx::atomic_write(&dir.join(id.as_str()), b"", Some(MODE_OWNER_ONLY));
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let mtime_ms = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok());
        if let Some(mtime) = mtime_ms
            && now.0.saturating_sub(mtime) > i64::try_from(IGNORED_TTL_MS).unwrap_or(i64::MAX)
        {
            fsx::remove_if_present(&entry.path());
        }
    }
}

/// Is any candidate id parked? Existence only: an unpruned old marker still suppresses.
pub fn is_ignored(dir: &Path, ids: &[SessionId]) -> bool {
    ids.iter().any(|id| dir.join(id.as_str()).exists())
}

/// One hook invocation, start to finish (`runCursorHook`). Never prints, never fails. The order of the
/// gates is the contract: host check → stamp → kind/ids → background mark (before pairing) → sessionStart
/// return → pairing → row lookup → foreign-agent guard → plan → ignore check (only for a row about to be
/// created) → owner → frame, record, patch, trace, hand-over.
#[expect(
    clippy::too_many_lines,
    reason = "the gates run in one fixed order (the contract); split up, the order would be spread over helpers"
)]
pub fn run_hook(env: &HookEnv, lookup: &impl EnvLookup, raw: &str) {
    let mut scratch = None;
    let Some(input) = CursorInput::parse(raw, &mut scratch) else {
        return;
    };
    if !host_invocation(input.cursor_version.0, lookup) {
        return;
    }
    let now = env.seams.clock.now();
    // Before every gate below, pairing included: status-cmd reads it to tell "hooks are firing" from
    // "Cursor never loaded them".
    stamp_liveness(env, Agent::Cursor);
    let ids = session_ids(&input);
    let (Some(kind), Some(first_id)) = (event_kind(&input), ids.first()) else {
        return;
    };
    // Cloud/background agents are out of scope; the flag is honoured wherever it appears and remembered
    // for the events of the same session that do not carry it.
    let ignored_dir = env.paths.cursor_ignored_dir();
    if input.is_background_agent.0 {
        mark_ignored(&ignored_dir, &ids, now);
        return;
    }
    if kind == CursorEventKind::Start {
        return; // stamp only
    }
    let Some(config) = load_config(&env.paths) else {
        return; // not paired: inert
    };
    // Re-read the id on EVERY event (the CLI's `/clear` starts a new chat with no sessionStart), and prefer
    // a candidate already tracked so sessionEnd's `session_id` and the others' `conversation_id` meet.
    let sessions_dir = env.paths.sessions_dir();
    let (session, record) = ids
        .iter()
        .find_map(|id| Record::read(&sessions_dir, id).map(|r| (id, Some(r))))
        .unwrap_or((first_id, None));
    // A record another agent kind wrote under the same id is not ours to rewrite.
    if record
        .as_ref()
        .is_some_and(|r| r.agent_literal() != Some(Agent::Cursor.as_str()))
    {
        return;
    }
    let Some(plan) = plan(kind, &input, record.as_ref(), now) else {
        return;
    };
    if record.is_none() && is_ignored(&ignored_dir, &ids) {
        return;
    }
    let machine = env.machine(config.machine_name.as_deref());
    let cwd = input.cwd();
    // Cursor's own chat name, looked up only on a frame going out anyway (a keep-alive or the stop), never
    // on the prompt Cursor waits on. Until then the first prompt, which a later prompt never replaces.
    let chat_title = matches!(kind, CursorEventKind::Tool | CursorEventKind::Stop)
        .then(|| {
            crate::activity::sqlite::cursor_chat_title(
                session.as_str(),
                &crate::activity::sqlite::cursor_state_db(lookup),
            )
        })
        .flatten();
    let title = chat_title
        .or_else(|| record.as_ref().and_then(Record::title).map(str::to_owned))
        .or_else(|| {
            input
                .prompt
                .get()
                .and_then(super::title::display_title_from_user_text)
        });
    let model = model(&input)
        .map(std::borrow::Cow::into_owned)
        .or_else(|| record.as_ref().and_then(Record::model).map(str::to_owned));
    let started_at = record
        .as_ref()
        .and_then(Record::session_started_at)
        .unwrap_or(now);
    let transcript = input
        .transcript_path
        .non_empty()
        .or_else(|| record.as_ref().and_then(Record::transcript))
        .unwrap_or("");
    // The owner is resolved when the row is created, and retried from a prompt while still unknown, but
    // only once the last "not found" is OWNER_RETRY_MS old. Every other event reuses the record's pid.
    let mut pid = record.as_ref().and_then(Record::pid);
    // Every writer stamps whole epoch milliseconds, so the floor never changes a real value.
    let mut owner_checked_at = record
        .as_ref()
        .and_then(Record::owner_checked_at)
        .and_then(UnixMillis::from_js);
    let retry_due = pid == Some(UNKNOWN_OWNER_PID)
        && kind == CursorEventKind::Prompt
        && owner_checked_at.is_none_or(|at| now.0 - at.0 >= OWNER_RETRY_MS);
    if pid.is_none() || retry_due {
        let found = owner_pid(&super::owner::ancestor_chain(env), &resolve_real_path)
            .filter(|p| crate::base::procs::alive(*p))
            .unwrap_or(UNKNOWN_OWNER_PID);
        pid = Some(found);
        owner_checked_at = Some(now);
    }
    let pid = pid.unwrap_or(UNKNOWN_OWNER_PID);
    if pid != UNKNOWN_OWNER_PID {
        owner_checked_at = None;
    }
    let origin_event = input.hook_event_name.non_empty().unwrap_or(kind.as_str());
    // A prompt opens a new turn and so DROPS the stop marker; a stop sets it; the rest carry it forward.
    let stopped_generation = plan.stopped_generation.or_else(|| {
        (kind != CursorEventKind::Prompt)
            .then(|| record.as_ref().and_then(Record::stopped_generation))
            .flatten()
    });
    let frame = super::producer::Frame {
        agent: Agent::Cursor,
        session,
        plan: OpPlan {
            op: plan.op,
            prio: plan.prio,
            status: plan.status,
        },
        record: record.as_ref(),
        cwd,
        hook_event_name: None,
        machine: &machine,
        title: title.as_deref(),
        model: model.as_deref(),
        started_at,
        turn_started_at: plan.turn_started_at,
        turn_id: plan.generation,
        transcript,
        pid,
        origin_event,
        send_event: None,
        outcome: None,
        extra: None,
        proposed_plan: None,
    };
    super::producer::emit(env, &config, &frame, || {
        // The record is rebuilt whole and has no slot for Cursor's own keys: patched on right behind it
        // (read-modify-write; both keys end up last, an absent one is removed).
        if plan.op == Op::End || (stopped_generation.is_none() && owner_checked_at.is_none()) {
            return;
        }
        let Some(mut written) = Record::read(&sessions_dir, session) else {
            return;
        };
        written.patch(&[
            (
                "stoppedGeneration",
                stopped_generation.map_or(FieldValue::Absent, FieldValue::Text),
            ),
            (
                "ownerCheckedAt",
                owner_checked_at.map_or(FieldValue::Absent, |at| FieldValue::Int(at.0)),
            ),
        ]);
        let _ = written.write(&sessions_dir, session);
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::{Value, json};

    pub(crate) fn chain_of(v: &Value) -> Vec<Ancestor> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| Ancestor {
                pid: Pid(u32::try_from(a["pid"].as_u64().unwrap()).unwrap()),
                command: a["command"].as_str().map(str::to_owned),
            })
            .collect()
    }

    pub(crate) fn env_of(v: &Value) -> impl Fn(&str) -> Option<String> + use<> {
        let map = v.as_object().cloned().unwrap_or_default();
        move |k: &str| map.get(k).and_then(Value::as_str).map(str::to_owned)
    }

    pub(crate) fn plan_value(
        op: Op,
        prio: Prio,
        status: Status,
        turn: Option<UnixSeconds>,
        extra: &[(&str, Option<&str>)],
    ) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("op".into(), op.as_str().into());
        o.insert("prio".into(), prio.as_u8().into());
        o.insert("status".into(), status.as_str().into());
        if let Some(t) = turn {
            o.insert("turnStartedAt".into(), t.0.into());
        }
        for (k, v) in extra {
            if let Some(v) = v {
                o.insert((*k).into(), (*v).into());
            }
        }
        Value::Object(o)
    }

    #[test]
    fn cursor_vectors() {
        for r in rows("m5-cursor.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let text = i["input"].to_string();
            let mut scratch = None;
            let parsed = CursorInput::parse(&text, &mut scratch);
            let got = match str_at(&r, "/input/kind") {
                "kind" => json!(event_kind(&parsed.unwrap()).map(CursorEventKind::as_str)),
                "ids" => json!(
                    session_ids(&parsed.unwrap())
                        .iter()
                        .map(SessionId::as_str)
                        .collect::<Vec<_>>()
                ),
                "host" => json!(host_invocation(
                    parsed.unwrap().cursor_version.0,
                    &env_of(&i["env"])
                )),
                "model" => json!(model(&parsed.unwrap()).as_deref()),
                "owner" => {
                    let map = i["resolve"].as_object().cloned().unwrap_or_default();
                    // The pure matcher with an injected resolver (the absolute-only rule is
                    // resolve_real_path's, tested below).
                    let resolve =
                        move |p: &str| map.get(p).and_then(Value::as_str).map(str::to_owned);
                    json!(owner_pid(&chain_of(&i["chain"]), &resolve).map(|p| p.0))
                }
                "plan" => {
                    let input = parsed.unwrap();
                    let record = (!i["record"].is_null())
                        .then(|| Record::parse(&i["record"].to_string()).unwrap());
                    let kind = match str_at(&r, "/input/event") {
                        "prompt" => CursorEventKind::Prompt,
                        "tool" => CursorEventKind::Tool,
                        "stop" => CursorEventKind::Stop,
                        "end" => CursorEventKind::End,
                        _ => CursorEventKind::Start,
                    };
                    let now = UnixMillis(i["now"].as_i64().unwrap());
                    match plan(kind, &input, record.as_ref(), now) {
                        None => Value::Null,
                        Some(p) => plan_value(
                            p.op,
                            p.prio,
                            p.status,
                            p.turn_started_at,
                            &[
                                ("generation", p.generation),
                                ("stoppedGeneration", p.stopped_generation),
                            ],
                        ),
                    }
                }
                other => panic!("unhandled row kind {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    #[test]
    fn the_renamed_app_and_its_agents_process_own_a_chat() {
        let owner = |commands: &[&str]| {
            let chain: Vec<Ancestor> = (10..)
                .zip(commands)
                .map(|(pid, command)| Ancestor {
                    pid: Pid(pid),
                    command: Some((*command).to_owned()),
                })
                .collect();
            owner_pid(&chain, &|_: &str| None).map(|p| p.0)
        };
        let app = "/Applications/Grok Build.app/Contents/MacOS/Cursor";
        assert_eq!(owner(&["/bin/zsh", app]), Some(11));
        assert_eq!(owner(&["/bin/zsh", "grok-agents"]), Some(11));
        assert_eq!(
            owner(&["grok-agents", app]),
            Some(11),
            "the outermost one, as for the app alone"
        );
        assert_eq!(
            owner(&["cursor-agent", "grok-agents"]),
            Some(10),
            "the CLI comes first"
        );
        for other in [
            "vim /Applications/Grok Build.app/Contents/MacOS/Cursor",
            "/Applications/Grok Build.app/Contents/Frameworks/Cursor Helper.app/Contents/MacOS/Cursor Helper",
            "/Applications/Grok Bot.app/Contents/MacOS/Grok Bot",
            "/Users/me/.local/bin/grok",
            "/tmp/grok-agents",
            "tail grok-agents",
            "grok-agents-x",
        ] {
            assert_eq!(owner(&[other]), None, "{other}");
        }
    }

    #[test]
    fn only_an_absolute_argv0_is_resolved() {
        assert_eq!(resolve_real_path("agent"), None);
        assert_eq!(resolve_real_path("/definitely/not/here/agent"), None);
        assert!(resolve_real_path("/").is_some());
    }

    #[test]
    fn ignore_markers_suppress_and_prune() {
        let dir = crate::base::fsx::testdir::TestDir::new("cursorign");
        let d = dir.path().join("cursor-ignored");
        let ids = [
            SessionId::parse("c1").unwrap(),
            SessionId::parse("s1").unwrap(),
        ];
        assert!(!is_ignored(&d, &ids));
        mark_ignored(&d, &ids[1..], UnixMillis(0));
        assert_eq!(std::fs::read(d.join("s1")).unwrap(), b"");
        assert!(is_ignored(&d, &ids), "any candidate id counts");
        let far_future = UnixMillis(4_000_000_000_000);
        mark_ignored(&d, &ids[..1], far_future);
        assert!(
            !d.join("s1").exists() && !d.join("c1").exists(),
            "older than a day: pruned"
        );
    }

    #[test]
    fn ledger_agent_cursor_vectors() {
        for r in rows("ledger-agent-cursor.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let (func, _) = name.split_once('/').unwrap();
            let got = match func {
                "cursorEventKind" => {
                    let text = i.to_string();
                    let mut scratch = None;
                    let input = CursorInput::parse(&text, &mut scratch).unwrap();
                    json!(event_kind(&input).map(CursorEventKind::as_str))
                }
                "cursorSessionIds" => {
                    let text = i.to_string();
                    let mut scratch = None;
                    let input = CursorInput::parse(&text, &mut scratch).unwrap();
                    json!(
                        session_ids(&input)
                            .iter()
                            .map(SessionId::as_str)
                            .collect::<Vec<_>>()
                    )
                }
                "cursorModel" => {
                    let text = i.to_string();
                    let mut scratch = None;
                    let input = CursorInput::parse(&text, &mut scratch).unwrap();
                    json!(model(&input).as_deref())
                }
                "cursorOwnerPid" => {
                    let map = i["realpaths"].as_object().unwrap();
                    let resolve = |p: &str| map.get(p).and_then(Value::as_str).map(str::to_owned);
                    json!(owner_pid(&chain_of(&i["chain"]), &resolve).map(|p| p.0))
                }
                "planCursor" => {
                    let text = i["input"].to_string();
                    let mut scratch = None;
                    let input = CursorInput::parse(&text, &mut scratch).unwrap();
                    let record = (!i["record"].is_null())
                        .then(|| Record::parse(&i["record"].to_string()).unwrap());
                    let kind = match str_at(i, "/kind") {
                        "prompt" => CursorEventKind::Prompt,
                        "tool" => CursorEventKind::Tool,
                        "stop" => CursorEventKind::Stop,
                        "end" => CursorEventKind::End,
                        "start" => CursorEventKind::Start,
                        other => panic!("unhandled kind {other}"),
                    };
                    let now = UnixMillis(i["now"].as_i64().unwrap());
                    match plan(kind, &input, record.as_ref(), now) {
                        None => Value::Null,
                        Some(p) => plan_value(
                            p.op,
                            p.prio,
                            p.status,
                            p.turn_started_at,
                            &[
                                ("generation", p.generation),
                                ("stoppedGeneration", p.stopped_generation),
                            ],
                        ),
                    }
                }
                "shouldRepairTitle" => {
                    let record = Record::parse(&i["record"].to_string()).unwrap();
                    let now = UnixMillis(i["now"].as_i64().unwrap());
                    json!(crate::helper::nets::title_repair::should_repair_title(
                        &record, now
                    ))
                }
                other => panic!("unhandled function {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
