//! The JSON-RPC peer for Codex app-server `request_user_input` (`codex-app-server-client.ts`, HD-93..104).
//!
//! Framing is NOT here: the client opens connections through a factory (in production
//! [`super::transport::open_codex_proxy`]), and this module owns the security-sensitive part of the
//! contract: initialisation, exact request identity, one response per request, stale-request rejection
//! and fail-open disconnect handling, plus the reconnect back-off that parks after 10 failures.
//!
//! Runtime model: one task ([`spawn_client`]) owns every piece of state (RUST-STYLE 1). The bridge talks
//! to it through a cloneable [`ClientHandle`] (each call is a command plus a oneshot reply, so a call never
//! blocks the task) and hears from it on the [`ClientEvent`] channel (the TypeScript callbacks). The task
//! ends when every handle is gone.
//!
//! NOT PORTED (proposed D46): `listThreads` (`thread/list`) and the extra-params merge of `resumeThread`.
//! No production caller uses either; the bridge never walks historical `thread/list` (it would wake old
//! sessions and create false phone rows) and resumes with `{threadId}` only.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::base::clock::Clock;
use crate::base::json::{JsonObject, js_number_text, js_property_order, set_key, to_js_json};
use crate::base::jsstr::js_trim;
use crate::base::seams::scaled;

use super::transport::{Link, LinkEvent, Outbound, TransportError};

/// The client's name and title in `initialize`.
const CLIENT_NAME: &str = "nomo";
const CLIENT_TITLE: &str = "Nomo Remote Input";
/// The bridge's reconnect base and the back-off ceiling, before `NOMO_TIME_SCALE`.
pub const BRIDGE_RECONNECT_DELAY_MS: f64 = 5_000.0;
pub const MAX_RECONNECT_DELAY_MS: f64 = 300_000.0;
/// Consecutive failed connects before the client parks itself in `Stopped` until `start()` again.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 10;
/// Per-request timeout; never scaled (scaling seams shorten waits, never request timeouts).
pub const REQUEST_TIMEOUT: Duration = Duration::from_millis(10_000);
/// How many app-server prompts may be pending at once (proposed D45). Each also leaves with its
/// resolution, its `autoResolutionMs`, an id reuse or a disconnect; this is the backstop bound.
pub const MAX_PENDING_USER_INPUT: usize = 256;

// ---- the wire types ----------------------------------------------------------------------------------

/// A JSON-RPC id from the app-server: a string, or a finite number (`parseRequestId`).
#[derive(Debug, Clone, PartialEq)]
pub enum RequestId {
    Num(f64),
    Str(String),
}

impl RequestId {
    fn parse(value: Option<&Value>) -> Option<Self> {
        match value? {
            Value::String(s) => Some(RequestId::Str(s.clone())),
            Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(RequestId::Num),
            _ => None,
        }
    }

    /// `` `${typeof id}:${String(id)}` ``: the id's identity (a number and its string never collide).
    pub fn key(&self) -> String {
        match self {
            RequestId::Num(n) => format!("number:{}", js_number_text(*n)),
            RequestId::Str(s) => format!("string:{s}"),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            RequestId::Num(n) => {
                serde_json::Number::from_f64(*n).map_or(Value::Null, Value::Number)
            }
            RequestId::Str(s) => Value::String(s.clone()),
        }
    }
}

/// Identity is connection-scoped because app-server request ids may be reused after a reconnect.
#[derive(Debug, Clone)]
pub struct Identity {
    pub connection_epoch: u64,
    pub request_id: RequestId,
    pub thread_id: String,
    pub turn_id: String,
    pub item_id: String,
}

impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        self.connection_epoch == other.connection_epoch
            && self.request_id.key() == other.request_id.key()
            && self.thread_id == other.thread_id
            && self.turn_id == other.turn_id
            && self.item_id == other.item_id
    }
}

/// One option of a question, exactly as the app-server sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserInputOption {
    pub label: String,
    pub description: String,
}

/// One question (`CodexUserInputQuestion`). Serialises in the TypeScript key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(rename = "isOther")]
    pub is_other: bool,
    #[serde(rename = "isSecret")]
    pub is_secret: bool,
    /// `None` = a free-text question (`options: null`).
    pub options: Option<Vec<UserInputOption>>,
}

/// One live prompt (`CodexUserInputRequest`).
#[derive(Debug, Clone)]
pub struct UserInputRequest {
    pub identity: Identity,
    pub questions: Vec<UserInputQuestion>,
    pub auto_resolution_ms: Option<f64>,
    pub received_at_ms: i64,
}

/// Validated `item/tool/requestUserInput` params.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UserInputParams {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    #[serde(rename = "turnId")]
    pub turn_id: String,
    #[serde(rename = "itemId")]
    pub item_id: String,
    pub questions: Vec<UserInputQuestion>,
    #[serde(rename = "autoResolutionMs")]
    pub auto_resolution_ms: Option<f64>,
}

/// The phone's answers, keyed by question id, in question order.
pub type Answers = IndexMap<String, Vec<String>>;

/// `CodexUserInputAnswerResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerResult {
    Sent,
    Stale,
    AlreadySent,
    Invalid,
    TransportError,
}

impl AnswerResult {
    /// The TypeScript literal, for content-free reports.
    pub fn as_str(self) -> &'static str {
        match self {
            AnswerResult::Sent => "sent",
            AnswerResult::Stale => "stale",
            AnswerResult::AlreadySent => "already-sent",
            AnswerResult::Invalid => "invalid",
            AnswerResult::TransportError => "transport-error",
        }
    }
}

/// `CodexTurnInterruptResult`. `Sent` means the app-server REPLIED, and it defers that reply until the
/// turn has actually aborted: confirmation, not just delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnInterruptResult {
    Sent,
    Unavailable,
    Failed,
}

/// `CodexUserInputResolution`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// This client sent a response and app-server subsequently closed the request.
    ResponseSent,
    /// This client interrupted the owning turn and app-server subsequently closed the request.
    InterruptSent,
    /// App-server cleared the request before this client answered (Mac answer, interrupt, cleanup).
    ServerCleared,
    /// The connection disappeared. The request must not be replayed on a later connection.
    ConnectionLost,
}

/// `CodexAppServerState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    Connecting,
    Ready,
    Disconnected,
}

/// The exact 0.146.0 v2 thread runtime status. Kept narrow so a future protocol drift fails open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadStatus {
    NotLoaded,
    Idle,
    SystemError,
    Active { waiting_on_user_input: bool },
}

/// One page of `thread/loaded/list`: thread ids live in this app-server process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedThreads {
    pub data: Vec<String>,
    pub next_cursor: Option<String>,
}

/// What the client reports (the TypeScript callbacks).
#[derive(Debug, Clone)]
pub enum ClientEvent {
    Request(Arc<UserInputRequest>),
    Resolved(Arc<UserInputRequest>, Resolution),
    State(State),
    /// A diagnostic (`onError`): never fatal, and content-free by construction.
    Error(String),
}

// ---- pure parsers (the `codex_jsonrpc` fuzz target drives these) -------------------------------------

/// `parseThreadStatus`.
pub fn parse_thread_status(value: &Value) -> Option<ThreadStatus> {
    let status = value.as_object()?;
    match status.get("type")?.as_str()? {
        "notLoaded" => Some(ThreadStatus::NotLoaded),
        "idle" => Some(ThreadStatus::Idle),
        "systemError" => Some(ThreadStatus::SystemError),
        "active" => {
            let mut waiting_on_user_input = false;
            for flag in status.get("activeFlags")?.as_array()? {
                match flag.as_str()? {
                    "waitingOnUserInput" => waiting_on_user_input = true,
                    "waitingOnApproval" => {}
                    _ => return None,
                }
            }
            Some(ThreadStatus::Active {
                waiting_on_user_input,
            })
        }
        _ => None,
    }
}

fn non_empty_str<'a>(obj: &'a JsonObject, key: &str) -> Option<&'a str> {
    obj.get(key)?.as_str().filter(|s| !s.is_empty())
}

pub(crate) fn parse_question(value: &Value) -> Option<UserInputQuestion> {
    let q = value.as_object()?;
    let id = non_empty_str(q, "id")?;
    let header = q.get("header")?.as_str()?;
    let question = non_empty_str(q, "question")?;
    let is_other = q.get("isOther")?.as_bool()?;
    let is_secret = q.get("isSecret")?.as_bool()?;
    let options = match q.get("options") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let list = raw.as_array()?;
            if list.is_empty() {
                return None;
            }
            let mut options = Vec::with_capacity(list.len());
            for raw in list {
                let option = raw.as_object()?;
                options.push(UserInputOption {
                    label: non_empty_str(option, "label")?.to_owned(),
                    description: option.get("description")?.as_str()?.to_owned(),
                });
            }
            Some(options)
        }
    };
    Some(UserInputQuestion {
        id: id.to_owned(),
        header: header.to_owned(),
        question: question.to_owned(),
        is_other,
        is_secret,
        options,
    })
}

