//! The Claude/Codex status pipeline (`core/hook.ts`). Synchronous: no async runtime on the normal path.
//!
//! # The pipeline API (shared with the holds, M4, and the Cursor/Devin/Antigravity hooks, M5)
//!
//! A hook entry is, in order (plan 3.5):
//! 1. [`read_stdin_event`] then [`HookInput::parse`] (bad JSON: exit 0, silent);
//! 2. [`stands_down`]: another host (Cursor, Devin, Grok) runs this Claude-shaped hook;
//! 3. [`stamp_liveness`] (`last-hook-<agent>`), before the pairing gate;
//! 4. the pairing gate: [`crate::base::config::load_config`], else [`stash::stash_pending_event`] when a
//!    pairing is pending (`load_pending_config`);
//! 5. the agent's guards and plan ([`plan::plan_op`], [`plan::compose_frame`]), then [`seal_frame`]
//!    (`buildEnvelope`), with `ts` from [`crate::wire::envelope::next_envelope_ts`];
//! 6. the record write BEFORE anything is sent ([`crate::session::record::track_session_at`]);
//! 7. [`crate::helper::ownership::ensure_helper`] once, then
//!    [`crate::outbox::deliver::send_hook_frame`] (outbox, or a direct upload).
//!
//! [`run::run_hook`] is the whole Claude/Codex pipeline (`runHook`); the approval hold delegates to it
//! for its no-hold fire-and-forget path. Every function here is best-effort and never fails loudly.

pub mod guards;
pub mod interrupt;
pub mod notify;
pub mod notify_wire;
pub mod plan;
pub mod run;
pub mod shim_upkeep;
pub mod stash;

use std::io::Read;

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::agents::Agent;
use crate::base::fsx;
use crate::base::json::{JsonError, LenientStr, LenientTrue, Present, from_object_text};
use crate::base::paths::{EnvLookup, StatePaths, codex_home, process_env};
use crate::base::procs::{self, Pid};
use crate::base::seams::Seams;
use crate::base::trace::TraceFile;
use crate::crypto::SymmetricKey;
use crate::wire::envelope::{Op, Prio};

/// Everything a hook run reads from its process, read once at start-up: the state paths, the test
/// seams, the session trace, the hook's parent (the agent process: `process.ppid`), and the environment
/// facts the guards read. Built from the real process by [`HookEnv::from_process`]; tests build one with
/// [`HookEnv::from_env`].
#[derive(Debug)]
pub struct HookEnv {
    pub paths: StatePaths,
    pub seams: Seams,
    /// `session-trace.log`.
    pub trace: TraceFile,
    /// The agent process that ran this hook (`process.ppid`: `run.sh` execs the binary in place).
    pub hook_pid: Pid,
    /// `$CODEX_HOME` or `~/.codex`.
    pub codex_home: String,
    /// `$HOME` (the notify self-repair names `<HOME>/.config/cc-status/hook-shim.sh`).
    pub home: Option<String>,
    /// `CURSOR_VERSION` is set (even empty): Cursor runs this hook.
    pub cursor_version: bool,
    /// `DEVIN_PROJECT_DIR` is set: Devin may run this hook.
    pub devin_project_dir: bool,
    /// `GROK_SESSION_ID` is set: Grok may run this hook.
    pub grok_session_id: bool,
    /// `CLAUDE_CODE_ENTRYPOINT` (`claude-desktop` for a desktop-app window).
    pub claude_entrypoint: Option<String>,
}

impl HookEnv {
    /// The real process.
    pub fn from_process() -> Self {
        Self::from_env(&process_env, procs::parent_of_this_process())
    }

    /// From an environment lookup and a given parent pid.
    pub fn from_env(env: &impl EnvLookup, hook_pid: Pid) -> Self {
        let paths = StatePaths::from_env(env);
        Self {
            trace: TraceFile::new(paths.session_trace()),
            paths,
            seams: Seams::from_env(env),
            hook_pid,
            codex_home: codex_home(env),
            home: env("HOME"),
            cursor_version: env("CURSOR_VERSION").is_some(),
            devin_project_dir: env("DEVIN_PROJECT_DIR").is_some(),
            grok_session_id: env("GROK_SESSION_ID").is_some(),
            claude_entrypoint: env("CLAUDE_CODE_ENTRYPOINT"),
        }
    }

