//! One connection to a live Muse Code session: `muse attach --stdio <session>` speaks JSON-RPC, one message
//! per line (Muse's "MSP", before 1.0, so every field it does not promise is optional here). Blocking, with a
//! reader thread: its callers are a hook process and the helper's blocking pool.
//!
//! EVERYTHING READ HERE IS UNTRUSTED: lines are capped, lists and ids are capped, a message that does not have
//! the expected shape is dropped, and an error's own text is never kept (only its number).
//!
//! `muse attach` on a session that is NOT running starts a new one, so [`attachable`] is always asked first.

use std::collections::VecDeque;
use std::io::{BufReader, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::CLIENT_NAME;
use crate::base::json::{JsonError, LenientStr, from_object_text, to_js_json};
use crate::base::procs::Pid;
use crate::base::version::PLUGIN_VERSION;
use crate::crypto::random_bytes;
use crate::opencode_bridge::{LineRead, read_capped_line};
use crate::session::SessionId;

/// One message at most. A pending approval carries its command and raw arguments; nothing real is near this.
const LINE_MAX: usize = 8 * 1024 * 1024;
/// One request's answer. Real ones take 20 to 150 ms.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// `muse sessions --json` (about 70 ms) and the most it may print.
const SESSIONS_TIMEOUT: Duration = Duration::from_secs(3);
const SESSIONS_MAX: u64 = 1024 * 1024;
/// How long a closed connection's process gets to leave by itself.
const LEAVE_TIMEOUT: Duration = Duration::from_millis(500);
/// Messages the reader may be ahead. Full: the reader waits, and so does `muse attach`, never Muse's turn.
const QUEUE: usize = 256;
/// Settled and changed requests remembered between two looks at them: the newest.
const SETTLED_MAX: usize = 64;
/// Muse's ids are UUIDs; anything longer is not one of them.
const ID_MAX: usize = 128;
/// Requests read from one list.
pub const PENDING_MAX: usize = 32;

/// Why a connection or a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MspError {
    /// Muse's program could not be started.
    Spawn,
    /// The session ended, or its host closed the connection.
    Closed,
    /// No answer in time. The request may still have been carried out.
    Timeout,
    /// An answer in a shape this build does not know.
    Shape,
    /// Muse refused the request, with this JSON-RPC error number.
    Refused(i64),
}

impl MspError {
    /// The request was already answered (the terminal was first, or an earlier copy of this answer).
    pub const ALREADY_RESOLVED: MspError = MspError::Refused(-32051);

    /// Muse says the request is over: resolved, settled, or not there any more.
    pub const fn settled(self) -> bool {
        matches!(self, MspError::Refused(-32050 | -32051 | -32055 | -32056))
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            MspError::Spawn => "spawn",
            MspError::Closed => "closed",
            MspError::Timeout => "timeout",
            MspError::Shape => "shape",
            MspError::ALREADY_RESOLVED => "already-resolved",
            MspError::Refused(_) => "refused",
        }
    }
}

// ---- what Muse is waiting for -------------------------------------------------------------------------

/// `{approvalId, sourceIndex}`: the one stage an answer is for. Sent back exactly as it came.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Requirement {
    #[serde(rename = "approvalId")]
    pub approval_id: String,
    #[serde(rename = "sourceIndex")]
    pub source_index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Choice {
    #[serde(rename = "choiceId")]
    pub id: String,
    pub decision: String,
    pub scope: String,
    #[serde(rename = "acceptsFeedback", default)]
    pub accepts_feedback: bool,
    /// What a lasting choice would save, in Muse's words.
    #[serde(rename = "rulePreview", default)]
    pub rule_preview: Option<String>,
}

#[derive(Clone, PartialEq, Deserialize)]
pub struct Stage {
    #[serde(rename = "requirementId")]
    pub requirement: Requirement,
    #[serde(default)]
    pub argv: Vec<String>,
    /// `false`: Muse could not read all of this part's words.
    #[serde(rename = "argvComplete", default = "yes")]
    pub argv_complete: bool,
    #[serde(rename = "suggestedPrefix", default)]
    pub suggested: Option<SuggestedPrefix>,
    #[serde(default)]
    pub resolution: Option<serde_json::Value>,
}