/// `parseUserInputParams`: non-empty ids, at least one question with unique non-empty ids, options null
/// or a non-empty list, `autoResolutionMs` null/absent or a finite number ≥ 0.
pub fn parse_user_input_params(value: &Value) -> Option<UserInputParams> {
    let params = value.as_object()?;
    let thread_id = non_empty_str(params, "threadId")?;
    let turn_id = non_empty_str(params, "turnId")?;
    let item_id = non_empty_str(params, "itemId")?;
    let raw_questions = params.get("questions")?.as_array()?;
    if raw_questions.is_empty() {
        return None;
    }
    let mut questions: Vec<UserInputQuestion> = Vec::with_capacity(raw_questions.len());
    for raw in raw_questions {
        let question = parse_question(raw)?;
        if questions.iter().any(|q| q.id == question.id) {
            return None;
        }
        questions.push(question);
    }
    let auto_resolution_ms = match params.get("autoResolutionMs") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?),
    };
    Some(UserInputParams {
        thread_id: thread_id.to_owned(),
        turn_id: turn_id.to_owned(),
        item_id: item_id.to_owned(),
        questions,
        auto_resolution_ms,
    })
}

/// `validAnswers`: exactly the question ids, each a non-empty list of non-blank strings, and pinned to an
/// exact app-server label unless the question offers "Other" or has no options, so a truncated or forged
/// phone value cannot change the selection.
pub fn valid_answers(questions: &[UserInputQuestion], answers: &Answers) -> bool {
    if answers.len() != questions.len()
        || answers
            .keys()
            .any(|k| !questions.iter().any(|q| &q.id == k))
    {
        return false;
    }
    questions.iter().all(|question| {
        let Some(selected) = answers.get(&question.id) else {
            return false;
        };
        if selected.is_empty() || selected.iter().any(|a| js_trim(a).is_empty()) {
            return false;
        }
        match &question.options {
            Some(options) if !question.is_other => selected
                .iter()
                .all(|a| options.iter().any(|o| &o.label == a)),
            _ => true,
        }
    })
}

/// One message from the app-server, classified (`onMessage`).
#[derive(Debug, PartialEq)]
pub enum Incoming<'a> {
    NotAnObject,
    UserInput {
        id: RequestId,
        params: &'a Value,
    },
    Resolved {
        params: &'a Value,
    },
    Response {
        id: RequestId,
        outcome: Result<&'a Value, String>,
    },
    Ignored,
}

/// Which messages the client consumes: `item/tool/requestUserInput` (with an id), `serverRequest/resolved`
/// (without one), and responses to its own requests. Everything else is ignored.
pub fn classify(message: &Value) -> Incoming<'_> {
    let Some(envelope) = message.as_object() else {
        return Incoming::NotAnObject;
    };
    let id = RequestId::parse(envelope.get("id"));
    if let Some(method) = envelope.get("method").and_then(Value::as_str) {
        return match (method, id) {
            ("item/tool/requestUserInput", Some(id)) => Incoming::UserInput {
                id,
                params: envelope.get("params").unwrap_or(&Value::Null),
            },
            ("serverRequest/resolved", None) => Incoming::Resolved {
                params: envelope.get("params").unwrap_or(&Value::Null),
            },
            _ => Incoming::Ignored,
        };
    }
    let Some(id) = id else {
        return Incoming::Ignored;
    };
    let error = envelope.get("error").and_then(Value::as_object);
    let outcome =
        match error.and_then(|e| Some((e.get("code")?.as_f64()?, e.get("message")?.as_str()?))) {
            Some((code, message)) => Err(format!("Codex RPC {}: {message}", js_number_text(code))),
            None => envelope
                .get("result")
                .ok_or_else(|| "Malformed Codex RPC response".to_owned()),
        };
    Incoming::Response { id, outcome }
}

/// Node's `setTimeout` delay: anything outside 1..=2^31-1 ms (including 0) fires after 1 ms. A huge
/// `autoResolutionMs` therefore resolves at once, exactly as it did under Node.
fn node_timeout(ms: f64) -> Duration {
    let ms = if (1.0..=2_147_483_647.0).contains(&ms) {
        ms
    } else {
        1.0
    };
    Duration::from_secs_f64(ms / 1000.0)
}

/// `min(base × 2^attempts, max)`.
pub fn reconnect_delay(base: Duration, max: Duration, attempts: u32) -> Duration {
    base.checked_mul(2u32.checked_pow(attempts).unwrap_or(u32::MAX))
        .map_or(max, |d| d.min(max))
}

// ---- the task ----------------------------------------------------------------------------------------

/// How a connection is opened: one fresh transport per attempt.
pub type OpenFuture = Pin<Box<dyn Future<Output = Result<Link, TransportError>> + Send>>;
pub type TransportFactory = Box<dyn FnMut() -> OpenFuture + Send>;

/// The client's tunables (`CodexAppServerClientOptions`).
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub client_version: String,
    pub reconnect_delay: Duration,
    pub max_reconnect_delay: Duration,
    pub max_reconnect_attempts: u32,
    pub request_timeout: Duration,
    pub clock: Clock,
}

impl ClientOptions {
    /// The bridge's options: base 5 s and cap 300 s, both scaled by `NOMO_TIME_SCALE`.
    pub fn for_bridge(client_version: String, time_scale: f64, clock: Clock) -> Self {
        let ms = |v: f64| Duration::from_secs_f64(scaled(v, time_scale) / 1000.0);
        Self {
            client_version,
            reconnect_delay: ms(BRIDGE_RECONNECT_DELAY_MS),
            max_reconnect_delay: ms(MAX_RECONNECT_DELAY_MS),
            max_reconnect_attempts: MAX_RECONNECT_ATTEMPTS,
            request_timeout: REQUEST_TIMEOUT,
            clock,
        }
    }
}

enum Command {
    Start(oneshot::Sender<bool>),
    Stop(oneshot::Sender<()>),
    Request {
        method: &'static str,
        params: Box<RawValue>,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Answer {
        identity: Identity,
        answers: Answers,
        reply: oneshot::Sender<AnswerResult>,
    },
    InterruptInput {
        identity: Identity,
        reply: oneshot::Sender<AnswerResult>,
    },
    InterruptTurn {
        thread_id: String,
        turn_id: String,
        reply: oneshot::Sender<TurnInterruptResult>,
    },
}

/// A handle on the client task. Cheap to clone; every call is answered even after the task ended.
#[derive(Debug, Clone)]
pub struct ClientHandle {
    commands: mpsc::UnboundedSender<Command>,
    state: watch::Receiver<State>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Command")
    }
}

#[derive(Serialize)]
struct LoadedListParams<'a> {
    cursor: Option<&'a str>,
    limit: u32,
}

#[derive(Serialize)]
struct ThreadParams<'a> {
    #[serde(rename = "threadId")]
    thread_id: &'a str,
}

#[derive(Serialize)]
struct ReadParams<'a> {
    #[serde(rename = "threadId")]
    thread_id: &'a str,
    #[serde(rename = "includeTurns")]
    include_turns: bool,
}

#[derive(Serialize)]
struct TurnParams<'a> {
    #[serde(rename = "threadId")]
    thread_id: &'a str,
    #[serde(rename = "turnId")]
    turn_id: &'a str,
}

fn raw_params<T: Serialize>(params: &T) -> Result<Box<RawValue>, String> {
    to_js_json(params)
        .ok()
        .and_then(|text| RawValue::from_string(text).ok())
        .ok_or_else(|| "Could not encode Codex RPC message".to_owned())
}