    /// `pidCommand`: a process's command line, without the suite's `NOMO_TEST_PROC_TAG` prefix.
    pub fn pid_command(&self, pid: Pid) -> Option<String> {
        self.untagged(procs::command_line(pid)?)
    }

    /// `pidAncestors(pid, 12)`, each with its `pidCommand` ([`procs::ancestor_commands`]).
    pub fn ancestor_commands(&self, pid: Pid) -> Vec<(Pid, Option<String>)> {
        procs::ancestor_commands(pid, procs::ANCESTOR_DEPTH)
            .into_iter()
            .map(|(p, command)| (p, command.and_then(|c| self.untagged(c))))
            .collect()
    }

    /// A command line without the suite's `NOMO_TEST_PROC_TAG` prefix; `None` when nothing is left.
    fn untagged(&self, command: String) -> Option<String> {
        match &self.seams.proc_tag {
            Some(tag) => match command
                .strip_prefix(tag.as_str())
                .and_then(|r| r.strip_prefix(' '))
            {
                Some(rest) => Some(rest.to_owned()),
                None => Some(command),
            },
            None => Some(command),
        }
        .filter(|c| !c.is_empty())
    }

    /// `pidAncestors(pid, 12)`.
    pub fn ancestors(&self, pid: Pid) -> Vec<Pid> {
        procs::ancestors(pid, procs::ANCESTOR_DEPTH)
    }

    /// The blob's `machine`: the config's friendly name, else the hostname without a trailing `.local`.
    pub fn machine(&self, machine_name: Option<&str>) -> String {
        machine(&self.seams, machine_name)
    }

    /// The uid the outbox's state-dir owner check compares against ([`Seams::state_uid`]).
    pub fn outbox_uid(&self) -> Option<u32> {
        Some(self.seams.state_uid())
    }
}

/// The blob's `machine` (`config.machineName ?? hostname().replace(/\.local$/, "")`, `NOMO_TEST_HOSTNAME`
/// standing in for the hostname): shared by the status pipeline and the approval hold (M4).
pub fn machine(seams: &Seams, machine_name: Option<&str>) -> String {
    if let Some(name) = machine_name {
        return name.to_owned();
    }
    let host: std::borrow::Cow<'_, str> = match &seams.hostname {
        Some(h) => h.as_str().into(),
        None => hostname::get()
            .map_or_else(|_| String::new(), |h| h.to_string_lossy().into_owned())
            .into(),
    };
    host.strip_suffix(".local").unwrap_or(&host).to_owned()
}

/// The stand-down gate (plan 3.5 step 2): Cursor, Devin and Grok run Claude-shaped hooks with their own
/// payloads, and only the CLAUDE entry is imported that way. Checked FIRST, before the liveness stamp.
/// `raw` is the stdin text, re-read for the keys that tell only when Devin's or Grok's variable is set.
pub fn stands_down(env: &HookEnv, agent: Agent, input: &HookInput<'_>, raw: &str) -> bool {
    if agent != Agent::Claude {
        return false;
    }
    // The hosts' own predicates (one definition each, shared with their native entries), fed the
    // variables this run read at start-up.
    let host_env = |name: &str| match name {
        "CURSOR_VERSION" if env.cursor_version => Some(String::new()),
        "DEVIN_PROJECT_DIR" if env.devin_project_dir => Some(String::new()),
        "GROK_SESSION_ID" if env.grok_session_id => Some(String::new()),
        _ => None,
    };
    if crate::agents::cursor::host_invocation(input.cursor_version.0, &host_env) {
        return true;
    }
    (env.devin_project_dir || env.grok_session_id) && {
        #[derive(Default, Deserialize)]
        struct Keys {
            #[serde(default)]
            transcript_path: Present,
            #[serde(default, rename = "sessionId")]
            camel_session_id: Present,
        }
        let mut scratch = None;
        let keys = from_object_text::<Keys>(raw, &mut scratch).unwrap_or_default();
        crate::agents::devin::hook::host_invocation(keys.transcript_path.0, &host_env)
            || crate::agents::claude::grok_invocation(keys.camel_session_id.0, &host_env)
    }
}

