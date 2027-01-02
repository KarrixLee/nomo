//! Antigravity (desktop app/IDE + `agy` CLI) status hook: reading its payload, the state mapping, the
//! owning process, the phone Stop flag and the exact answer lines (`core/antigravity.ts`,
//! `antigravityModel` in `core/adapter.ts`).
//!
//! THE CONTRACT WITH ANTIGRAVITY: observe only, with TWO exceptions, both the phone's. Antigravity's hook
//! output CAN steer it, so this process writes to stdout at most once per run, and only on the wrapper's
//! synchronous runs: [`TERMINATE_LINE`] on a `PostInvocation` that consumed a phone Stop flag, and a phone
//! REPLY ([`inject_line`] on a `PreInvocation`, [`CONTINUE_LINE`] on a Stop). Every other `{}` is printed by
//! plugin/scripts/antigravity-hook.sh, which re-validates whatever we print against exactly those shapes,
//! so the bytes (no spaces, this key order) are the contract. On a synchronous run with nothing to say, an
//! EMPTY line goes out as soon as that is known (before the title read and the POST): the wrapper reads
//! ONE line and returns, so Antigravity never waits on the network.
//!
//! PHONE STOP (verified agy 1.4.8): the helper stamps `<sessions>/<conv>.agy-interrupt`. `PostInvocation`,
//! after EVERY model call, answering `{"terminationBehavior":"terminate"}` ends the turn there; the flag is
//! consumed and the row reported done at once. Signals are never used: SIGINT makes `agy` EXIT.
//!
//! THE EVENTS (antigravity.google/docs/hooks): none names itself on stdin, so the installer passes the event
//! as argv. PreInvocation/PostInvocation fire around EACH MODEL CALL (many per turn): `PreInvocation` starts a
//! turn only on a row that is not already working, `PostInvocation` is a keep-alive, never "done". Stop ends
//! the turn. A user interrupt can skip `PostInvocation` and possibly Stop; the helper's idle nets settle it.
//!
//! PRIVACY: everything sealed or recorded is built from the allow-listed fields below; `toolCall.args`
//! (file contents, commands) is never read here.

use serde::{Deserialize, Serialize};

use super::super::owner::{Ancestor, argv0, basename, is_app_main_binary};
use super::inbox;
use crate::agents::Agent;
use crate::agents::cursor::UNKNOWN_OWNER_PID;
use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::config::load_config;
use crate::base::json::{LenientFirstStr, LenientStr, Present, to_js_json};
use crate::base::jsstr::{js_trim, utf16_prefix};
use crate::base::paths::EnvLookup;
use crate::base::procs::{self, Pid};
use crate::hook::plan::OpPlan;
use crate::hook::{HookEnv, stamp_liveness};
use crate::session::ConversationId;
use crate::session::SessionId;
use crate::session::marker::{InterruptFlag, clear_interrupt_flag, interrupt_flag_set};
use crate::session::marker::{Receipt, write_nudge, write_receipt};
use crate::session::record::Record;
use crate::wire::blob::Status;
use crate::wire::envelope::{Op, Prio};

/// The `PostInvocation` reply that ends the turn after the current model call.
pub const TERMINATE_LINE: &str = r#"{"terminationBehavior":"terminate"}"#;
/// What the agent is told when a Stop continues for a queued phone message (which follows as a real user
/// message on the next model call).
pub const REPLY_NUDGE: &str =
    "The user just sent a new message from their phone. It follows as the next user message.";
/// The Stop answer that keeps the turn going for a queued phone message.
pub const CONTINUE_LINE: &str = r#"{"decision":"continue","reason":"The user just sent a new message from their phone. It follows as the next user message."}"#;
/// What a tool denied because of the phone's Stop tells the agent.
pub const STOP_REASON: &str = "Stopped from phone";
/// Inside this window a still-working row is not re-sent (`PreInvocation`, `PostInvocation` and `PostToolUse`
/// all fire many times per turn).
pub const KEEPALIVE_MS: i64 = 15_000;