const fn yes() -> bool {
    true
}

impl Stage {
    /// Nobody and no rule has settled this part yet, as far as Muse says.
    pub fn open(&self) -> bool {
        self.resolution
            .as_ref()
            .and_then(|r| r.get("kind")?.as_str())
            .is_none_or(|kind| kind == "unresolved")
    }
}

#[derive(Clone, PartialEq, Deserialize)]
pub struct SuggestedPrefix {
    #[serde(rename = "argvPrefix", default)]
    pub argv: Vec<String>,
}

/// What the approval is about. `kind` is open: one this build does not know is never answered from the phone.
#[derive(Clone, PartialEq, Deserialize)]
pub struct Subject {
    pub kind: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub stages: Vec<Stage>,
    #[serde(default)]
    pub access: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u32>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(rename = "toolName", default)]
    pub tool_name: Option<String>,
    /// The command or address the request comes from.
    #[serde(default)]
    pub origin: Option<serde_json::Value>,
    #[serde(rename = "workspaceRoot", default)]
    pub workspace_root: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Approval {
    #[serde(rename = "approvalId")]
    pub id: String,
    #[serde(rename = "currentRequirementId")]
    pub requirement: Requirement,
    #[serde(rename = "availableChoices", default)]
    pub choices: Vec<Choice>,
    #[serde(rename = "rawArgs", default)]
    pub raw_args: String,
    pub subject: Subject,
    #[serde(rename = "toolName", default)]
    pub tool_name: Option<String>,
    #[serde(rename = "turnId", default)]
    pub turn: Option<String>,
    #[serde(rename = "protectedWrite", default)]
    pub protected_write: bool,
    /// Muse's own reviewer would not decide this one, and why.
    #[serde(rename = "judgeEscalated", default)]
    pub judge_escalated: bool,
    #[serde(rename = "reviewerReason", default)]
    pub reviewer_reason: Option<String>,
    #[serde(rename = "subagentOrigin", default)]
    pub subagent_origin: Option<serde_json::Value>,
}

/// The command, its arguments and paths are user content: `Debug` names only the request.
impl std::fmt::Debug for Approval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Approval")
            .field("id", &self.id)
            .field("kind", &self.subject.kind)
            .field("requirement", &self.requirement.source_index)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Selection {
    pub mode: String,
    #[serde(rename = "minSelections", default)]
    pub min: Option<serde_json::Value>,
    #[serde(rename = "maxSelections", default)]
    pub max: Option<serde_json::Value>,
}

#[derive(Clone, Deserialize)]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    pub selection: Selection,
}

impl Question {
    pub fn multiple(&self) -> bool {
        self.selection.mode == "multiple"
    }
}

#[derive(Clone, Deserialize)]
pub struct UserInput {
    #[serde(rename = "userInputId")]
    pub id: String,
    /// The session that owns it: a subagent's question would name the subagent's own.
    #[serde(rename = "sessionId", default)]
    pub session: Option<String>,
    #[serde(rename = "turnId", default)]
    pub turn: Option<String>,
    pub questions: Vec<Question>,
}

impl std::fmt::Debug for UserInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserInput")
            .field("id", &self.id)
            .field("questions", &self.questions.len())
            .finish_non_exhaustive()
    }
}

/// Everything in these came from the session: `Debug` names only the type.
macro_rules! redacted {
    ($($name:ident),*) => {$(
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    )*};
}
redacted!(
    Stage,
    SuggestedPrefix,
    Subject,
    QuestionOption,
    Selection,
    Question
);

/// One entry of a pending list: a shape this build does not know is counted, never answered.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry<T> {
    Known(T),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
struct PendingWire {
    #[serde(default = "Vec::new")]
    approvals: Vec<Entry<Approval>>,
    #[serde(rename = "userInputs", default = "Vec::new")]
    questions: Vec<Entry<UserInput>>,
}