impl ClientHandle {
    /// The state right now.
    pub fn state(&self) -> State {
        *self.state.borrow()
    }

    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Command, gone: T) -> T {
        let (reply, rx) = oneshot::channel();
        if self.commands.send(make(reply)).is_err() {
            return gone;
        }
        rx.await.unwrap_or(gone)
    }

    /// Start now; `false` = unavailable now, retried in the background with back-off until `stop()`, or
    /// until the back-off gives up and parks the client (the supervisor re-arms it).
    pub async fn start(&self) -> bool {
        self.ask(Command::Start, false).await
    }

    pub async fn stop(&self) {
        self.ask(Command::Stop, ()).await;
    }

    async fn request(
        &self,
        method: &'static str,
        params: Result<Box<RawValue>, String>,
    ) -> Result<Value, String> {
        let params = params?;
        self.ask(
            |reply| Command::Request {
                method,
                params,
                reply,
            },
            Err("Codex app-server is not ready".to_owned()),
        )
        .await
    }

    /// `thread/loaded/list`: only live, in-memory threads. Call again with `next_cursor` until `None`.
    ///
    /// # Errors
    ///
    /// The RPC's failure text, or `Invalid thread/loaded/list response`.
    pub async fn list_loaded_threads(
        &self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<LoadedThreads, String> {
        let result = self
            .request(
                "thread/loaded/list",
                raw_params(&LoadedListParams { cursor, limit }),
            )
            .await?;
        let invalid = || "Invalid thread/loaded/list response".to_owned();
        let obj = result.as_object().ok_or_else(invalid)?;
        let data = obj
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?
            .iter()
            .map(|id| id.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(invalid)?;
        let next_cursor = match obj.get("nextCursor") {
            Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => return Err(invalid()),
        };
        Ok(LoadedThreads { data, next_cursor })
    }

    /// `thread/resume {threadId}`: also subscribes this connection to the thread's live events.
    ///
    /// # Errors
    ///
    /// The RPC's failure text, or `Invalid thread/resume response`.
    pub async fn resume_thread(&self, thread_id: &str) -> Result<(), String> {
        if thread_id.is_empty() {
            return Err("threadId is required".to_owned());
        }
        let result = self
            .request("thread/resume", raw_params(&ThreadParams { thread_id }))
            .await?;
        let same = result
            .get("thread")
            .filter(|t| t.is_object())
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            == Some(thread_id);
        if result.is_object() && same {
            Ok(())
        } else {
            Err("Invalid thread/resume response".to_owned())
        }
    }

    /// `thread/read {threadId, includeTurns:false}`: the runtime status without the turn history.
    ///
    /// # Errors
    ///
    /// The RPC's failure text, or `Invalid thread/read response`.
    pub async fn read_thread_status(&self, thread_id: &str) -> Result<ThreadStatus, String> {
        if thread_id.is_empty() {
            return Err("threadId is required".to_owned());
        }
        let result = self
            .request(
                "thread/read",
                raw_params(&ReadParams {
                    thread_id,
                    include_turns: false,
                }),
            )
            .await?;
        let thread = result.get("thread").filter(|t| t.is_object());
        let status = thread
            .and_then(|t| t.get("status"))
            .and_then(parse_thread_status);
        match (
            thread.and_then(|t| t.get("id")).and_then(Value::as_str),
            status,
        ) {
            (Some(id), Some(status)) if id == thread_id => Ok(status),
            _ => Err("Invalid thread/read response".to_owned()),
        }
    }

    /// Answer one pending prompt with the exact app-server identity.
    pub async fn answer_user_input(&self, identity: Identity, answers: Answers) -> AnswerResult {
        self.ask(
            |reply| Command::Answer {
                identity,
                answers,
                reply,
            },
            AnswerResult::Stale,
        )
        .await
    }

    /// The Codex TUI's escape for a prompt: interrupt its turn (`turn/interrupt`). Never `Invalid`.
    pub async fn interrupt_user_input(&self, identity: Identity) -> AnswerResult {
        self.ask(
            |reply| Command::InterruptInput { identity, reply },
            AnswerResult::Stale,
        )
        .await
    }

    /// The phone's "Interrupt": `turn/interrupt` for a running turn, no prompt involved.
    pub async fn interrupt_turn(&self, thread_id: &str, turn_id: &str) -> TurnInterruptResult {
        self.ask(
            |reply| Command::InterruptTurn {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                reply,
            },
            TurnInterruptResult::Unavailable,
        )
        .await
    }
}

/// Start the client task (stopped until `start()`). Returns its handle and its event stream.
pub fn spawn_client(
    options: ClientOptions,
    factory: TransportFactory,
) -> (ClientHandle, mpsc::UnboundedReceiver<ClientEvent>) {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (state_tx, state) = watch::channel(State::Stopped);
    let (events, event_rx) = mpsc::unbounded_channel();
    let (internal_tx, internal_rx) = mpsc::unbounded_channel();
    let actor = Actor {
        options,
        factory,
        state_tx,
        events,
        internal_tx,
        should_run: false,
        epoch: 0,
        link: None,
        opening: None,
        connect_epoch: None,
        connect_waiters: Vec::new(),
        reconnect_at: None,
        reconnect_attempts: 0,
        next_rpc_id: 1,
        pending_rpc: IndexMap::new(),
        pending_input: IndexMap::new(),
    };
    tokio::spawn(actor.run(command_rx, internal_rx));
    (ClientHandle { commands, state }, event_rx)
}

/// What to do with a response to one of our requests.
enum RpcKind {
    Caller(oneshot::Sender<Result<Value, String>>),
    Initialize {
        epoch: u64,
    },
    InterruptInput {
        identity: Identity,
        reply: oneshot::Sender<AnswerResult>,
    },
    InterruptTurn(oneshot::Sender<TurnInterruptResult>),
}

/// One request on the wire: `{method, id, params}`.
#[derive(Serialize)]
struct Wire<'a> {
    method: &'a str,
    id: u64,
    params: &'a RawValue,
}

struct PendingRpc {
    method: &'static str,
    deadline: Instant,
    kind: RpcKind,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "the four flags are TypeScript's PendingUserInput, each read on its own by the answer/interrupt rules"
)]
struct PendingInput {
    request: Arc<UserInputRequest>,
    response_sent: bool,
    /// A turn/interrupt was put on the wire. Sticky: the interrupt may have landed even if the reply did not.
    interrupt_attempted: bool,
    /// app-server acknowledged the turn/interrupt.
    interrupt_confirmed: bool,
    /// A turn/interrupt is on the wire right now.
    interrupt_in_flight: bool,
    /// Local mirror of app-server's `autoResolutionMs` deadline.
    expires_at: Option<Instant>,
}

impl PendingInput {
    fn attribution(&self) -> Resolution {
        if self.response_sent {
            Resolution::ResponseSent
        } else if self.interrupt_attempted {
            Resolution::InterruptSent
        } else {
            Resolution::ServerCleared
        }
    }
}

/// Continuations of writes and opens the task does not wait on inline.
enum Internal {
    SendFailed {
        id: u64,
        error: String,
    },
    InitializedSent {
        epoch: u64,
        result: Result<(), TransportError>,
    },
    AnswerSent {
        epoch: u64,
        result: Result<(), TransportError>,
        reply: oneshot::Sender<AnswerResult>,
    },
}

struct ActiveLink {
    epoch: u64,
    tx: mpsc::UnboundedSender<Outbound>,
    rx: mpsc::Receiver<LinkEvent>,
}

struct Opening {
    epoch: u64,
    future: OpenFuture,
}

struct Actor {
    options: ClientOptions,
    factory: TransportFactory,
    state_tx: watch::Sender<State>,
    events: mpsc::UnboundedSender<ClientEvent>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    should_run: bool,
    epoch: u64,
    link: Option<ActiveLink>,
    opening: Option<Opening>,
    /// The epoch of the connect attempt in flight (TypeScript's shared `connectPromise`).
    connect_epoch: Option<u64>,
    connect_waiters: Vec<oneshot::Sender<bool>>,
    reconnect_at: Option<Instant>,
    /// Consecutive failed connects since the last successful handshake (drives the back-off).
    reconnect_attempts: u32,
    next_rpc_id: u64,
    pending_rpc: IndexMap<u64, PendingRpc>,
    pending_input: IndexMap<String, PendingInput>,
}