/// The fields of an Antigravity payload the hooks read (lenient, borrowed). The shape-only keys are read
/// for presence: the event is guessed from them only for a hand run with no argv.
#[derive(Default, Deserialize)]
pub struct AgyInput<'a> {
    #[serde(borrow, default, rename = "conversationId")]
    pub conversation_id: LenientStr<'a>,
    #[serde(borrow, default, rename = "workspacePaths")]
    pub workspace_paths: LenientFirstStr<'a>,
    #[serde(borrow, default, rename = "transcriptPath")]
    pub transcript_path: LenientStr<'a>,
    #[serde(borrow, default, rename = "artifactDirectoryPath")]
    pub artifact_directory_path: LenientStr<'a>,
    #[serde(borrow, default, rename = "modelName")]
    pub model_name: LenientStr<'a>,
    /// The raw `toolCall`, `Some` whenever the key is present (`null` included: `"toolCall" in input`).
    #[serde(
        borrow,
        default,
        rename = "toolCall",
        deserialize_with = "raw_even_null"
    )]
    pub tool_call: Option<&'a serde_json::value::RawValue>,
    #[serde(default, rename = "terminationReason")]
    pub termination_reason: Present,
    #[serde(default, rename = "executionNum")]
    pub execution_num: Present,
    #[serde(default, rename = "fullyIdle")]
    pub fully_idle: Present,
    #[serde(default, rename = "invocationNum")]
    pub invocation_num: Present,
}

/// A present key's raw JSON, `null` included (a plain `Option` would read `null` as absent).
fn raw_even_null<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<&'de serde_json::value::RawValue>, D::Error> {
    <&serde_json::value::RawValue>::deserialize(d).map(Some)
}

impl std::fmt::Debug for AgyInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgyInput")
            .field("conversation_id", &self.conversation_id.get())
            .field("tool_call", &self.tool_call.map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl<'a> AgyInput<'a> {
    /// Parse hook stdin. Not a JSON object → `None`.
    pub fn parse(stdin: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        crate::base::json::from_object_text(stdin, scratch)
    }

    /// `conversationId` when it has the conservative shape (it becomes a file name).
    pub fn session(&self) -> Option<SessionId> {
        self.conversation_id
            .get()
            .and_then(super::super::hook_safe_id)
    }

    /// The first workspace as a filesystem path: a `file://` URI is decoded, anything else non-absolute is
    /// dropped rather than guessed at.
    pub fn cwd(&self) -> Option<String> {
        let first = self.workspace_paths.0.non_empty()?;
        if first.starts_with("file://") {
            return file_url_path(first);
        }
        first.starts_with('/').then(|| first.to_owned())
    }

    /// Antigravity's model id (`modelName`, on every event): trimmed, capped at 80 UTF-16 units.
    pub fn model(&self) -> Option<std::borrow::Cow<'_, str>> {
        self.model_name
            .get()
            .map(js_trim)
            .filter(|v| !v.is_empty())
            .map(|v| utf16_prefix(v, 80))
    }
}

/// `decodeURIComponent(new URL(uri).pathname)` for a `file://` URI, `None` where either would throw. The
/// WHATWG parser's file-scheme path handling, reduced to what changes the decoded path: tabs and newlines
/// are dropped, the host ends at `/`, `\`, `?` or `#` (`localhost` or a valid host is discarded; a host
/// with a forbidden character throws), the path ends at `?`/`#`, `\` is a separator, dot segments
/// (including `%2e` spellings) are resolved, and `%XX` is decoded to UTF-8 (a stray `%` or invalid UTF-8
/// throws). ponytail: a non-ASCII (IDNA) host is refused instead of being converted; Windows drive-letter
/// hosts are not special-cased. Both are out of reach of a real workspace path on macOS/Linux.
pub fn file_url_path(uri: &str) -> Option<String> {
    let cleaned: String = uri
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let rest = cleaned.strip_prefix("file://")?;
    let host_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let host = rest.get(..host_end)?;
    if !valid_host(host) {
        return None;
    }
    let after_host = rest.get(host_end..)?;
    let path_end = after_host.find(['?', '#']).unwrap_or(after_host.len());
    let raw_path = after_host.get(..path_end)?;
    let mut segments: Vec<&str> = Vec::new();
    let parts: Vec<&str> = if raw_path.is_empty() {
        vec![""]
    } else {
        raw_path.get(1..).unwrap_or("").split(['/', '\\']).collect()
    };
    let last = parts.len().saturating_sub(1);
    for (i, part) in parts.iter().enumerate() {
        let lower = part.to_ascii_lowercase();
        let single = matches!(lower.as_str(), "." | "%2e");
        let double = matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if double {
            segments.pop();
        }
        if single || double {
            if i == last {
                segments.push("");
            }
            continue;
        }
        segments.push(part);
    }
    let pathname = format!("/{}", segments.join("/"));
    percent_decode_utf8(&pathname)
}