/// Everything the session waits for a person to answer, oldest first.
#[derive(Debug, Default)]
pub struct Pending {
    pub approvals: Vec<Approval>,
    pub questions: Vec<UserInput>,
    /// Entries in a shape this build does not know (or past [`PENDING_MAX`]).
    pub unknown: usize,
}

fn known<T>(entries: Vec<Entry<T>>, id: impl Fn(&T) -> &str, unknown: &mut usize) -> Vec<T> {
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            Entry::Known(t) if out.len() < PENDING_MAX && plain_id(id(&t)) => out.push(t),
            _ => *unknown += 1,
        }
    }
    out
}

fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_MAX
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// One question's answer, as `userInput/answer` takes it.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct QuestionAnswer {
    #[serde(rename = "questionId")]
    pub question_id: String,
    #[serde(rename = "selectedLabel", skip_serializing_if = "Option::is_none")]
    pub selected_label: Option<String>,
    #[serde(rename = "selectedLabels", skip_serializing_if = "Vec::is_empty")]
    pub selected_labels: Vec<String>,
    #[serde(rename = "freeText", skip_serializing_if = "Option::is_none")]
    pub free_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl std::fmt::Debug for QuestionAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuestionAnswer")
            .field("question_id", &self.question_id)
            .finish_non_exhaustive()
    }
}

// ---- messages -----------------------------------------------------------------------------------------

/// What the reader thread hands over. Everything else Muse sends (the turn's text, tokens, tools) is dropped
/// there unread.
enum Incoming {
    Answer(u64, Result<Box<RawValue>, MspError>),
    /// An approval or a question with this id is settled, whoever answered it.
    Settled(String),
    /// This approval is at another part, or offers other choices.
    Updated(Box<Updated>),
    /// A new approval or question.
    Requested,
    /// The session or the connection is over, or the row's Muse has exited. Always the last one.
    Closed,
}

/// An approval as its update names it. `now` is `None` in a shape this build cannot read.
struct Updated {
    id: String,
    now: Option<Now>,
}

#[derive(Deserialize)]
struct Now {
    #[serde(rename = "currentRequirementId")]
    requirement: Requirement,
    #[serde(rename = "availableChoices", default)]
    choices: Vec<Choice>,
}

impl Now {
    /// What `shown` was built from still stands.
    fn same_as(&self, shown: &Approval) -> bool {
        self.requirement == shown.requirement && self.choices == shown.choices
    }
}

fn read_message(line: &str) -> Option<Incoming> {
    #[derive(Deserialize)]
    struct Wire<'a> {
        #[serde(default)]
        id: Option<serde_json::Number>,
        #[serde(borrow, default)]
        method: LenientStr<'a>,
        #[serde(borrow, default)]
        params: Option<&'a RawValue>,
        #[serde(borrow, default)]
        result: Option<&'a RawValue>,
        #[serde(default)]
        error: Option<WireError>,
    }
    #[derive(Deserialize)]
    struct WireError {
        #[serde(default)]
        code: i64,
    }
    #[derive(Deserialize)]
    struct Settled<'a> {
        #[serde(rename = "approvalId", borrow, default)]
        approval: LenientStr<'a>,
        #[serde(rename = "userInputId", borrow, default)]
        question: LenientStr<'a>,
    }
    let mut scratch = None;
    let wire: Wire<'_> = from_object_text(line, &mut scratch)?;
    match wire.method.get() {
        None => {
            let id = wire.id?.as_u64()?;
            let answer = match (wire.error, wire.result) {
                (Some(e), _) => Err(MspError::Refused(e.code)),
                (None, Some(result)) => Ok(result.to_owned()),
                (None, None) => Err(MspError::Shape),
            };
            Some(Incoming::Answer(id, answer))
        }
        Some("approval/resolved" | "userInput/settled") => {
            let mut scratch = None;
            let settled: Settled<'_> = from_object_text(wire.params?.get(), &mut scratch)?;
            let id = settled
                .approval
                .non_empty()
                .or(settled.question.non_empty())?;
            plain_id(id).then(|| Incoming::Settled(id.to_owned()))
        }
        Some("approval/updated") => {
            let params = wire.params?.get();
            let mut scratch = None;
            let named: Settled<'_> = from_object_text(params, &mut scratch)?;
            let id = named.approval.non_empty().filter(|id| plain_id(id))?;
            Some(Incoming::Updated(Box::new(Updated {
                id: id.to_owned(),
                now: serde_json::from_str(params).ok(),
            })))
        }
        Some("approval/requested" | "userInput/requested") => Some(Incoming::Requested),
        Some("session/closed") => Some(Incoming::Closed),
        Some(_) => None,
    }
}