/// The hook-liveness stamp `last-hook-<agent>` (epoch ms, umask mode), rewritten on EVERY run of the
/// resolved agent BEFORE the pairing gate, so `status` can tell "hooks fire" from "the agent drops them"
/// (Codex #16430/#30835). Best-effort.
pub fn stamp_liveness(env: &HookEnv, agent: Agent) {
    let _ = fsx::atomic_write(
        &env.paths.last_hook(agent),
        env.seams.clock.now().0.to_string().as_bytes(),
        None,
    );
}

/// One sealed frame (`buildEnvelope`'s result): the composed frame, the sealed blob and the envelope's
/// exact JSON text.
#[derive(Debug)]
pub struct SealedFrame {
    pub frame: plan::HookFrame,
    pub sealed: String,
    pub envelope_json: String,
}

/// Why a frame could not be sealed.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    #[error("seal: {0}")]
    Json(#[from] JsonError),
    #[error("seal: {0}")]
    Crypto(#[from] crate::crypto::CryptoError),
}

impl SealedFrame {
    /// The hand-over view of this frame.
    pub fn envelope(&self) -> crate::outbox::deliver::Envelope<'_> {
        crate::outbox::deliver::Envelope {
            session_id: self.frame.session.as_str(),
            op: self.frame.plan.op,
            prio: self.frame.plan.prio,
            blob: Some(self.sealed.as_str()),
            json: self.envelope_json.as_str(),
        }
    }
}

/// `buildEnvelope`: compose the event's frame ([`plan::compose_frame`]), seal its blob under the pairing
/// key, and write the hook-shaped envelope `{v:2,sessionId,op,prio,ts,startedAt?,attentionKind?,blob}`
/// with `ts = event.now`. `Ok(None)` when the event sends nothing.
///
/// # Errors
///
/// Serialisation or sealing failed (the caller swallows it: a hook never fails loudly).
pub fn seal_frame(
    event: &plan::HookEvent<'_>,
    key: &SymmetricKey,
) -> Result<Option<SealedFrame>, SealError> {
    let Some(frame) = plan::compose_frame(event)? else {
        return Ok(None);
    };
    let sealed = crate::crypto::blob::seal(key, frame.blob.text.as_bytes())?;
    let envelope_json = frame
        .envelope(event.now, event.started_at, &sealed)
        .to_json()?;
    Ok(Some(SealedFrame {
        frame,
        sealed,
        envelope_json,
    }))
}

/// A blob-less end `{v:2,sessionId,op:"end",prio:0,ts}`: the relay's HARD DELETE (the `/clear` retire, the
/// companion-broker retire, the provisional reconcile).
///
/// # Errors
///
/// Only if serialisation fails (it cannot).
pub fn bare_end_json(
    session_id: &str,
    ts: crate::base::clock::UnixMillis,
) -> Result<String, JsonError> {
    crate::wire::envelope::Envelope {
        shape: crate::wire::envelope::Shape::Hook,
        session_id,
        op: Op::End,
        prio: Prio::Normal,
        ts,
        started_at: None,
        attention_kind: None,
        blob: None,
        at: None,
    }
    .to_json()
}