/// A host the URL parser accepts: empty, `localhost`, a bracketed IPv6 address, or ASCII with no forbidden
/// host code point.
fn valid_host(host: &str) -> bool {
    if host.is_empty() {
        return true;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return !inner.is_empty()
            && inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    host.is_ascii()
        && !host.bytes().any(|b| {
            b <= 0x20
                || b == 0x7f
                || matches!(
                    b,
                    b'#' | b'%'
                        | b'/'
                        | b':'
                        | b'<'
                        | b'>'
                        | b'?'
                        | b'@'
                        | b'['
                        | b'\\'
                        | b']'
                        | b'^'
                        | b'|'
                )
        })
}

/// `decodeURIComponent`: every `%XX` decoded, the bytes read as UTF-8; a malformed escape or invalid UTF-8
/// throws (`None`).
fn percent_decode_utf8(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What an Antigravity event means to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyEventKind {
    Start,
    Turn,
    Beat,
    Stop,
}

impl AgyEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            AgyEventKind::Start => "start",
            AgyEventKind::Turn => "turn",
            AgyEventKind::Beat => "beat",
            AgyEventKind::Stop => "stop",
        }
    }

    /// The status events the installer registers (`PreToolUse` is the approval hook's).
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "SessionStart" => AgyEventKind::Start,
            "PreInvocation" => AgyEventKind::Turn,
            "PostInvocation" | "PostToolUse" => AgyEventKind::Beat,
            "Stop" => AgyEventKind::Stop,
            _ => return None,
        })
    }
}

/// The event, from argv (authoritative) or, for a hand run or an older install, the payload's shape. A
/// shape that could be either side of a model call reads as a keep-alive: it never creates a row or ends a
/// turn by guesswork.
pub fn event_kind(arg: Option<&str>, input: &AgyInput<'_>) -> Option<AgyEventKind> {
    if let Some(name) = arg.filter(|a| !a.is_empty()) {
        return AgyEventKind::from_name(name);
    }
    if input.termination_reason.0 || input.execution_num.0 || input.fully_idle.0 {
        Some(AgyEventKind::Stop)
    } else if input.tool_call.is_some() || input.invocation_num.0 {
        Some(AgyEventKind::Beat)
    } else {
        None
    }
}

/// The macOS app's main executable.
const APP_BUNDLE: &str = "/Antigravity.app/Contents/MacOS/Antigravity";

/// The process that OWNS the conversation, out of the hook's ancestor chain (nearest first): the nearest
/// `agy` CLI, else the OUTERMOST Antigravity app main executable, else `None`. On the executable only.
pub fn owner_pid(chain: &[Ancestor]) -> Option<Pid> {
    if let Some(cli) = chain.iter().find(|a| {
        a.command
            .as_deref()
            .is_some_and(|c| basename(argv0(c)) == "agy")
    }) {
        return Some(cli.pid);
    }
    chain
        .iter()
        .rev()
        .find(|a| {
            a.command.as_deref().is_some_and(|c| {
                is_app_main_binary(c, APP_BUNDLE) || basename(argv0(c)) == "antigravity"
            })
        })
        .map(|a| a.pid)
}

/// The process that RAN the hook: antigravity-hook.sh exports its own `$PPID` as `NOMO_HOOK_PPID` before
/// run.sh adds layers. Under `agy` it IS the agy process; under the desktop app a helper that dies when the
/// app quits. Either way its death means the conversation's host is gone. `None` when absent, malformed
/// (`^[0-9]{1,10}$`), pid ≤ 1, or not alive.
pub fn hook_parent(env: &impl EnvLookup, alive: &impl Fn(Pid) -> bool) -> Option<Pid> {
    let raw = env("NOMO_HOOK_PPID")?;
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pid = raw.parse::<u64>().ok()?;
    let pid = Pid(u32::try_from(pid).ok()?);
    (pid.0 > 1 && alive(pid)).then_some(pid)
}