fn read_all(stdout: std::process::ChildStdout, tx: &SyncSender<Incoming>) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    while let Ok(LineRead::Line) = read_capped_line(&mut reader, &mut line, LINE_MAX) {
        let Some(message) = read_message(&String::from_utf8_lossy(&line)) else {
            continue;
        };
        let last = matches!(message, Incoming::Closed);
        if tx.send(message).is_err() || last {
            return;
        }
    }
    // The end of the stream, a read error, or a line over the cap: nothing after it can be trusted.
    let _ = tx.send(Incoming::Closed);
}

/// A command id: a v7 UUID (the time first, then random bits), which Muse uses to recognise a repeat.
/// `None` when the OS has no randomness to give.
pub fn command_id(now_ms: i64) -> Option<String> {
    let random = random_bytes::<10>().ok()?;
    let time = u64::try_from(now_ms).unwrap_or_default().to_be_bytes();
    let mut b = [0_u8; 16];
    for (slot, byte) in b.iter_mut().zip(time.iter().skip(2).chain(random.iter())) {
        *slot = *byte;
    }
    let mut n = u128::from_be_bytes(b);
    n = (n & !(0xf << 76)) | (7 << 76);
    n = (n & !(3 << 62)) | (2 << 62);
    let hex = format!("{n:032x}");
    let part = |range: std::ops::Range<usize>| hex.get(range).unwrap_or_default();
    Some(format!(
        "{}-{}-{}-{}-{}",
        part(0..8),
        part(8..12),
        part(12..16),
        part(16..20),
        part(20..32)
    ))
}

// ---- the program --------------------------------------------------------------------------------------

/// `muse <args>` with nothing of ours on its terminal, run in Nomo's own folder: a project's files must not say
/// how it behaves. Its launcher checks for an update once an hour; that is the user's `muse` to do, never one
/// Nomo started.
fn muse(muse: &Muse<'_>, args: &[&str]) -> Command {
    let mut command = Command::new(muse.program);
    command
        .args(args)
        .current_dir(muse.folder)
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Its own group: the launcher is a shell script, so a stop must reach what it started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
}

/// The user's `muse`, and the folder Nomo runs it in (its own).
#[derive(Debug, Clone, Copy)]
pub struct Muse<'a> {
    pub program: &'a Path,
    pub folder: &'a Path,
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(group) = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        // The child has not been waited for, so its id cannot have been given to another process.
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Can this exact session be attached to right now (`muse sessions --json`: running, and its host offers it)?
/// `false` on every doubt: attaching to one that is not running would start a second copy of it.
pub fn attachable(program: Muse<'_>, session: &SessionId) -> bool {
    let Ok(mut child) = muse(&program, &["sessions", "--json"])
        .stdin(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let (tx, rx) = sync_channel(1);
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let read = stdout.take(SESSIONS_MAX).read_to_string(&mut text);
            let _ = tx.send(read.ok().map(|_| text));
        });
    }
    let text = rx.recv_timeout(SESSIONS_TIMEOUT).ok().flatten();
    stop(&mut child);
    text.is_some_and(|t| lists_attachable(&t, session))
}