enum Wake {
    Link(Option<LinkEvent>),
    Opened(u64, Result<Link, TransportError>),
    Internal(Internal),
    Command(Option<Command>),
    Timer,
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut internal: mpsc::UnboundedReceiver<Internal>,
    ) {
        loop {
            let deadline = self.next_deadline();
            let wake = tokio::select! {
                biased;
                // Continuations first: in TypeScript they were microtasks, which run before the next I/O event.
                Some(event) = internal.recv() => Wake::Internal(event),
                event = async { self.link.as_mut()?.rx.recv().await }, if self.link.is_some() => Wake::Link(event),
                opened = async {
                    let Some(opening) = self.opening.as_mut() else { return std::future::pending().await };
                    (opening.epoch, opening.future.as_mut().await)
                }, if self.opening.is_some() => Wake::Opened(opened.0, opened.1),
                command = commands.recv() => Wake::Command(command),
                () = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                }, if deadline.is_some() => Wake::Timer,
            };
            match wake {
                Wake::Link(Some(LinkEvent::Message(message))) => self.on_message(&message),
                Wake::Link(Some(LinkEvent::Closed(error))) => {
                    if let Some(error) = error {
                        self.report(error.to_string());
                    }
                    self.on_link_closed();
                }
                Wake::Link(None) => self.on_link_closed(),
                Wake::Opened(epoch, result) => {
                    self.opening = None;
                    self.on_opened(epoch, result);
                }
                Wake::Internal(event) => self.on_internal(event),
                Wake::Command(None) => return, // every handle is gone
                Wake::Command(Some(command)) => self.on_command(command),
                Wake::Timer => self.fire_timers(),
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let rpc = self.pending_rpc.values().map(|p| p.deadline);
        let input = self.pending_input.values().filter_map(|p| p.expires_at);
        rpc.chain(input).chain(self.reconnect_at).min()
    }

    fn set_state(&mut self, state: State) {
        if *self.state_tx.borrow() == state {
            return;
        }
        self.state_tx.send_replace(state);
        let _ = self.events.send(ClientEvent::State(state));
    }

    fn state(&self) -> State {
        *self.state_tx.borrow()
    }

    fn report(&self, message: String) {
        let _ = self.events.send(ClientEvent::Error(message));
    }

    // ---- connecting ----

    fn connect(&mut self, waiter: Option<oneshot::Sender<bool>>) {
        if !self.should_run {
            if let Some(w) = waiter {
                let _ = w.send(false);
            }
            return;
        }
        if self.state() == State::Ready {
            if let Some(w) = waiter {
                let _ = w.send(true);
            }
            return;
        }
        if let Some(w) = waiter {
            self.connect_waiters.push(w);
        }
        if self.connect_epoch.is_some() {
            return;
        }
        self.set_state(State::Connecting);
        self.epoch += 1;
        self.connect_epoch = Some(self.epoch);
        // BOUNDED like every request (NOM-265): a proxy that never answers the upgrade (a wedged `codex
        // app-server proxy`) otherwise kept this open pending for good, the client Connecting with no error
        // and no reconnect until the helper restarted. Dropping the timed-out open abandons the upgrade,
        // and the transport stops that proxy.
        let open = (self.factory)();
        let limit = self.options.request_timeout;
        self.opening = Some(Opening {
            epoch: self.epoch,
            future: Box::pin(async move {
                tokio::time::timeout(limit, open)
                    .await
                    .unwrap_or(Err(TransportError::UpgradeTimeout))
            }),
        });
    }

    fn finish_connect(&mut self, epoch: u64, ok: bool) {
        if self.connect_epoch != Some(epoch) {
            return;
        }
        self.connect_epoch = None;
        for waiter in self.connect_waiters.drain(..) {
            let _ = waiter.send(ok);
        }
    }

    fn on_opened(&mut self, epoch: u64, result: Result<Link, TransportError>) {
        match result {
            Err(error) => {
                self.report(error.to_string());
                self.disconnect(epoch, Resolution::ConnectionLost, true);
                self.finish_connect(epoch, false);
            }
            Ok(link) => {
                // A stop()/reconnect that raced this open owns the lifecycle now: this transport is
                // orphaned and is closed here (dropping it), or its child would outlive us.
                if epoch != self.epoch || !self.should_run {
                    drop(link);
                    self.finish_connect(epoch, false);
                    return;
                }
                self.link = Some(ActiveLink {
                    epoch,
                    tx: link.tx,
                    rx: link.rx,
                });
                let params = raw_params(&serde_json::json!({
                    "clientInfo": {
                        "name": CLIENT_NAME,
                        "title": CLIENT_TITLE,
                        "version": self.options.client_version,
                    },
                    "capabilities": { "experimentalApi": true, "requestAttestation": false },
                }));
                match params {
                    Ok(params) => {
                        self.rpc("initialize", &params, RpcKind::Initialize { epoch }, true);
                    }
                    Err(e) => self.fail_rpc(RpcKind::Initialize { epoch }, e),
                }
            }
        }
    }

    fn on_initialized(&mut self, epoch: u64, result: Result<Value, String>) {
        match result {
            Ok(_) => {
                if epoch != self.epoch
                    || self.link.as_ref().map(|l| l.epoch) != Some(epoch)
                    || !self.should_run
                {
                    if self.link.as_ref().map(|l| l.epoch) == Some(epoch) {
                        self.link = None;
                    }
                    self.finish_connect(epoch, false);
                    return;
                }
                let (done, rx) = oneshot::channel();
                self.send_text(r#"{"method":"initialized"}"#.to_owned(), done);
                let internal = self.internal_tx.clone();
                tokio::spawn(async move {
                    let result = rx.await.unwrap_or(Err(TransportError::Closed));
                    let _ = internal.send(Internal::InitializedSent { epoch, result });
                });
            }
            Err(error) => {
                self.report(error);
                self.disconnect(epoch, Resolution::ConnectionLost, true);
                if self.link.as_ref().map(|l| l.epoch) == Some(epoch) {
                    self.link = None;
                }
                self.finish_connect(epoch, false);
            }
        }
    }

    // ---- requests ----

    fn send_text(&self, json: String, done: oneshot::Sender<Result<(), TransportError>>) {
        match &self.link {
            Some(link) => {
                if let Err(mpsc::error::SendError(Outbound::Text { done, .. })) =
                    link.tx.send(Outbound::Text { json, done })
                {
                    let _ = done.send(Err(TransportError::NotOpen));
                }
            }
            None => {
                let _ = done.send(Err(TransportError::NotOpen));
            }
        }
    }

    fn rpc(
        &mut self,
        method: &'static str,
        params: &RawValue,
        kind: RpcKind,
        during_initialize: bool,
    ) {
        if self.link.is_none() || (!during_initialize && self.state() != State::Ready) {
            self.fail_rpc(kind, "Codex app-server is not ready".to_owned());
            return;
        }
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        let Ok(json) = to_js_json(&Wire { method, id, params }) else {
            self.fail_rpc(kind, "Could not encode Codex RPC message".to_owned());
            return;
        };
        self.pending_rpc.insert(
            id,
            PendingRpc {
                method,
                deadline: Instant::now() + self.options.request_timeout,
                kind,
            },
        );
        let (done, rx) = oneshot::channel();
        self.send_text(json, done);
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let error = match rx.await {
                Ok(Ok(())) => return,
                Ok(Err(error)) => error,
                Err(_) => TransportError::Closed,
            };
            let _ = internal.send(Internal::SendFailed {
                id,
                error: error.to_string(),
            });
        });
    }

    fn complete_rpc(&mut self, kind: RpcKind, result: Result<Value, String>) {
        match kind {
            RpcKind::Caller(reply) => {
                let _ = reply.send(result);
            }
            RpcKind::Initialize { epoch } => self.on_initialized(epoch, result),
            RpcKind::InterruptInput { identity, reply } => {
                let entry = self
                    .pending_input
                    .get_mut(&identity.request_id.key())
                    .filter(|p| p.request.identity == identity);
                match result {
                    Ok(_) => {
                        if let Some(entry) = entry {
                            entry.interrupt_in_flight = false;
                            entry.interrupt_confirmed = true;
                        }
                        let _ = reply.send(AnswerResult::Sent);
                    }
                    Err(error) => {
                        // Unconfirmed only: `interrupt_attempted` stays set (attribution); a retry stays possible.
                        if let Some(entry) = entry {
                            entry.interrupt_in_flight = false;
                        }
                        self.report(error);
                        let _ = reply.send(AnswerResult::TransportError);
                    }
                }
            }
            RpcKind::InterruptTurn(reply) => {
                let outcome = match result {
                    Ok(_) => TurnInterruptResult::Sent,
                    Err(error) => {
                        self.report(error);
                        TurnInterruptResult::Failed
                    }
                };
                let _ = reply.send(outcome);
            }
        }
    }

    fn fail_rpc(&mut self, kind: RpcKind, error: String) {
        self.complete_rpc(kind, Err(error));
    }

    // ---- inbound ----

    fn on_message(&mut self, message: &Value) {
        match classify(message) {
            Incoming::NotAnObject => self.report("Non-object JSON-RPC message".to_owned()),
            Incoming::UserInput { id, params } => self.on_user_input(id, params),
            Incoming::Resolved { params } => self.on_server_request_resolved(params),
            Incoming::Response { id, outcome } => {
                let RequestId::Num(n) = id else { return };
                // Our ids are whole numbers from 1; any other id is nobody's (a late or foreign reply).
                if !(n >= 1.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0) {
                    return;
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "checked above: a whole number in 1..=2^53-1"
                )]
                let id = n as u64;
                let Some(pending) = self.pending_rpc.shift_remove(&id) else {
                    return; // a late response after timeout/disconnect
                };
                let outcome = outcome.cloned();
                self.complete_rpc(pending.kind, outcome);
            }
            Incoming::Ignored => {}
        }
    }

    fn on_user_input(&mut self, id: RequestId, params: &Value) {
        if self.state() != State::Ready {
            // Fail open, but never silently: a request arriving between initialize and ready is dropped
            // and the phone will never see that prompt.
            self.report(
                "Dropped item/tool/requestUserInput before the connection was ready".to_owned(),
            );
            return;
        }
        let Some(parsed) = parse_user_input_params(params) else {
            self.report("Invalid item/tool/requestUserInput payload".to_owned());
            return;
        };
        let key = id.key();
        if let Some(existing) = self.pending_input.get(&key) {
            // app-server reuses numeric request ids. An entry we already answered/interrupted but whose
            // serverRequest/resolved never arrived must not block the id forever: the new request IS the
            // proof the old one closed. Retire it and take the id. A genuinely live duplicate is a protocol
            // violation: report it and keep the live request (dropping it is fail-open).
            if existing.response_sent || existing.interrupt_attempted {
                let resolution = existing.attribution();
                self.resolve_pending(&key, resolution);
            } else {
                self.report("Duplicate app-server request id".to_owned());
                return;
            }
        }
        if self.pending_input.len() >= MAX_PENDING_USER_INPUT {
            self.report("Dropped item/tool/requestUserInput: too many pending requests".to_owned());
            return;
        }
        let request = Arc::new(UserInputRequest {
            identity: Identity {
                connection_epoch: self.epoch,
                request_id: id,
                thread_id: parsed.thread_id,
                turn_id: parsed.turn_id,
                item_id: parsed.item_id,
            },
            questions: parsed.questions,
            auto_resolution_ms: parsed.auto_resolution_ms,
            received_at_ms: self.options.clock.now().0,
        });
        // app-server drops the prompt on its own once autoResolutionMs elapses. Mirror that deadline
        // locally so a phone card can never outlive the prompt it points at (the resolved notification for
        // an auto-resolved request is not guaranteed to reach us).
        let expires_at = request
            .auto_resolution_ms
            .map(|ms| Instant::now() + node_timeout(ms));
        self.pending_input.insert(
            key,
            PendingInput {
                request: Arc::clone(&request),
                response_sent: false,
                interrupt_attempted: false,
                interrupt_confirmed: false,
                interrupt_in_flight: false,
                expires_at,
            },
        );
        let _ = self.events.send(ClientEvent::Request(request));
    }

    fn on_server_request_resolved(&mut self, params: &Value) {
        let Some(params) = params.as_object() else {
            return;
        };
        let (Some(id), Some(thread_id)) = (
            RequestId::parse(params.get("requestId")),
            params.get("threadId").and_then(Value::as_str),
        ) else {
            return;
        };
        let key = id.key();
        let Some(pending) = self.pending_input.get(&key) else {
            return;
        };
        if pending.request.identity.thread_id != thread_id {
            // Deliberately keep the live request: a resolution naming another thread is not authoritative
            // over this one, and honouring it would retire a phone card whose prompt is still waiting. The
            // entry is still bounded: autoResolutionMs expiry, a same-id reuse, or disconnect clears it.
            self.report("serverRequest/resolved identity mismatch".to_owned());
            return;
        }
        let resolution = pending.attribution();
        self.resolve_pending(&key, resolution);
    }

    /// Remove one pending prompt and notify exactly once.
    fn resolve_pending(&mut self, key: &str, resolution: Resolution) {
        if let Some(pending) = self.pending_input.shift_remove(key) {
            let _ = self
                .events
                .send(ClientEvent::Resolved(pending.request, resolution));
        }
    }

    fn on_link_closed(&mut self) {
        let Some(epoch) = self.link.as_ref().map(|l| l.epoch) else {
            return;
        };
        self.disconnect(epoch, Resolution::ConnectionLost, true);
    }

    fn disconnect(&mut self, epoch: u64, resolution: Resolution, reconnect: bool) {
        if epoch != self.epoch {
            return;
        }
        self.link = None;
        let rejected: Vec<RpcKind> = self.pending_rpc.drain(..).map(|(_, p)| p.kind).collect();
        let inputs: Vec<PendingInput> = self.pending_input.drain(..).map(|(_, p)| p).collect();
        for pending in inputs {
            let _ = self
                .events
                .send(ClientEvent::Resolved(pending.request, resolution));
        }
        if self.should_run {
            self.set_state(State::Disconnected);
            if reconnect {
                self.schedule_reconnect();
            }
        }
        // After the bookkeeping, as TypeScript's rejections ran as later microtasks.
        for kind in rejected {
            self.fail_rpc(kind, "Codex app-server disconnected".to_owned());
        }
    }

    /// Exponential back-off, reset by a successful handshake. Every attempt spawns a fresh `codex` child,
    /// so a permanently unavailable app-server must not be retried on a fixed short interval forever.
    fn schedule_reconnect(&mut self) {
        if self.reconnect_at.is_some() {
            return;
        }
        if self.reconnect_attempts >= self.options.max_reconnect_attempts {
            // Park in a clean, restartable state: no transport, no timer, should_run=false. The supervisor
            // re-arms us by calling start() again on a later sweep.
            self.should_run = false;
            self.report(format!(
                "Codex app-server reconnect gave up after {} consecutive failures",
                self.reconnect_attempts
            ));
            self.set_state(State::Stopped);
            return;
        }
        let delay = reconnect_delay(
            self.options.reconnect_delay,
            self.options.max_reconnect_delay,
            self.reconnect_attempts,
        );
        self.reconnect_attempts += 1;
        self.reconnect_at = Some(Instant::now() + delay);
    }

    fn fire_timers(&mut self) {
        let now = Instant::now();
        let timed_out: Vec<u64> = self
            .pending_rpc
            .iter()
            .filter(|(_, p)| p.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in timed_out {
            if let Some(pending) = self.pending_rpc.shift_remove(&id) {
                let method = pending.method;
                self.fail_rpc(pending.kind, format!("{method} timed out"));
            }
        }
        let expired: Vec<String> = self
            .pending_input
            .iter()
            .filter(|(_, p)| p.expires_at.is_some_and(|at| at <= now))
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            let resolution = self.pending_input.get(&key).map(PendingInput::attribution);
            if let Some(resolution) = resolution {
                self.resolve_pending(&key, resolution);
            }
        }
        if self.reconnect_at.is_some_and(|at| at <= now) {
            self.reconnect_at = None;
            self.connect(None);
        }
    }

    fn on_internal(&mut self, event: Internal) {
        match event {
            Internal::SendFailed { id, error } => {
                if let Some(pending) = self.pending_rpc.shift_remove(&id) {
                    self.fail_rpc(pending.kind, error);
                }
            }
            Internal::InitializedSent { epoch, result } => match result {
                // The live link must still be this connect's (as `on_initialized` asks): a Closed handled
                // between the write and this continuation already dropped it without bumping the epoch,
                // and a Ready with no link would make every later `connect()` return early (NOM-260).
                Ok(())
                    if epoch == self.epoch
                        && self.link.as_ref().map(|l| l.epoch) == Some(epoch)
                        && self.should_run =>
                {
                    self.reconnect_attempts = 0; // a completed handshake resets the back-off
                    self.set_state(State::Ready);
                    self.finish_connect(epoch, true);
                }
                Ok(()) => self.finish_connect(epoch, false),
                Err(error) => {
                    self.report(error.to_string());
                    self.disconnect(epoch, Resolution::ConnectionLost, true);
                    self.finish_connect(epoch, false);
                }
            },
            Internal::AnswerSent {
                epoch,
                result,
                reply,
            } => match result {
                Ok(()) => {
                    let _ = reply.send(AnswerResult::Sent);
                }
                Err(error) => {
                    self.report(error.to_string());
                    self.disconnect(epoch, Resolution::ConnectionLost, true);
                    let _ = reply.send(AnswerResult::TransportError);
                }
            },
        }
    }

    // ---- commands ----

    fn on_command(&mut self, command: Command) {
        match command {
            Command::Start(reply) => {
                self.should_run = true;
                self.reconnect_attempts = 0;
                self.connect(Some(reply));
            }
            Command::Stop(reply) => {
                self.stop();
                let _ = reply.send(());
            }
            Command::Request {
                method,
                params,
                reply,
            } => {
                self.rpc(method, &params, RpcKind::Caller(reply), false);
            }
            Command::Answer {
                identity,
                answers,
                reply,
            } => self.answer(&identity, &answers, reply),
            Command::InterruptInput { identity, reply } => self.interrupt_input(identity, reply),
            Command::InterruptTurn {
                thread_id,
                turn_id,
                reply,
            } => {
                if self.state() != State::Ready || self.link.is_none() {
                    let _ = reply.send(TurnInterruptResult::Unavailable);
                    return;
                }
                match raw_params(&TurnParams {
                    thread_id: &thread_id,
                    turn_id: &turn_id,
                }) {
                    Ok(params) => self.rpc(
                        "turn/interrupt",
                        &params,
                        RpcKind::InterruptTurn(reply),
                        false,
                    ),
                    Err(_) => {
                        let _ = reply.send(TurnInterruptResult::Failed);
                    }
                }
            }
        }
    }

    fn stop(&mut self) {
        self.should_run = false;
        self.reconnect_attempts = 0;
        self.reconnect_at = None;
        self.disconnect(self.epoch, Resolution::ConnectionLost, false);
        // Invalidate any connect still in flight: its transport is orphaned by the epoch bump (dropping
        // the open stops its child), and a later start() must never be handed the dead attempt.
        self.epoch += 1;
        self.opening = None;
        if let Some(epoch) = self.connect_epoch {
            self.finish_connect(epoch, false);
        }
        self.link = None;
        self.set_state(State::Stopped);
    }

    fn pending_for(&self, identity: &Identity) -> Option<&PendingInput> {
        self.pending_input
            .get(&identity.request_id.key())
            .filter(|p| p.request.identity == *identity)
    }

    fn answer(
        &mut self,
        identity: &Identity,
        answers: &Answers,
        reply: oneshot::Sender<AnswerResult>,
    ) {
        let Some(pending) = self.pending_for(identity) else {
            let _ = reply.send(AnswerResult::Stale);
            return;
        };
        if pending.response_sent || pending.interrupt_confirmed || pending.interrupt_in_flight {
            let _ = reply.send(AnswerResult::AlreadySent);
            return;
        }
        if !valid_answers(&pending.request.questions, answers) {
            let _ = reply.send(AnswerResult::Invalid);
            return;
        }
        if self.state() != State::Ready
            || identity.connection_epoch != self.epoch
            || self.link.is_none()
        {
            let _ = reply.send(AnswerResult::Stale);
            return;
        }
        let mut wire = JsonObject::new();
        for question in &pending.request.questions {
            let picks: Vec<Value> = answers.get(&question.id).map_or_else(Vec::new, |a| {
                a.iter().map(|s| Value::String(s.clone())).collect()
            });
            let mut inner = JsonObject::new();
            inner.insert("answers".to_owned(), Value::Array(picks));
            set_key(&mut wire, &question.id, Value::Object(inner));
        }
        // A JavaScript object lists integer-like keys first: the wire keeps that order.
        let mut wire = Value::Object(wire);
        js_property_order(&mut wire);
        let mut message = JsonObject::new();
        message.insert("id".to_owned(), identity.request_id.to_json());
        let mut result = JsonObject::new();
        result.insert("answers".to_owned(), wire);
        message.insert("result".to_owned(), Value::Object(result));
        let Ok(json) = to_js_json(&message) else {
            let _ = reply.send(AnswerResult::TransportError);
            return;
        };
        if let Some(entry) = self.pending_input.get_mut(&identity.request_id.key()) {
            entry.response_sent = true;
        }
        let (done, rx) = oneshot::channel();
        self.send_text(json, done);
        let internal = self.internal_tx.clone();
        let epoch = self.epoch;
        tokio::spawn(async move {
            let result = rx.await.unwrap_or(Err(TransportError::Closed));
            let _ = internal.send(Internal::AnswerSent {
                epoch,
                result,
                reply,
            });
        });
    }

    fn interrupt_input(&mut self, identity: Identity, reply: oneshot::Sender<AnswerResult>) {
        let Some(pending) = self.pending_for(&identity) else {
            let _ = reply.send(AnswerResult::Stale);
            return;
        };
        if pending.response_sent || pending.interrupt_confirmed || pending.interrupt_in_flight {
            let _ = reply.send(AnswerResult::AlreadySent);
            return;
        }
        if self.state() != State::Ready
            || identity.connection_epoch != self.epoch
            || self.link.is_none()
        {
            let _ = reply.send(AnswerResult::Stale);
            return;
        }
        let Ok(params) = raw_params(&TurnParams {
            thread_id: &identity.thread_id,
            turn_id: &identity.turn_id,
        }) else {
            let _ = reply.send(AnswerResult::TransportError);
            return;
        };
        // The TUI does not synthesise a fake answer when the user rejects this prompt: it issues the
        // documented turn/interrupt, which clears the pending server request and finishes the turn as
        // interrupted. Mark the ATTEMPT before sending so serverRequest/resolved is attributed to us: a
        // timed-out reply does not mean the interrupt failed to land, and reporting such a turn as
        // "server-cleared" would retire a card the user actually denied.
        if let Some(entry) = self.pending_input.get_mut(&identity.request_id.key()) {
            entry.interrupt_attempted = true;
            entry.interrupt_in_flight = true;
        }
        self.rpc(
            "turn/interrupt",
            &params,
            RpcKind::InterruptInput { identity, reply },
            false,
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::json;

    /// The test side of one connection attempt.
    pub(crate) struct Fake {
        pub out_rx: mpsc::UnboundedReceiver<Outbound>,
        pub in_tx: mpsc::Sender<LinkEvent>,
    }

    impl Fake {
        /// The next message the client wrote (its write succeeds).
        pub async fn sent(&mut self) -> Value {
            match self.out_rx.recv().await {
                Some(Outbound::Text { json, done }) => {
                    let _ = done.send(Ok(()));
                    serde_json::from_str(&json).unwrap()
                }
                other => panic!("expected a message, got {other:?}"),
            }
        }
        pub async fn receive(&self, message: Value) {
            self.in_tx.send(LinkEvent::Message(message)).await.unwrap();
        }
        pub async fn disconnect(&self, error: Option<TransportError>) {
            let _ = self.in_tx.send(LinkEvent::Closed(error)).await;
        }
    }

    pub(crate) type Attempt = oneshot::Sender<Result<Link, TransportError>>;

    pub(crate) fn accept(attempt: Attempt) -> Fake {
        let (tx, out_rx) = mpsc::unbounded_channel();
        let (in_tx, rx) = mpsc::channel(64);
        attempt.send(Ok(Link { tx, rx })).ok().unwrap();
        Fake { out_rx, in_tx }
    }

    pub(crate) fn factory() -> (TransportFactory, mpsc::UnboundedReceiver<Attempt>) {
        let (attempts_tx, attempts) = mpsc::unbounded_channel::<Attempt>();
        let factory: TransportFactory = Box::new(move || {
            let (tx, rx) = oneshot::channel();
            let _ = attempts_tx.send(tx);
            Box::pin(async move { rx.await.unwrap_or(Err(TransportError::Closed)) })
        });
        (factory, attempts)
    }

    struct H {
        client: ClientHandle,
        events: mpsc::UnboundedReceiver<ClientEvent>,
        attempts: mpsc::UnboundedReceiver<Attempt>,
    }

    fn options() -> ClientOptions {
        ClientOptions {
            client_version: "1.4.0-test".to_owned(),
            reconnect_delay: Duration::from_millis(1000),
            max_reconnect_delay: Duration::from_millis(300_000),
            max_reconnect_attempts: 10,
            request_timeout: REQUEST_TIMEOUT,
            clock: Clock::real(),
        }
    }

    fn harness(options: ClientOptions) -> H {
        let (factory, attempts) = factory();
        let (client, events) = spawn_client(options, factory);
        H {
            client,
            events,
            attempts,
        }
    }

    async fn initialize(h: &mut H) -> Fake {
        let client = h.client.clone();
        let started = tokio::spawn(async move { client.start().await });
        let mut fake = accept(h.attempts.recv().await.unwrap());
        let init = fake.sent().await;
        assert_eq!(init["method"], "initialize");
        assert_eq!(
            init["params"],
            json!({
                "clientInfo": { "name": "nomo", "title": "Nomo Remote Input", "version": "1.4.0-test" },
                "capabilities": { "experimentalApi": true, "requestAttestation": false },
            })
        );
        fake.receive(json!({ "id": init["id"], "result": { "userAgent": "codex" } }))
            .await;
        assert_eq!(fake.sent().await, json!({ "method": "initialized" }));
        assert!(started.await.unwrap());
        assert_eq!(h.client.state(), State::Ready);
        fake
    }

    fn request_params() -> Value {
        json!({
            "threadId": "thread-1", "turnId": "turn-1", "itemId": "item-1",
            "questions": [{
                "id": "scope", "header": "Scope", "question": "How much should I change?",
                "isOther": false, "isSecret": false,
                "options": [
                    { "label": "Fast", "description": "Smallest change" },
                    { "label": "Thorough", "description": "Include hardening" },
                ],
            }],
            "autoResolutionMs": null,
        })
    }

    fn answers(id: &str, picks: &[&str]) -> Answers {
        let mut map = Answers::new();
        map.insert(
            id.to_owned(),
            picks.iter().map(|s| (*s).to_owned()).collect(),
        );
        map
    }

    /// The next request event, skipping state changes.
    async fn next_request(h: &mut H) -> Arc<UserInputRequest> {
        loop {
            match h.events.recv().await.unwrap() {
                ClientEvent::Request(r) => return r,
                ClientEvent::Error(e) => panic!("unexpected error {e}"),
                _ => {}
            }
        }
    }

    async fn next_resolution(h: &mut H) -> (Arc<UserInputRequest>, Resolution) {
        loop {
            if let ClientEvent::Resolved(r, res) = h.events.recv().await.unwrap() {
                return (r, res);
            }
        }
    }

    async fn next_error(h: &mut H) -> String {
        loop {
            if let ClientEvent::Error(e) = h.events.recv().await.unwrap() {
                return e;
            }
        }
    }

    #[test]
    fn ledger_codex_rpc_rows() {
        let mut seen = 0;
        for row in rows("ledger-codex-rpc.json") {
            let name = str_at(&row, "/name");
            let expected = &row["expected"];
            if name.starts_with("parseThreadStatus") {
                let got = parse_thread_status(&row["input"]["status"]);
                let want = match expected.get("type").and_then(Value::as_str) {
                    None => None,
                    Some("idle") => Some(ThreadStatus::Idle),
                    Some("notLoaded") => Some(ThreadStatus::NotLoaded),
                    Some("systemError") => Some(ThreadStatus::SystemError),
                    Some(_) => Some(ThreadStatus::Active {
                        waiting_on_user_input: expected["activeFlags"]
                            .as_array()
                            .unwrap()
                            .contains(&json!("waitingOnUserInput")),
                    }),
                };
                assert_eq!(got, want, "{name}");
            } else if name.starts_with("parseUserInputParams") {
                let got = parse_user_input_params(&row["input"]["params"])
                    .map(|p| to_js_json(&p).unwrap());
                let want = (!expected.is_null()).then(|| to_js_json(expected).unwrap());
                assert_eq!(got, want, "{name}");
            } else if name.starts_with("validAnswers") {
                let questions: Vec<UserInputQuestion> = row["input"]["questions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|q| parse_question(q).unwrap())
                    .collect();
                let mut map = Answers::new();
                for (k, v) in row["input"]["answers"].as_object().unwrap() {
                    map.insert(
                        k.clone(),
                        v.as_array()
                            .unwrap()
                            .iter()
                            .map(|s| s.as_str().unwrap().to_owned())
                            .collect(),
                    );
                }
                assert_eq!(
                    Value::Bool(valid_answers(&questions, &map)),
                    *expected,
                    "{name}"
                );
            } else {
                panic!("unknown row {name}");
            }
            seen += 1;
        }
        assert_eq!(seen, 28);
    }

    #[test]
    fn classification_and_timers() {
        assert_eq!(classify(&json!([1])), Incoming::NotAnObject);
        assert_eq!(
            classify(&json!({"method": "item/tool/requestUserInput"})),
            Incoming::Ignored
        );
        assert_eq!(
            classify(&json!({"method": "serverRequest/resolved", "id": 1})),
            Incoming::Ignored
        );
        assert_eq!(
            classify(&json!({"id": 3, "error": {"code": -32600, "message": "no"}})),
            Incoming::Response {
                id: RequestId::Num(3.0),
                outcome: Err("Codex RPC -32600: no".to_owned())
            }
        );
        assert_eq!(
            classify(&json!({"id": "x"})),
            Incoming::Response {
                id: RequestId::Str("x".to_owned()),
                outcome: Err("Malformed Codex RPC response".to_owned())
            }
        );
        assert_eq!(RequestId::Num(7.0).key(), "number:7");
        assert_ne!(
            RequestId::Num(7.0).key(),
            RequestId::Str("7".to_owned()).key()
        );
        assert_eq!(node_timeout(0.0), Duration::from_millis(1));
        assert_eq!(node_timeout(3e9), Duration::from_millis(1));
        assert_eq!(node_timeout(30_000.0), Duration::from_secs(30));
        let ms = Duration::from_millis;
        let delays: Vec<_> = (0..5)
            .map(|n| reconnect_delay(ms(100), ms(400), n))
            .collect();
        assert_eq!(delays, [ms(100), ms(200), ms(400), ms(400), ms(400)]);
        assert_eq!(reconnect_delay(ms(5000), ms(300_000), 40), ms(300_000));
        let bridge = ClientOptions::for_bridge("v".to_owned(), 0.01, Clock::real());
        assert_eq!(
            (bridge.reconnect_delay, bridge.max_reconnect_delay),
            (ms(50), ms(3000))
        );
    }

    /// HD-2651 (NOM-265): a proxy that never answers the websocket upgrade (a wedged `codex app-server
    /// proxy`) left the client Connecting for good: no error, no reconnect, the bridge dead until the
    /// helper restarted. The open is bounded like every request; the abandoned attempt is dropped, which
    /// stops its proxy (the transport's upgrade-abandoned exit).
    #[tokio::test(flavor = "current_thread")]
    async fn an_open_that_never_completes_times_out_and_reconnects() {
        let mut opts = options();
        opts.request_timeout = Duration::from_millis(300);
        opts.reconnect_delay = Duration::from_millis(100);
        let mut h = harness(opts);
        let client = h.client.clone();
        let started = tokio::spawn(async move { client.start().await });
        let first = h.attempts.recv().await.unwrap(); // held open: the proxy never answers
        let start = tokio::time::timeout(Duration::from_secs(5), started).await;
        assert!(matches!(start, Ok(Ok(false))), "{start:?}");
        assert!(first.is_closed(), "the abandoned open was dropped");
        assert_eq!(
            next_error(&mut h).await,
            TransportError::UpgradeTimeout.to_string()
        );
        let second = tokio::time::timeout(Duration::from_secs(5), h.attempts.recv()).await;
        assert!(matches!(second, Ok(Some(_))), "a reconnect was scheduled");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn initializes_lists_loaded_threads_reads_status_and_resumes() {
        let mut h = harness(options());
        let mut fake = initialize(&mut h).await;
        let c = h.client.clone();
        let listed = tokio::spawn(async move { c.list_loaded_threads(None, 100).await });
        assert_eq!(
            fake.sent().await,
            json!({"method": "thread/loaded/list", "id": 2, "params": {"cursor": null, "limit": 100}})
        );
        fake.receive(json!({"id": 2, "result": {"data": ["a", "b"], "nextCursor": "p1"}}))
            .await;
        assert_eq!(
            listed.await.unwrap(),
            Ok(LoadedThreads {
                data: vec!["a".into(), "b".into()],
                next_cursor: Some("p1".into())
            })
        );

        let c = h.client.clone();
        let read = tokio::spawn(async move { c.read_thread_status("thread-1").await });
        assert_eq!(
            fake.sent().await,
            json!({"method": "thread/read", "id": 3, "params": {"threadId": "thread-1", "includeTurns": false}})
        );
        fake.receive(json!({"id": 3, "result": {"thread": {"id": "thread-1", "preview": "", "status": {"type": "active", "activeFlags": ["waitingOnUserInput"]}}}})).await;
        assert_eq!(
            read.await.unwrap(),
            Ok(ThreadStatus::Active {
                waiting_on_user_input: true
            })
        );

        let c = h.client.clone();
        let resumed = tokio::spawn(async move { c.resume_thread("thread-1").await });
        assert_eq!(
            fake.sent().await,
            json!({"method": "thread/resume", "id": 4, "params": {"threadId": "thread-1"}})
        );
        fake.receive(json!({"id": 4, "result": {"thread": {"id": "other"}}}))
            .await;
        assert_eq!(
            resumed.await.unwrap(),
            Err("Invalid thread/resume response".to_owned())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn answers_the_same_server_request_id_once() {
        let mut h = harness(options());
        let mut fake = initialize(&mut h).await;
        // 0.167: isBlocking and no autoResolutionMs read as no deadline.
        let mut params = request_params();
        params.as_object_mut().unwrap().remove("autoResolutionMs");
        params["isBlocking"] = json!(true);
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": "rpc-9", "params": params}),
        )
        .await;
        let request = next_request(&mut h).await;
        assert_eq!(request.identity.connection_epoch, 1);
        assert_eq!(request.auto_resolution_ms, None);
        let identity = request.identity.clone();
        // Invalid answers write nothing.
        for bad in [
            Answers::new(),
            answers("unknown", &["Fast"]),
            answers("scope", &["Faster"]),
        ] {
            assert_eq!(
                h.client.answer_user_input(identity.clone(), bad).await,
                AnswerResult::Invalid
            );
        }
        let (result, sent) = tokio::join!(
            h.client
                .answer_user_input(identity.clone(), answers("scope", &["Thorough"])),
            fake.sent()
        );
        assert_eq!(result, AnswerResult::Sent);
        assert_eq!(
            sent,
            json!({"id": "rpc-9", "result": {"answers": {"scope": {"answers": ["Thorough"]}}}})
        );
        assert_eq!(
            h.client
                .answer_user_input(identity.clone(), answers("scope", &["Fast"]))
                .await,
            AnswerResult::AlreadySent
        );
        fake.receive(json!({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": "rpc-9"}})).await;
        assert_eq!(next_resolution(&mut h).await.1, Resolution::ResponseSent);
        assert_eq!(
            h.client
                .answer_user_input(identity, answers("scope", &["Fast"]))
                .await,
            AnswerResult::Stale
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_deny_interrupts_the_exact_turn_and_is_attributed_even_unconfirmed() {
        let mut opts = options();
        opts.request_timeout = Duration::from_millis(30);
        let mut h = harness(opts);
        let mut fake = initialize(&mut h).await;
        fake.receive(json!({"method": "item/tool/requestUserInput", "id": "rpc-deny", "params": request_params()})).await;
        let identity = next_request(&mut h).await.identity.clone();
        let c = h.client.clone();
        let id2 = identity.clone();
        let interrupted = tokio::spawn(async move { c.interrupt_user_input(id2).await });
        assert_eq!(
            fake.sent().await,
            json!({"method": "turn/interrupt", "id": 2, "params": {"threadId": "thread-1", "turnId": "turn-1"}})
        );
        fake.receive(json!({"id": 2, "result": {}})).await;
        assert_eq!(interrupted.await.unwrap(), AnswerResult::Sent);
        assert_eq!(
            h.client.interrupt_user_input(identity.clone()).await,
            AnswerResult::AlreadySent
        );
        assert_eq!(
            h.client
                .answer_user_input(identity.clone(), answers("scope", &["Fast"]))
                .await,
            AnswerResult::AlreadySent
        );
        fake.receive(json!({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": "rpc-deny"}})).await;
        assert_eq!(next_resolution(&mut h).await.1, Resolution::InterruptSent);

        // A timed-out turn/interrupt reply still attributes the resolution to us.
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 12, "params": request_params()}),
        )
        .await;
        let identity = next_request(&mut h).await.identity.clone();
        let c = h.client.clone();
        let interrupted = tokio::spawn(async move { c.interrupt_user_input(identity).await });
        let _ = fake.sent().await;
        assert_eq!(interrupted.await.unwrap(), AnswerResult::TransportError);
        assert_eq!(next_error(&mut h).await, "turn/interrupt timed out");
        fake.receive(json!({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": 12}})).await;
        assert_eq!(next_resolution(&mut h).await.1, Resolution::InterruptSent);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn server_cleanup_mismatch_reuse_and_malformed_requests() {
        let mut h = harness(options());
        let mut fake = initialize(&mut h).await;
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 8, "params": request_params()}),
        )
        .await;
        let identity = next_request(&mut h).await.identity.clone();
        // A resolution for another thread is reported and changes nothing.
        fake.receive(json!({"method": "serverRequest/resolved", "params": {"threadId": "other", "requestId": 8}})).await;
        assert_eq!(
            next_error(&mut h).await,
            "serverRequest/resolved identity mismatch"
        );
        fake.receive(json!({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": 8}})).await;
        assert_eq!(next_resolution(&mut h).await.1, Resolution::ServerCleared);
        assert_eq!(
            h.client
                .answer_user_input(identity, answers("scope", &["Fast"]))
                .await,
            AnswerResult::Stale
        );

        // Malformed, then a live duplicate.
        let mut empty = request_params();
        empty["questions"] = json!([]);
        fake.receive(json!({"method": "item/tool/requestUserInput", "id": 2, "params": empty}))
            .await;
        assert_eq!(
            next_error(&mut h).await,
            "Invalid item/tool/requestUserInput payload"
        );
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 2, "params": request_params()}),
        )
        .await;
        let first = next_request(&mut h).await;
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 2, "params": request_params()}),
        )
        .await;
        assert_eq!(next_error(&mut h).await, "Duplicate app-server request id");

        // Once answered, the same id may carry a new prompt: the old one retires as ours.
        let (result, _) = tokio::join!(
            h.client
                .answer_user_input(first.identity.clone(), answers("scope", &["Fast"])),
            fake.sent()
        );
        assert_eq!(result, AnswerResult::Sent);
        let mut second = request_params();
        second["turnId"] = json!("turn-2");
        fake.receive(json!({"method": "item/tool/requestUserInput", "id": 2, "params": second}))
            .await;
        let (old, resolution) = next_resolution(&mut h).await;
        assert!(Arc::ptr_eq(&old, &first));
        assert_eq!(resolution, Resolution::ResponseSent);
        assert_eq!(next_request(&mut h).await.identity.turn_id, "turn-2");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disconnect_resolves_everything_and_reconnect_is_a_new_epoch() {
        let mut opts = options();
        opts.reconnect_delay = Duration::from_millis(5);
        let mut h = harness(opts);
        let fake = initialize(&mut h).await;
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 4, "params": request_params()}),
        )
        .await;
        let old = next_request(&mut h).await.identity.clone();
        fake.disconnect(Some(TransportError::BinaryFrame)).await;
        assert_eq!(
            next_error(&mut h).await,
            "Codex app-server sent an unsupported binary websocket frame"
        );
        assert_eq!(next_resolution(&mut h).await.1, Resolution::ConnectionLost);
        assert_eq!(
            h.client
                .answer_user_input(old.clone(), answers("scope", &["Fast"]))
                .await,
            AnswerResult::Stale
        );

        let mut second = accept(h.attempts.recv().await.unwrap());
        let init = second.sent().await;
        assert_eq!(init["id"], 2);
        second.receive(json!({"id": 2, "result": {}})).await;
        assert_eq!(second.sent().await, json!({"method": "initialized"}));
        second.receive(json!({"method": "item/tool/requestUserInput", "id": 4, "params": request_params()})).await;
        let fresh = next_request(&mut h).await;
        assert_eq!(fresh.identity.connection_epoch, 2);
        assert_eq!(
            h.client
                .answer_user_input(old, answers("scope", &["Fast"]))
                .await,
            AnswerResult::Stale
        );
        let (result, _) = tokio::join!(
            h.client
                .answer_user_input(fresh.identity.clone(), answers("scope", &["Fast"])),
            second.sent()
        );
        assert_eq!(result, AnswerResult::Sent);
    }

    /// NOM-260: the link closes after the `initialized` write was taken but before its continuation ran.
    /// The connect fails and the scheduled reconnect opens a new transport; it never reports Ready with no
    /// link (every later `connect()` would return early and Codex prompts would stop for good).
    #[tokio::test(flavor = "current_thread")]
    async fn a_close_before_the_initialized_write_settles_is_not_ready() {
        let mut opts = options();
        opts.reconnect_delay = Duration::from_millis(50);
        let mut h = harness(opts);
        let c = h.client.clone();
        let started = tokio::spawn(async move { c.start().await });
        let mut fake = accept(h.attempts.recv().await.unwrap());
        let init = fake.sent().await;
        fake.receive(json!({"id": init["id"], "result": {}})).await;
        let Some(Outbound::Text { json, done }) = fake.out_rx.recv().await else {
            panic!("expected the initialized notification");
        };
        assert_eq!(json, r#"{"method":"initialized"}"#);
        fake.disconnect(None).await;
        loop {
            if let ClientEvent::State(State::Disconnected) = h.events.recv().await.unwrap() {
                break;
            }
        }
        done.send(Ok(())).unwrap();
        assert!(!started.await.unwrap(), "the connect lost its link");
        assert_ne!(h.client.state(), State::Ready);

        let next = tokio::time::timeout(Duration::from_secs(5), h.attempts.recv()).await;
        let mut second = accept(next.expect("the reconnect opens a new transport").unwrap());
        let init = second.sent().await;
        second
            .receive(json!({"id": init["id"], "result": {}}))
            .await;
        assert_eq!(second.sent().await, json!({"method": "initialized"}));
        tokio::task::yield_now().await;
        assert_eq!(h.client.state(), State::Ready);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn gives_up_after_consecutive_failures_and_stays_restartable() {
        let mut opts = options();
        opts.reconnect_delay = Duration::from_millis(1);
        opts.max_reconnect_attempts = 3;
        let mut h = harness(opts);
        let c = h.client.clone();
        let started = tokio::spawn(async move { c.start().await });
        for _ in 0..4 {
            h.attempts
                .recv()
                .await
                .unwrap()
                .send(Err(TransportError::StdoutEnded))
                .ok()
                .unwrap();
        }
        assert!(!started.await.unwrap());
        let mut errors = Vec::new();
        while errors.len() < 5 {
            errors.push(next_error(&mut h).await);
        }
        assert_eq!(
            errors.last().unwrap(),
            "Codex app-server reconnect gave up after 3 consecutive failures"
        );
        tokio::task::yield_now().await;
        assert_eq!(h.client.state(), State::Stopped);
        assert!(h.attempts.try_recv().is_err(), "parked: no fifth attempt");

        let c = h.client.clone();
        let started = tokio::spawn(async move { c.start().await });
        let mut live = accept(h.attempts.recv().await.unwrap());
        let init = live.sent().await;
        live.receive(json!({"id": init["id"], "result": {}})).await;
        let _ = live.sent().await;
        assert!(started.await.unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_during_an_in_flight_connect_leaves_a_restartable_client() {
        let mut h = harness(options());
        let c = h.client.clone();
        let first = tokio::spawn(async move { c.start().await });
        let pending = h.attempts.recv().await.unwrap();
        h.client.stop().await;
        assert_eq!(h.client.state(), State::Stopped);
        assert!(!first.await.unwrap());
        assert!(pending.is_closed(), "the abandoned open was dropped");
        let c = h.client.clone();
        let second = tokio::spawn(async move { c.start().await });
        let mut live = accept(h.attempts.recv().await.unwrap());
        let init = live.sent().await;
        assert_eq!(init["method"], "initialize");
        live.receive(json!({"id": init["id"], "result": {}})).await;
        let _ = live.sent().await;
        assert!(second.await.unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn auto_resolution_expires_locally_and_early_requests_are_reported() {
        let mut h = harness(options());
        let c = h.client.clone();
        let started = tokio::spawn(async move { c.start().await });
        let mut fake = accept(h.attempts.recv().await.unwrap());
        let init = fake.sent().await;
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": 5, "params": request_params()}),
        )
        .await;
        assert_eq!(
            next_error(&mut h).await,
            "Dropped item/tool/requestUserInput before the connection was ready"
        );
        fake.receive(json!({"id": init["id"], "result": {}})).await;
        let _ = fake.sent().await;
        assert!(started.await.unwrap());

        let mut timed = request_params();
        timed["autoResolutionMs"] = json!(20);
        fake.receive(
            json!({"method": "item/tool/requestUserInput", "id": "auto", "params": timed}),
        )
        .await;
        let request = next_request(&mut h).await;
        let (resolved, resolution) = next_resolution(&mut h).await;
        assert!(Arc::ptr_eq(&request, &resolved));
        assert_eq!(resolution, Resolution::ServerCleared);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn interrupt_turn_is_sent_failed_or_unavailable() {
        let mut h = harness(options());
        assert_eq!(
            h.client.interrupt_turn("t", "turn").await,
            TurnInterruptResult::Unavailable
        );
        let mut fake = initialize(&mut h).await;
        let c = h.client.clone();
        let sent = tokio::spawn(async move { c.interrupt_turn("thread-1", "turn-9").await });
        assert_eq!(
            fake.sent().await,
            json!({"method": "turn/interrupt", "id": 2, "params": {"threadId": "thread-1", "turnId": "turn-9"}})
        );
        fake.receive(json!({"id": 2, "result": {}})).await;
        assert_eq!(sent.await.unwrap(), TurnInterruptResult::Sent);
        let c = h.client.clone();
        let failed = tokio::spawn(async move { c.interrupt_turn("thread-1", "old").await });
        let _ = fake.sent().await;
        fake.receive(json!({"id": 3, "error": {"code": -32600, "message": "not the active turn"}}))
            .await;
        assert_eq!(failed.await.unwrap(), TurnInterruptResult::Failed);
        assert_eq!(
            next_error(&mut h).await,
            "Codex RPC -32600: not the active turn"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pending_prompts_are_bounded() {
        let mut h = harness(options());
        let fake = initialize(&mut h).await;
        for i in 0..=MAX_PENDING_USER_INPUT {
            fake.receive(json!({"method": "item/tool/requestUserInput", "id": i, "params": request_params()})).await;
        }
        let mut requests = 0;
        loop {
            match h.events.recv().await.unwrap() {
                ClientEvent::Request(_) => requests += 1,
                ClientEvent::Error(e) => {
                    assert_eq!(
                        e,
                        "Dropped item/tool/requestUserInput: too many pending requests"
                    );
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(requests, MAX_PENDING_USER_INPUT);
    }
}