/// The production liveness check for [`hook_parent`].
pub fn pid_alive(pid: Pid) -> bool {
    procs::alive(pid)
}

/// What one event does to the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgyPlan {
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
    /// Epoch SECONDS: re-stamped when a turn opens, else the record's cached anchor.
    pub turn_started_at: Option<UnixSeconds>,
}

impl AgyPlan {
    pub const fn working(turn_started_at: Option<UnixSeconds>) -> Self {
        AgyPlan {
            op: Op::Update,
            prio: Prio::Normal,
            status: Status::Working,
            turn_started_at,
        }
    }
}

/// The state mapping, pure:
///
/// ```text
///   PreInvocation, no row               → start · working (only this event creates a row)
///   PreInvocation, row done             → update · working, new turn anchor
///   Pre/PostInvocation / PostToolUse,
///     row working                       → update · working, at most once per KEEPALIVE_MS
///   PostInvocation / PostToolUse, done  → nothing (a straggler; the next PreInvocation re-arms)
///   Stop                                → done (fullyIdle or not: the turn is over either way)
///   SessionStart, anything else         → nothing (opening a chat is not a turn)
/// ```
pub fn plan(kind: AgyEventKind, record: Option<&Record>, now: UnixMillis) -> Option<AgyPlan> {
    let now_sec = now.to_seconds();
    let Some(record) = record else {
        return (kind == AgyEventKind::Turn).then_some(AgyPlan {
            op: Op::Start,
            ..AgyPlan::working(Some(now_sec))
        });
    };
    let cached_turn = record.turn_started_at();
    let is_done = record.op() == Some(Op::Done) || record.last_event() == Some("done");
    match kind {
        AgyEventKind::Turn | AgyEventKind::Beat => {
            if is_done {
                return (kind == AgyEventKind::Turn).then_some(AgyPlan::working(Some(now_sec)));
            }
            if record.ts().is_some_and(|ts| now.0 - ts.0 < KEEPALIVE_MS) {
                return None;
            }
            Some(AgyPlan::working(cached_turn))
        }
        // A second Stop for a turn already reported done (and delivered) adds nothing.
        AgyEventKind::Stop => (!is_done || record.done_pending()).then_some(AgyPlan {
            op: Op::Done,
            status: Status::Done,
            ..AgyPlan::working(cached_turn)
        }),
        AgyEventKind::Start => None,
    }
}

#[derive(Serialize)]
struct Inject<'a> {
    #[serde(rename = "injectSteps")]
    inject_steps: Vec<UserMessage<'a>>,
}

#[derive(Serialize)]
struct UserMessage<'a> {
    #[serde(rename = "userMessage")]
    user_message: &'a str,
}

/// `{"injectSteps":[{"userMessage":"…"},…]}`: every queued phone message as a user message at this step,
/// escaped exactly as `JSON.stringify` escapes (non-ASCII and U+2028 raw).
///
/// # Errors
///
/// Only if serialisation fails (strings always serialise).
pub fn inject_line<'a>(
    texts: impl IntoIterator<Item = &'a str>,
) -> Result<String, crate::base::json::JsonError> {
    to_js_json(&Inject {
        inject_steps: texts
            .into_iter()
            .map(|user_message| UserMessage { user_message })
            .collect(),
    })
}

/// A Stop not acted on within an hour is dropped, so a flag a crashed session left can never end a much
/// later turn (Claude Code's limit; a Stop pressed during a long build must not be dropped silently).
pub fn stop_requested(
    sessions_dir: &std::path::Path,
    session_id: &SessionId,
    now: UnixMillis,
) -> bool {
    interrupt_flag_set(sessions_dir, session_id, now, InterruptFlag::Antigravity)
}

pub fn clear_stop(sessions_dir: &std::path::Path, session_id: &SessionId) {
    clear_interrupt_flag(sessions_dir, session_id, InterruptFlag::Antigravity);
}