fn lists_attachable(text: &str, session: &SessionId) -> bool {
    #[derive(Deserialize)]
    struct List {
        #[serde(default = "Vec::new")]
        sessions: Vec<Entry<Row>>,
    }
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "sessionId")]
        id: String,
        #[serde(default)]
        attachable: bool,
    }
    let mut scratch = None;
    from_object_text::<List>(text.trim(), &mut scratch).is_some_and(|list| {
        list.sessions.iter().any(
            |entry| matches!(entry, Entry::Known(r) if r.attachable && r.id == session.as_str()),
        )
    })
}

/// The open connection. Dropping it leaves the session as it is: Muse keeps running in its terminal.
pub struct Connection {
    child: Child,
    /// `None` once the connection is being closed.
    stdin: Option<ChildStdin>,
    incoming: Receiver<Incoming>,
    /// For [`Connection::watch`]: another thread that has something to say.
    tell: SyncSender<Incoming>,
    session: SessionId,
    next_id: u64,
    settled: VecDeque<String>,
    updated: VecDeque<Updated>,
    /// Something was asked since the last look at the list.
    requested: bool,
    closed: bool,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("session", &self.session)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // End of input is how `muse attach` is asked to leave.
        drop(self.stdin.take());
        let until = Instant::now() + LEAVE_TIMEOUT;
        while Instant::now() < until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        stop(&mut self.child);
    }
}

/// The two fields every command carries.
#[derive(Serialize)]
struct Target<'a> {
    #[serde(rename = "sessionId")]
    session: &'a str,
    #[serde(rename = "commandId", skip_serializing_if = "Option::is_none")]
    command: Option<&'a str>,
}

#[derive(Serialize)]
struct TextPart<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

/// What an approval answer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decided {
    /// The whole request is settled.
    Done,
    /// This stage is; the command has another one waiting.
    NextStage,
}