/// The agent's hook event on stdin, the fields the engine reads. Every field is lenient (a wrong type
/// reads as absent, as TypeScript's `typeof` checks do) and borrowed from the stdin buffer; the open
/// sub-objects (`tool_input`, `background_tasks`) stay raw JSON text until a reader needs them.
#[derive(Default, Clone, Deserialize)]
pub struct HookInput<'a> {
    #[serde(borrow, default)]
    pub session_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub hook_event_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_name: LenientStr<'a>,
    #[serde(borrow, default)]
    pub tool_input: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub source: LenientStr<'a>,
    #[serde(borrow, default)]
    pub trigger: LenientStr<'a>,
    #[serde(borrow, default)]
    pub notification_type: LenientStr<'a>,
    #[serde(borrow, default)]
    pub message: LenientStr<'a>,
    /// Why a `StopFailure` ended the turn: a closed code (`rate_limit`), compared and never shown.
    #[serde(borrow, default)]
    pub error: LenientStr<'a>,
    #[serde(default)]
    pub is_interrupt: LenientTrue,
    #[serde(borrow, default)]
    pub background_tasks: Option<&'a RawValue>,
    #[serde(borrow, default)]
    pub cwd: LenientStr<'a>,
    #[serde(borrow, default)]
    pub transcript_path: LenientStr<'a>,
    #[serde(borrow, default)]
    pub prompt: LenientStr<'a>,
    #[serde(borrow, default)]
    pub turn_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub agent_id: LenientStr<'a>,
    #[serde(borrow, default)]
    pub agent_type: LenientStr<'a>,
    /// Codex stamps the session's model on its per-turn hook payloads.
    #[serde(borrow, default)]
    pub model: LenientStr<'a>,
    /// Cursor's base hook input field: its presence alone says Cursor is running this hook.
    #[serde(default)]
    pub cursor_version: Present,
}

/// The most hook stdin the engine will parse. Real events are kilobytes; a `tool_input` carrying a large
/// file edit can reach megabytes. Past this the event is ignored (exit 0, silent), never buffered whole.
pub const HOOK_STDIN_LIMIT: usize = 16 * 1024 * 1024;

/// Read the hook event from `stdin`: at most [`HOOK_STDIN_LIMIT`] bytes are kept. A larger event is
/// ignored (`None`, plan 5.6 D13) but still READ TO THE END into a sink, so the agent writing it never
/// blocks or sees EPIPE. The text is decoded as UTF-8 with replacement characters (as Node decodes stdin)
/// and handed back as is, for [`HookInput::parse`] (which applies the `JSON.parse` repairs itself, and
/// only when the event needs them).
pub fn read_stdin_event(stdin: impl Read) -> Option<String> {
    read_event_with_limit(stdin, HOOK_STDIN_LIMIT)
}

fn read_event_with_limit(mut stdin: impl Read, limit: usize) -> Option<String> {
    let mut buf = Vec::new();
    let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let read = stdin.by_ref().take(cap).read_to_end(&mut buf);
    if read.is_err() || buf.len() > limit {
        let _ = std::io::copy(&mut stdin, &mut std::io::sink());
        return None;
    }
    let text = match String::from_utf8(buf) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Some(text)
}

/// The user's words and the tool's input (file contents, commands) never reach a `Debug` print, a trace
/// or a panic message: only whether they were present.
impl std::fmt::Debug for HookInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let present = |p: bool| if p { "<redacted>" } else { "<absent>" };
        f.debug_struct("HookInput")
            .field("session_id", &self.session_id.get())
            .field("hook_event_name", &self.hook_event_name.get())
            .field("tool_name", &self.tool_name.get())
            .field("tool_input", &present(self.tool_input.is_some()))
            .field("prompt", &present(self.prompt.get().is_some()))
            .field("message", &present(self.message.get().is_some()))
            .field("source", &self.source.get())
            .field("trigger", &self.trigger.get())
            .field("notification_type", &self.notification_type.get())
            .field("is_interrupt", &self.is_interrupt.0)
            .field("cwd", &self.cwd.get())
            .finish_non_exhaustive()
    }
}

impl<'a> HookInput<'a> {
    /// Parse hook stdin as [`read_stdin_event`] returned it. Not a JSON object → `None`: the hook exits 0
    /// in silence.
    ///
    /// `scratch` holds a repaired copy only when the text needs the `JSON.parse` repairs; a normal event
    /// is parsed once, in place, with no copy.
    pub fn parse(stdin: &'a str, scratch: &'a mut Option<String>) -> Option<Self> {
        from_object_text(stdin, scratch)
    }

    /// The session id, parsed at the boundary: `None` when absent, empty, or unsafe as a file name (too
    /// long, a `/`, a NUL, `.`/`..`), and such an event produces no frame and no file.
    pub fn session(&self) -> Option<crate::session::SessionId> {
        crate::session::SessionId::parse(self.session_id.get()?)
    }