/// Delete Antigravity stop flags past their age (any conversation): a stale one would keep every
/// `PostInvocation` on the wrapper's slow path for good. Run on that slow path only.
pub fn prune_stale_stops(sessions_dir: &std::path::Path, now: UnixMillis) {
    let suffix = InterruptFlag::Antigravity.suffix();
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_suffix(suffix))
            .and_then(SessionId::parse)
        else {
            continue;
        };
        if !stop_requested(sessions_dir, &id, now) {
            clear_stop(sessions_dir, &id);
        }
    }
}

/// Which Antigravity surface a conversation lives in, from its transcript / artifact path: the `agy` CLI
/// writes under `~/.gemini/antigravity-cli/brain/`, the desktop app under `~/.gemini/antigravity/brain/`.
/// Matched as a path segment (the hook may run with a different HOME than Antigravity itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Cli,
    App,
}

impl Surface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Surface::Cli => "cli",
            Surface::App => "app",
        }
    }

    pub fn of(path: Option<&str>) -> Option<Surface> {
        let path = path?;
        if path.contains("/.gemini/antigravity-cli/brain/") {
            Some(Surface::Cli)
        } else if path.contains("/.gemini/antigravity/brain/") {
            Some(Surface::App)
        } else {
            None
        }
    }
}

/// First-prompt fallback for a conversation the database has not titled yet: the transcript's first line
/// is `{"type":"USER_INPUT","content":"<USER_REQUEST>\n…\n</USER_REQUEST>…"}`. Only a transcript inside a
/// known data dir is read, and only its first 16 KB.
pub fn first_prompt(transcript_path: Option<&str>, env: &impl EnvLookup) -> Option<String> {
    #[derive(Deserialize)]
    struct Line<'a> {
        #[serde(borrow, default, rename = "type")]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        content: LenientStr<'a>,
    }
    crate::activity::sqlite::antigravity_data_dir_for(transcript_path, env)?;
    let head =
        crate::base::fsx::read_prefix(std::path::Path::new(transcript_path?), 16_384).ok()?;
    let first = head.split('\n').next().unwrap_or("");
    let mut scratch = None;
    let line = crate::base::json::from_json_text::<Line<'_>>(first, &mut scratch)?;
    if line.kind.get() != Some("USER_INPUT") {
        return None;
    }
    let content = line.content.get()?;
    let inner = content
        .split_once("<USER_REQUEST>")
        .and_then(|(_, rest)| rest.split_once("</USER_REQUEST>"))
        .map_or(content, |(inner, _)| inner);
    super::super::title::display_title_from_user_text(inner)
}

#[derive(Serialize)]
struct ReplyTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<usize>,
}

/// The run's ONE stdout line on a synchronous run: the answer, or (release) an empty line once it is known
/// there is none. The wrapper stops waiting at the first line; the rest of the run goes on behind it.
struct Answer<'o, W: std::io::Write> {
    out: &'o mut W,
    sync: bool,
    answered: bool,
}

impl<W: std::io::Write> Answer<'_, W> {
    fn say(&mut self, line: &str) {
        self.answered = true;
        // Flushed at once (the wrapper is waiting); a gone reader is nothing to act on.
        crate::hook::interrupt::write_interrupt_line(self.out, line);
    }

    fn release(&mut self) {
        if self.sync && !self.answered {
            self.say("");
        }
    }
}