impl Connection {
    /// Attach to `session`, which [`attachable`] has just said yes to.
    ///
    /// # Errors
    ///
    /// Muse could not be started, did not answer in time, or refused.
    pub fn open(program: Muse<'_>, session: &SessionId, now_ms: i64) -> Result<Self, MspError> {
        #[derive(Serialize)]
        struct Hello {
            #[serde(rename = "clientInfo")]
            client: ClientInfo,
        }
        #[derive(Serialize)]
        struct ClientInfo {
            name: &'static str,
            version: &'static str,
        }
        #[derive(Serialize)]
        struct Resume<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            #[serde(rename = "excludeItems")]
            exclude_items: bool,
        }
        let mut child = muse(&program, &["attach", "--stdio", session.as_str()])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| MspError::Spawn)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            stop(&mut child);
            return Err(MspError::Spawn);
        };
        let (tx, incoming) = sync_channel(QUEUE);
        let tell = tx.clone();
        std::thread::spawn(move || read_all(stdout, &tx));
        let mut connection = Self {
            child,
            stdin: Some(stdin),
            incoming,
            tell,
            // Cloned: the connection outlives the caller's borrow of the hook payload.
            session: session.clone(),
            next_id: 0,
            settled: VecDeque::new(),
            updated: VecDeque::new(),
            requested: false,
            closed: false,
        };
        let hello = Hello {
            client: ClientInfo {
                name: CLIENT_NAME,
                version: PLUGIN_VERSION,
            },
        };
        let _: IgnoredAny = connection.call("initialize", to_js_json(&hello))?;
        connection.write(r#"{"jsonrpc":"2.0","method":"initialized"}"#)?;
        let command = command_id(now_ms).ok_or(MspError::Spawn)?;
        let _: IgnoredAny = connection.call(
            "session/resume",
            to_js_json(&Resume {
                target: Target {
                    session: session.as_str(),
                    command: Some(&command),
                },
                // The conversation is not ours to read.
                exclude_items: true,
            }),
        )?;
        Ok(connection)
    }

    fn write(&mut self, line: &str) -> Result<(), MspError> {
        let stdin = self.stdin.as_mut().ok_or(MspError::Closed)?;
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|_| MspError::Closed)
    }

    /// Keep what a message says for the next look: the newest [`SETTLED_MAX`] of each kind.
    fn note(&mut self, message: Incoming) {
        fn keep<T>(list: &mut VecDeque<T>, item: T) {
            if list.len() >= SETTLED_MAX {
                list.pop_front();
            }
            list.push_back(item);
        }
        match message {
            // An answer to an earlier request that timed out is dropped.
            Incoming::Answer(..) => {}
            Incoming::Settled(id) => keep(&mut self.settled, id),
            Incoming::Updated(u) => keep(&mut self.updated, *u),
            Incoming::Requested => self.requested = true,
            Incoming::Closed => self.closed = true,
        }
    }

    /// Everything that has arrived. Never waits.
    fn take_all(&mut self) {
        loop {
            match self.incoming.try_recv() {
                Ok(message) => self.note(message),
                Err(TryRecvError::Disconnected) => {
                    self.closed = true;
                    return;
                }
                Err(TryRecvError::Empty) => return,
            }
        }
    }

    /// The connection counts as over once `pid` (the row's own Muse) has exited, though its host may live on.
    pub fn watch(&self, pid: Pid) {
        let tell = self.tell.clone();
        crate::base::proc_exit::on_exit(pid, move || {
            let _ = tell.send(Incoming::Closed);
        });
    }

    /// One request and its answer. `params` is the finished JSON text, so its borrows end before the wait.
    fn call<R: DeserializeOwned>(
        &mut self,
        method: &'static str,
        params: Result<String, JsonError>,
    ) -> Result<R, MspError> {
        let params = params.map_err(|_| MspError::Shape)?;
        self.next_id += 1;
        let id = self.next_id;
        let line =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#);
        self.write(&line)?;
        let until = Instant::now() + CALL_TIMEOUT;
        loop {
            if self.closed {
                return Err(MspError::Closed);
            }
            match self
                .incoming
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Ok(Incoming::Answer(n, answer)) if n == id => {
                    return serde_json::from_str(answer?.get()).map_err(|_| MspError::Shape);
                }
                Ok(message) => self.note(message),
                Err(RecvTimeoutError::Disconnected) => self.closed = true,
                Err(RecvTimeoutError::Timeout) => return Err(MspError::Timeout),
            }
        }
    }

    /// Is the card of request `id` out of date: settled by somebody else, or (an approval, built from `shown`)
    /// at another part or with other choices? Also when the session is gone. Never waits.
    pub fn gone(&mut self, id: &str, shown: Option<&Approval>) -> bool {
        self.take_all();
        self.closed
            || self.settled.iter().any(|s| s == id)
            || self.updated.iter().any(|u| {
                u.id == id
                    && !matches!((&u.now, shown), (Some(now), Some(shown)) if now.same_as(shown))
            })
    }

    /// Wait for news about what the session is waiting for, at most `limit`. `false`: none came.
    pub fn news(&mut self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        loop {
            self.take_all();
            if self.closed || self.requested || !self.settled.is_empty() || !self.updated.is_empty()
            {
                return true;
            }
            match self
                .incoming
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Ok(message) => self.note(message),
                Err(RecvTimeoutError::Disconnected) => self.closed = true,
                Err(RecvTimeoutError::Timeout) => return false,
            }
        }
    }

    /// The session or the connection is over.
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// What the session is waiting for.
    ///
    /// # Errors
    ///
    /// The connection is gone, or Muse did not answer as expected.
    pub fn pending(&mut self) -> Result<Pending, MspError> {
        let params = to_js_json(&Target {
            session: self.session.as_str(),
            command: None,
        });
        // What is known so far is in the list that comes back; what arrives with it stays news.
        self.take_all();
        self.settled.clear();
        self.updated.clear();
        self.requested = false;
        let wire: PendingWire = self.call("approval/listPending", params)?;
        let mut unknown = 0;
        Ok(Pending {
            approvals: known(wire.approvals, |a| &a.id, &mut unknown),
            questions: known(wire.questions, |q| &q.id, &mut unknown),
            unknown,
        })
    }

    /// Answer one stage of one approval with one of the choices Muse offered for it.
    ///
    /// # Errors
    ///
    /// [`MspError::ALREADY_RESOLVED`] when somebody else was first; any other failure leaves Muse's own dialog
    /// in charge.
    pub fn decide(
        &mut self,
        approval: &str,
        requirement: &Requirement,
        choice: &str,
        feedback: Option<&str>,
        now_ms: i64,
    ) -> Result<Decided, MspError> {
        #[derive(Serialize)]
        struct Params<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            #[serde(rename = "approvalId")]
            approval: &'a str,
            #[serde(rename = "requirementId")]
            requirement: &'a Requirement,
            #[serde(rename = "choiceId")]
            choice: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            feedback: Option<&'a str>,
        }
        #[derive(Deserialize)]
        struct Answer {
            terminal: bool,
        }
        let command = command_id(now_ms).ok_or(MspError::Spawn)?;
        let params = to_js_json(&Params {
            target: Target {
                session: self.session.as_str(),
                command: Some(&command),
            },
            approval,
            requirement,
            choice,
            feedback,
        });
        let answer: Answer = self.call("approval/decide", params)?;
        Ok(if answer.terminal {
            Decided::Done
        } else {
            Decided::NextStage
        })
    }

    /// Answer a question with `answers`, or turn it down with `reason` (`None` answers).
    ///
    /// # Errors
    ///
    /// As [`Connection::decide`].
    pub fn answer(
        &mut self,
        question: &str,
        answers: Option<&[QuestionAnswer]>,
        reason: Option<&str>,
        now_ms: i64,
    ) -> Result<(), MspError> {
        #[derive(Serialize)]
        struct Params<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            #[serde(rename = "userInputId")]
            question: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            answers: Option<&'a [QuestionAnswer]>,
            #[serde(skip_serializing_if = "Option::is_none")]
            reason: Option<&'a str>,
        }
        let command = command_id(now_ms).ok_or(MspError::Spawn)?;
        let method = if answers.is_some() {
            "userInput/answer"
        } else {
            "userInput/cancel"
        };
        let params = to_js_json(&Params {
            target: Target {
                session: self.session.as_str(),
                command: Some(&command),
            },
            question,
            answers,
            reason,
        });
        self.call(method, params).map(|_: IgnoredAny| ())
    }

    /// Stop the turn `turn` (the session's current one when unknown).
    ///
    /// # Errors
    ///
    /// Muse refused (that turn is not running any more), or the connection failed.
    pub fn interrupt(&mut self, turn: Option<&str>, now_ms: i64) -> Result<(), MspError> {
        #[derive(Serialize)]
        struct Params<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            #[serde(rename = "turnId", skip_serializing_if = "Option::is_none")]
            turn: Option<&'a str>,
        }
        let command = command_id(now_ms).ok_or(MspError::Spawn)?;
        let params = to_js_json(&Params {
            target: Target {
                session: self.session.as_str(),
                command: Some(&command),
            },
            turn,
        });
        self.call("turn/interrupt", params).map(|_: IgnoredAny| ())
    }

    /// Say `text` to the session: a new turn when it is idle, otherwise into the turn that is running.
    ///
    /// # Errors
    ///
    /// Muse refused, or the connection failed.
    pub fn say(&mut self, text: &str, now_ms: i64) -> Result<(), MspError> {
        #[derive(Serialize)]
        struct Params<'a> {
            #[serde(flatten)]
            target: Target<'a>,
            input: [TextPart<'a>; 1],
            #[serde(rename = "ifBusy")]
            if_busy: &'static str,
        }
        let command = command_id(now_ms).ok_or(MspError::Spawn)?;
        let params = to_js_json(&Params {
            target: Target {
                session: self.session.as_str(),
                command: Some(&command),
            },
            input: [TextPart { kind: "text", text }],
            if_busy: "steer",
        });
        self.call("turn/start", params).map(|_: IgnoredAny| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(line: &str) -> String {
        match read_message(line) {
            None => "dropped".to_owned(),
            Some(Incoming::Answer(id, Ok(r))) => format!("{id}:{}", r.get()),
            Some(Incoming::Answer(id, Err(e))) => format!("{id}:{}", e.as_str()),
            Some(Incoming::Settled(id)) => format!("settled {id}"),
            Some(Incoming::Updated(u)) => format!("updated {} {}", u.id, u.now.is_some()),
            Some(Incoming::Requested) => "requested".to_owned(),
            Some(Incoming::Closed) => "closed".to_owned(),
        }
    }

    #[test]
    fn messages_are_read_leniently_and_everything_else_is_dropped() {
        for (line, want) in [
            (
                r#"{"jsonrpc":"2.0","id":3,"result":{"a":1}}"#,
                r#"3:{"a":1}"#,
            ),
            (
                r#"{"id":3,"error":{"code":-32051,"message":"x"}}"#,
                "3:already-resolved",
            ),
            (r#"{"id":3,"error":{"code":-1}}"#, "3:refused"),
            (r#"{"id":3}"#, "3:shape"),
            (
                r#"{"method":"approval/resolved","params":{"approvalId":"ap1"}}"#,
                "settled ap1",
            ),
            (
                r#"{"method":"userInput/settled","params":{"userInputId":"q1"}}"#,
                "settled q1",
            ),
            (
                r#"{"method":"approval/resolved","params":{"approvalId":"a b"}}"#,
                "dropped",
            ),
            (r#"{"method":"approval/resolved"}"#, "dropped"),
            (
                r#"{"method":"approval/updated","params":{"approvalId":"ap1","currentRequirementId":{"approvalId":"ap1","sourceIndex":1}}}"#,
                "updated ap1 true",
            ),
            (
                r#"{"method":"approval/updated","params":{"approvalId":"ap1","currentRequirementId":7}}"#,
                "updated ap1 false",
            ),
            (
                r#"{"method":"approval/requested","params":{}}"#,
                "requested",
            ),
            (r#"{"method":"userInput/requested"}"#, "requested"),
            (r#"{"method":"session/closed"}"#, "closed"),
            (
                r#"{"method":"item/delta","params":{"text":"secret"}}"#,
                "dropped",
            ),
            (r#"{"id":"3","result":1}"#, "dropped"),
            ("garbage", "dropped"),
            ("", "dropped"),
        ] {
            assert_eq!(kind(line), want, "{line}");
        }
    }

    /// One entry this build cannot read does not hide the others, and is counted.
    #[test]
    fn a_pending_list_keeps_what_it_can_read() {
        let good = r#"{"userInputId":"q1","questions":[]}"#;
        let text = format!(
            r#"{{"approvals":[{{"new":1}}],"userInputs":[7,{good},{{"userInputId":"../x","questions":[]}}]}}"#
        );
        let wire: PendingWire = serde_json::from_str(&text).unwrap();
        let mut unknown = 0;
        assert!(known(wire.approvals, |a| &a.id, &mut unknown).is_empty());
        let questions = known(wire.questions, |q| &q.id, &mut unknown);
        assert_eq!((questions.len(), unknown), (1, 3));
    }

    #[test]
    fn only_a_running_session_that_offers_it_is_attached_to() {
        let id = SessionId::parse("s1").unwrap();
        for (text, want) in [
            (
                r#"{"sessions":[{"new":1},{"sessionId":"s1","attachable":true}]}"#,
                true,
            ),
            (
                r#"{"sessions":[{"sessionId":"s1","attachable":false}]}"#,
                false,
            ),
            (r#"{"sessions":[{"sessionId":"s1"}]}"#, false),
            (
                r#"{"sessions":[{"sessionId":"s2","attachable":true}]}"#,
                false,
            ),
            (r#"{"sessions":[]}"#, false),
            ("usage: muse", false),
        ] {
            assert_eq!(lists_attachable(text, &id), want, "{text}");
        }
    }
}