    /// `hook_event_name`, `""` when absent.
    pub fn event(&self) -> &str {
        self.hook_event_name.get().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts how much of an oversized event was consumed: all of it, or the writer would block / EPIPE.
    struct CountingReader {
        remaining: usize,
        consumed: usize,
    }

    impl std::io::Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.remaining);
            buf[..n].fill(b' ');
            self.remaining -= n;
            self.consumed += n;
            Ok(n)
        }
    }

    /// Grok's own payloads stand the Claude entry down; a real `claude` started by a Grok tool inherits the
    /// variable and is still reported.
    #[test]
    fn the_claude_entry_stands_down_for_grok_and_not_for_a_claude_inside_it() {
        let grok = r#"{"sessionId":"g1","session_id":"g1","hookEventName":"stop","hook_event_name":"Stop","transcript_path":"/t"}"#;
        let claude = r#"{"session_id":"s1","hook_event_name":"Stop","transcript_path":"/t"}"#;
        let stands = |vars: &[&str], agent: Agent, raw: &str| {
            let env = HookEnv::from_env(
                &|name: &str| vars.contains(&name).then(|| "x".to_owned()),
                Pid(1),
            );
            let mut scratch = None;
            let input = HookInput::parse(raw, &mut scratch).unwrap();
            stands_down(&env, agent, &input, raw)
        };
        let inside: &[&str] = &["GROK_SESSION_ID"];
        assert!(stands(inside, Agent::Claude, grok));
        assert!(!stands(inside, Agent::Claude, claude));
        assert!(!stands(inside, Agent::Codex, grok), "the Claude entry only");
        assert!(!stands(&[], Agent::Claude, grok), "no variable, not Grok");
    }

    #[test]
    fn oversized_events_are_ignored_but_drained() {
        let mut reader = CountingReader {
            remaining: 5000,
            consumed: 0,
        };
        assert_eq!(read_event_with_limit(&mut reader, 1024), None);
        assert_eq!(reader.consumed, 5000, "the whole event was read to the end");
        // Handed back untouched (no copy); the parse applies the JSON.parse repairs, here a lone
        // surrogate in a duplicated known field, which a straight typed parse refuses twice over.
        let small = r#"{"session_id":"x\ud800","prompt":"\udc00!","session_id":"s"}"#;
        let text = read_event_with_limit(small.as_bytes(), 1024).unwrap();
        assert_eq!(text, small);
        let mut scratch = None;
        let input = HookInput::parse(&text, &mut scratch).unwrap();
        assert_eq!(input.session_id.get(), Some("s"));
        assert_eq!(input.prompt.get(), Some("\u{FFFD}!"));
        assert_eq!(
            read_event_with_limit(&b"{\"a\":\"\xff\"}"[..], 1024).as_deref(),
            Some("{\"a\":\"\u{FFFD}\"}")
        );
    }

    #[test]
    fn debug_never_shows_the_prompt_or_tool_input() {
        let mut scratch = None;
        let input = HookInput::parse(r#"{"session_id":"s","prompt":"my secret plan","tool_input":{"content":"API_KEY=sk-123"},"message":"pw?"}"#, &mut scratch).unwrap();
        let shown = format!("{input:?}");
        for secret in ["my secret plan", "API_KEY", "sk-123", "pw?"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(shown.contains("\"s\"") && shown.contains("<redacted>"));
    }

    #[test]
    fn lenient_parse_and_refusals() {
        let mut scratch = None;
        let input = HookInput::parse(r#"{"session_id":"s1","hook_event_name":"PreToolUse","tool_name":5,"tool_input":{"a":[1]},"is_interrupt":"yes","extra":{"x":1}}"#, &mut scratch).unwrap();
        assert_eq!(
            (input.session_id.get(), input.event(), input.tool_name.get()),
            (Some("s1"), "PreToolUse", None)
        );
        assert_eq!(input.tool_input.map(RawValue::get), Some(r#"{"a":[1]}"#));
        assert!(!input.is_interrupt.0);
        assert!(HookInput::parse("[1,2]", &mut None).is_none());
        assert!(HookInput::parse("not json", &mut None).is_none());
        assert_eq!(HookInput::parse("{}", &mut None).unwrap().event(), "");
    }
}