/// One hook invocation (`runAntigravityHook`). `event` is argv (Antigravity's payload names no event);
/// `sync` is `NOMO_AGY_SYNC=1`, the wrapper's foreground run whose stdout Antigravity reads. Prints at most
/// one line, only on a sync run. Never fails.
#[expect(
    clippy::too_many_lines,
    reason = "the gates and the reply handling run in one fixed order (the contract), kept in one place"
)]
pub fn run_hook(
    env: &HookEnv,
    lookup: &impl EnvLookup,
    raw: &str,
    event: Option<&str>,
    sync: bool,
    out: &mut impl std::io::Write,
) {
    let mut scratch = None;
    let Some(input) = AgyInput::parse(raw, &mut scratch) else {
        return;
    };
    let Some(session) = input.session() else {
        return;
    };
    let Some(conv) = ConversationId::parse(session.as_str()) else {
        return;
    };
    let now = env.seams.clock.now();
    // Liveness stamp before every gate below (pairing included).
    stamp_liveness(env, Agent::Antigravity);
    let Some(mut kind) = event_kind(event, &input).filter(|k| *k != AgyEventKind::Start) else {
        return;
    };
    let dir = env.paths.sessions_dir();
    let mut answer = Answer {
        out,
        sync,
        answered: false,
    };
    let trace_reply = |result: &'static str, count: Option<usize>| {
        env.trace.write(
            env.seams.clock.now(),
            &ReplyTrace {
                event: "reply",
                session_id: session.as_str(),
                agent: Agent::Antigravity.as_str(),
                result,
                count,
            },
        );
    };
    if event == Some("PostInvocation") && sync {
        prune_stale_stops(&dir, now);
    }
    // Read before the Stop branch below clears it: a phone Stop beats a phone reply in the same hook.
    let stop_pending_at_stop =
        sync && kind == AgyEventKind::Stop && stop_requested(&dir, &session, now);
    // PHONE STOP, before pairing and the network: consume the flag, end the turn, report it done.
    if event == Some("PostInvocation") && sync && stop_requested(&dir, &session, now) {
        clear_stop(&dir, &session);
        answer.say(TERMINATE_LINE);
        env.trace.write(
            env.seams.clock.now(),
            &ReplyTrace {
                event: "interrupt",
                session_id: session.as_str(),
                agent: Agent::Antigravity.as_str(),
                result: "terminated",
                count: None,
            },
        );
        kind = AgyEventKind::Stop;
    } else if kind == AgyEventKind::Stop {
        clear_stop(&dir, &session); // the turn ended on its own: the stop is moot
    }
    let Some(config) = load_config(&env.paths) else {
        return; // not paired: inert
    };
    let record = Record::read(&dir, &session);
    if record
        .as_ref()
        .is_some_and(|r| r.agent_literal() != Some(Agent::Antigravity.as_str()))
    {
        return;
    }
    let record_done = record
        .as_ref()
        .is_some_and(|r| r.op() == Some(Op::Done) || r.last_event() == Some("done"));
    // A new turn (first model call over a finished row) must never be stopped by the last one's flag.
    if kind == AgyEventKind::Turn && record_done {
        clear_stop(&dir, &session);
    }
    // PHONE REPLIES, only on the wrapper's synchronous runs (a detached run must never consume a message
    // it cannot hand over). PreInvocation injects every queued message, unless a phone Stop is pending
    // (never feed a turn being terminated); a Stop with a message that arrived during the last step
    // continues, at most once per nudge window.
    let mut replies_changed = false;
    if sync && event == Some("PreInvocation") {
        inbox::prune_stale_replies(&dir, inbox::real_now_ms());
        if !stop_requested(&dir, &session, now) {
            let replies = inbox::take_replies(&dir, &conv);
            if !replies.is_empty() {
                if let Ok(line) = inject_line(replies.iter().map(|r| r.text.as_str())) {
                    answer.say(&line);
                }
                for r in &replies {
                    // Only once handed over. A failed write leaves the `q`: the phone re-sends.
                    let _ = write_receipt(&dir, &conv, &r.mid, Receipt::Delivered);
                }
                inbox::clear_nudge(&dir, &conv);
                trace_reply("injected", Some(replies.len()));
                replies_changed = true;
            }
        }
    } else if sync
        && event == Some("Stop")
        && kind == AgyEventKind::Stop
        && !stop_pending_at_stop
        // a row already done = a phone Stop just terminated this turn (its PostInvocation ate the flag)
        && !record_done
        && inbox::has_queued_replies(&dir, &conv)
        && !inbox::nudged_recently(&dir, &conv, now)
    {
        let _ = write_nudge(&dir, &conv, now);
        answer.say(CONTINUE_LINE);
        trace_reply("continued", None);
        kind = AgyEventKind::Beat; // the turn goes on
    }
    answer.release();
    // A run Nomo resumed from a phone reply reached its first model call: its messages are now `r`.
    if event == Some("PreInvocation") && inbox::confirm_resume(&dir, &conv) {
        replies_changed = true;
    }
    // A delivery receipt must reach the phone now, not after the keep-alive throttle.
    let Some(plan) = plan(kind, record.as_ref(), now).or_else(|| {
        replies_changed.then(|| AgyPlan::working(record.as_ref().and_then(Record::turn_started_at)))
    }) else {
        return;
    };
    let machine = env.machine(config.machine_name.as_deref());
    let cwd = input.cwd();
    let transcript = input
        .transcript_path
        .non_empty()
        .or_else(|| record.as_ref().and_then(Record::transcript))
        .unwrap_or("");
    let transcript_opt = Some(transcript).filter(|t| !t.is_empty());
    // Antigravity's own title (there once the first turn completes), else what the row had, else the first
    // prompt off the transcript, else the folder's name. A row still titled with the folder keeps looking.
    let folder_name = cwd
        .as_deref()
        .map(crate::base::paths::node::basename)
        .filter(|n| !n.is_empty());
    let record_title = record
        .as_ref()
        .and_then(Record::title)
        .filter(|t| !t.is_empty());
    let kept = record_title.filter(|t| Some(*t) != folder_name);
    let title =
        crate::activity::sqlite::antigravity_chat_title(session.as_str(), transcript_opt, lookup)
            .or_else(|| kept.map(str::to_owned))
            .or_else(|| first_prompt(transcript_opt, lookup))
            .or_else(|| record_title.map(str::to_owned))
            .or_else(|| folder_name.map(str::to_owned));
    let model = input
        .model()
        .map(std::borrow::Cow::into_owned)
        .or_else(|| record.as_ref().and_then(Record::model).map(str::to_owned));
    let started_at = record
        .as_ref()
        .and_then(Record::session_started_at)
        .unwrap_or(now);
    // Looked up once, when the row is created. A dead owner is replaced by the live hook parent: the
    // conversation was resumed in a new process (`agy --conversation`, from the terminal or a phone reply).
    let mut pid = record.as_ref().and_then(Record::pid);
    if let Some(p) = pid
        && p != UNKNOWN_OWNER_PID
        && !pid_alive(p)
        && let Some(parent) = hook_parent(lookup, &pid_alive)
    {
        pid = Some(parent);
    }
    let pid = pid.unwrap_or_else(|| {
        hook_parent(lookup, &pid_alive)
            .or_else(|| owner_pid(&super::super::owner::ancestor_chain(env)))
            .filter(|p| pid_alive(*p))
            .unwrap_or(UNKNOWN_OWNER_PID)
    });
    // APPEND-LAST blob keys: where the conversation lives (the phone offers Reply on an idle `agy` CLI
    // row) and the reply receipts. Both omitted when there is nothing.
    let mut extra = crate::base::json::JsonObject::new();
    if let Some(surface) =
        Surface::of(transcript_opt).or_else(|| Surface::of(input.artifact_directory_path.get()))
    {
        crate::base::json::set_key(&mut extra, "surface", surface.as_str().into());
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the real clock in whole epoch milliseconds"
    )]
    let real_now = UnixMillis(inbox::real_now_ms() as i64);
    let receipts = inbox::read_receipts(&dir, &conv, real_now);
    if !receipts.is_empty() {
        let mut map = crate::base::json::JsonObject::new();
        for (mid, r) in &receipts {
            // A mid is open-ended (an all-digit one is an array index): placed as a JS object places it.
            crate::base::json::set_key(&mut map, mid.as_str(), r.letter().into());
        }
        crate::base::json::set_key(&mut extra, "replies", serde_json::Value::Object(map));
    }
    let origin_event = event.unwrap_or(kind.as_str());
    let frame = super::super::producer::Frame {
        agent: Agent::Antigravity,
        session: &session,
        plan: OpPlan {
            op: plan.op,
            prio: plan.prio,
            status: plan.status,
        },
        record: record.as_ref(),
        cwd: cwd.as_deref(),
        hook_event_name: None,
        machine: &machine,
        title: title.as_deref(),
        model: model.as_deref(),
        started_at,
        turn_started_at: plan.turn_started_at,
        turn_id: None,
        transcript,
        pid,
        origin_event,
        send_event: None,
        outcome: None,
        extra: (!extra.is_empty()).then_some(&extra),
        proposed_plan: None,
    };
    super::super::producer::emit(env, &config, &frame, || {});
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::cursor::tests::{chain_of, plan_value};
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::{Value, json};

    #[test]
    fn agy_hook_vectors() {
        for r in rows("m5-agy-hook.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let text = i["input"].to_string();
            let mut scratch = None;
            let parsed = AgyInput::parse(&text, &mut scratch);
            let got = match str_at(&r, "/input/kind") {
                "lines" => {
                    let inject: Vec<String> = i["texts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| {
                            inject_line(t.as_array().unwrap().iter().map(|s| s.as_str().unwrap()))
                                .unwrap()
                        })
                        .collect();
                    json!({
                        "terminate": TERMINATE_LINE, "continue": CONTINUE_LINE, "inject": inject,
                        "fallback": super::super::approval::FALLBACK_LINE,
                        "stopDeny": super::super::approval::STOP_DENY_LINE,
                    })
                }
                "kind" => {
                    json!(event_kind(i["arg"].as_str(), &parsed.unwrap()).map(AgyEventKind::as_str))
                }
                "id" => json!(parsed.unwrap().session().map(|s| s.as_str().to_owned())),
                "cwd" => json!(parsed.unwrap().cwd()),
                "owner" => json!(owner_pid(&chain_of(&i["chain"])).map(|p| p.0)),
                "parent" => {
                    let alive: Vec<u64> = i["alive"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap())
                        .collect();
                    let env = crate::agents::cursor::tests::env_of(&i["env"]);
                    json!(hook_parent(&env, &|p: Pid| alive.contains(&u64::from(p.0))).map(|p| p.0))
                }
                "plan" => {
                    let record = (!i["record"].is_null())
                        .then(|| Record::parse(&i["record"].to_string()).unwrap());
                    let kind = match str_at(&r, "/input/event") {
                        "turn" => AgyEventKind::Turn,
                        "beat" => AgyEventKind::Beat,
                        "stop" => AgyEventKind::Stop,
                        _ => AgyEventKind::Start,
                    };
                    match plan(
                        kind,
                        record.as_ref(),
                        UnixMillis(i["now"].as_i64().unwrap()),
                    ) {
                        None => Value::Null,
                        Some(p) => plan_value(p.op, p.prio, p.status, p.turn_started_at, &[]),
                    }
                }
                "model" => json!(parsed.unwrap().model().as_deref()),
                "surface" => json!(Surface::of(i["path"].as_str()).map(Surface::as_str)),
                other => panic!("unhandled row kind {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }

    #[test]
    fn ledger_agent_antigravity_vectors() {
        for r in rows("ledger-agent-antigravity.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let (func, _) = name.split_once('/').unwrap();
            let got = match func {
                "planAntigravity" => {
                    let record = (!i["record"].is_null())
                        .then(|| Record::parse(&i["record"].to_string()).unwrap());
                    let kind = match str_at(i, "/kind") {
                        "turn" => AgyEventKind::Turn,
                        "beat" => AgyEventKind::Beat,
                        "stop" => AgyEventKind::Stop,
                        _ => AgyEventKind::Start,
                    };
                    match plan(
                        kind,
                        record.as_ref(),
                        UnixMillis(i["now"].as_i64().unwrap()),
                    ) {
                        None => Value::Null,
                        Some(p) => plan_value(p.op, p.prio, p.status, p.turn_started_at, &[]),
                    }
                }
                "antigravityEventKind" => {
                    let text = i["input"].to_string();
                    let mut scratch = None;
                    let input = AgyInput::parse(&text, &mut scratch).unwrap();
                    json!(event_kind(i["argName"].as_str(), &input).map(AgyEventKind::as_str))
                }
                "antigravityCwd" => {
                    let text = i.to_string();
                    let mut scratch = None;
                    json!(AgyInput::parse(&text, &mut scratch).unwrap().cwd())
                }
                "antigravityOwnerPid" => json!(owner_pid(&chain_of(i)).map(|p| p.0)),
                "antigravityDataDirFor" => {
                    let env = crate::agents::cursor::tests::env_of(&json!({"HOME": i["home"]}));
                    json!(crate::activity::sqlite::antigravity_data_dir_for(
                        i["transcriptPath"].as_str(),
                        &env
                    ))
                }
                other => panic!("unhandled function {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
