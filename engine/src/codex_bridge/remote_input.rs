//! One app-server `request_user_input` prompt through Nomo's blind remote-decision relay
//! (`codex-remote-input.ts`, HD-75..84, HD-116). Runs inside the helper.
//!
//! The app-server client owns request identity; this module owns the E2E question frame, the phone poll,
//! answer validation and "resolved elsewhere" cleanup. It reuses the approval hold's builders (M4): the
//! card fit and frame (`hold::card`), the compact questions (`hold::questions`), the poll budget and
//! give-up rules (`hold::poll`), the `.hold` marker and the record settle (`session`).
//!
//! The LAN answer store lives in THIS process (the listener is hosted by the same helper), so a LAN-
//! delivered answer needs no poll at all: it is checked at the top of every iteration AND raced against
//! the sleep at the bottom. The worker poll keeps its own cadence: it is the relay's liveness proof.
//!
//! Driven by the bridge: [`start_codex_remote_input`] spawns one task per prompt and returns a
//! [`RelayHandle`]; [`RelayHandle::retire`] is TypeScript's `resolvedElsewhere()`.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::agents::{Agent, AnswerExtras};
use crate::base::config::Config;
use crate::base::json::{JsonObject, from_json_text, remove_key, to_js_json};
use crate::base::jsstr::{js_trim, utf16_len};
use crate::base::paths::StatePaths;
use crate::base::procs::Pid;
use crate::base::seams::Seams;
use crate::base::tier::{Approvals, apply_tier, is_free_mode, local_approvals, tier_signal};
use crate::base::version::{OS_ARCH, PluginVersion};
use crate::crypto::blob;
use crate::hold::card::{
    CardBase, CardFrame, Part, Spread, build_permission_summary, fit_permission_detail,
};
use crate::hold::diff::DiffTail;
use crate::hold::emit::has_only_phone_answer_keys;
use crate::hold::poll::{
    HoldWaits, MAX_CONSECUTIVE_MISSES, MAX_DEFINITIVE_POLL_FAILURES, POST_MAX_ATTEMPTS, PollBudget,
    PollReply, is_definitive, parse_poll_reply,
};
use crate::hold::questions::{
    ANSWER_MAX, Caps, QUESTION_LABEL_MAX, answer_extras_accepted, build_permission_questions,
    cap_wire_text, extras_array, questions_full_text,
};
use crate::lan::answers::AnswerStore;
use crate::session::SessionId;
use crate::session::folder::session_branch;
use crate::session::marker::{DecisionHold, clear_decision_hold, write_decision_hold};
use crate::session::record::{
    FieldValue, PermissionFull, Record, settle_decision_hold_record_at, stamp_permission_full_at,
};
use crate::wire::blob::{BLOB_FIT_CHARS, record_full_text_is_complete};
use crate::wire::relay::{
    Auth, HeaderValue, Method, RelayClient, Request, Response, decision_poll_request,
    decision_request, full_text_request,
};

use super::client::{AnswerResult, Answers, ClientHandle, Identity, UserInputRequest};
use super::shape::renderable_codex_user_input;

/// FIRST-CONTACT ceiling for the decision POST. Deliberately NOT the permission hook's twin: this relay
/// runs detached inside the helper and blocks nobody's terminal, so it can afford to wait out a slow round
/// trip rather than fall back to Desktop. Same ceiling on the best-effort `resolve` echo.
pub const POST_TIMEOUT: Duration = Duration::from_secs(15);
/// Codex TUI's synthetic Other row label and note prefix (tui `request_user_input` `OTHER_OPTION_LABEL` /
/// `submit_answers`, 0.159.2): the model sees exactly these strings when the user answers at the Mac.
const CODEX_OTHER_LABEL: &str = "None of the above";
const CODEX_NOTE_PREFIX: &str = "user_note: ";
const TOOL_NAME: &str = "request_user_input";

/// `CodexRemoteInputResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteInputResult {
    Answered,
    Denied,
    NotHeld,
    Unsupported,
    Expired,
    Superseded,
    ResolvedElsewhere,
    TransportError,
}

/// Everything a relay task reads, shared by every prompt of one bridge (one pairing).
#[derive(Debug)]
pub struct RelayDeps {
    pub config: Arc<Config>,
    pub relay: RelayClient,
    pub answers: AnswerStore,
    pub paths: StatePaths,
    pub seams: Seams,
    /// The `.hold` marker's owner: the helper's own pid (this relay is in-process).
    pub hold_pid: u32,
    /// Diagnostics (`onError`): content-free messages, traced by the supervisor's sink.
    pub errors: mpsc::UnboundedSender<String>,
}

impl RelayDeps {
    fn report(&self, message: impl Into<String>) {
        let _ = self.errors.send(message.into());
    }
    fn auth(&self) -> Auth<'_> {
        Auth {
            pairing_id: &self.config.pairing_id,
            pc_secret: &self.config.pc_secret,
        }
    }
    fn now(&self) -> i64 {
        self.seams.clock.now().0
    }
}

/// Where the phone's answer goes: the app-server client, with the prompt's exact identity.
#[derive(Debug, Clone)]
pub struct AppServer {
    pub client: ClientHandle,
    pub identity: Identity,
}

impl AppServer {
    async fn answer(&self, answers: Answers) -> AnswerResult {
        self.client
            .answer_user_input(self.identity.clone(), answers)
            .await
    }
    async fn interrupt(&self) -> AnswerResult {
        self.client
            .interrupt_user_input(self.identity.clone())
            .await
    }
}

/// One phone-backed prompt in flight.
#[derive(Debug)]
pub struct RelayHandle {
    /// Opaque Nomo relay request id; deliberately distinct from app-server's connection-scoped id.
    pub request_id: String,
    /// Never fails: every outcome is a [`RemoteInputResult`] (a panicking task would abort the process).
    pub completion: JoinHandle<RemoteInputResult>,
    abort: watch::Sender<bool>,
    hold_created: watch::Receiver<Option<bool>>,
    deps: Arc<RelayDeps>,
    retired: bool,
}

impl RelayHandle {
    /// `resolvedElsewhere()`: abort the poll, then retire the phone card IF a hold was created (awaiting
    /// that answer first). The returned task is the resolve POST; `None` when already retired.
    pub fn retire(&mut self) -> Option<JoinHandle<()>> {
        if self.retired {
            return None;
        }
        self.retired = true;
        self.abort.send_replace(true);
        let mut created = self.hold_created.clone();
        let deps = Arc::clone(&self.deps);
        let request_id = self.request_id.clone();
        Some(tokio::spawn(async move {
            let held = created
                .wait_for(Option::is_some)
                .await
                .is_ok_and(|v| *v == Some(true));
            if held {
                resolve_on_relay(&deps, &request_id).await;
            }
        }))
    }
}

/// Start one phone-backed question without blocking the app-server reader loop.
///
/// `on_done` runs once when the relay has finished (the bridge forgets the handle then).
pub fn start_codex_remote_input(
    request: Arc<UserInputRequest>,
    deps: Arc<RelayDeps>,
    app: AppServer,
    on_done: Box<dyn FnOnce() + Send>,
) -> RelayHandle {
    let request_id = crate::hold::run::random_uuid().unwrap_or_default();
    let (abort, abort_rx) = watch::channel(false);
    let (created_tx, hold_created) = watch::channel(None);
    let task = Relay {
        request,
        request_id: request_id.clone(),
        deps: Arc::clone(&deps),
        app,
        abort: abort_rx,
        created: created_tx,
    };
    RelayHandle {
        request_id,
        completion: tokio::spawn(async move {
            let result = task.run().await;
            on_done();
            result
        }),
        abort,
        hold_created,
        deps,
        retired: false,
    }
}

/// `POST /v1/cc/decision/resolve`: the blob-free "this request is settled on the Mac" transition.
/// Best-effort: every failure is swallowed (the worker's poll-liveness sweep expires the card anyway).
pub async fn resolve_on_relay(deps: &RelayDeps, request_id: &str) {
    #[derive(Serialize)]
    struct Body<'a> {
        #[serde(rename = "requestId")]
        request_id: &'a str,
    }
    let Ok(body) = to_js_json(&Body { request_id }) else {
        return;
    };
    let config = &deps.config;
    // `content-type, x-cc-pairing, x-cc-auth, x-cc-version, x-cc-os`: this route's own header order.
    let request = Request {
        method: Method::Post,
        url: format!("{}/v1/cc/decision/resolve", config.url),
        headers: vec![
            (
                "content-type",
                HeaderValue::Plain("application/json".to_owned()),
            ),
            (
                "x-cc-pairing",
                HeaderValue::Plain(config.pairing_id.as_str().to_owned()),
            ),
            (
                "x-cc-auth",
                HeaderValue::Secret(zeroize::Zeroizing::new(
                    config.pc_secret.expose().to_owned(),
                )),
            ),
            (
                "x-cc-version",
                HeaderValue::Plain(PluginVersion::current().as_str().to_owned()),
            ),
            ("x-cc-os", HeaderValue::Plain(OS_ARCH.to_owned())),
        ],
        body: Some(bytes::Bytes::from(body)),
        timeout: POST_TIMEOUT,
    };
    let _ = deps.relay.send(&request).await;
}

/// Map the phone's positional display labels back to Codex's original question ids and labels
/// (`codexAnswersFromPhone`).
///
/// THE ID IS THE MAP KEY, so it must be unique across the request, otherwise the answers silently
/// collapse: two rows sharing an id overwrite each other, and app-server receives ONLY the last
/// question's pick while the user's first answer is DISCARDED (field-reproducible: a "No" to "Deploy to
/// prod?" vanishing behind a second question). Refused here, which falls the whole request back to the Mac
/// picker. The primary gate is upstream in `renderable_codex_user_input`; this is the last line of defence
/// on the only path that can mis-attribute a real human decision.
pub fn codex_answers_from_phone(
    request: &UserInputRequest,
    positional: Option<&Value>,
    other: Option<&Value>,
    notes: Option<&Value>,
) -> Option<Answers> {
    let n = request.questions.len();
    let positional = positional?.as_array().filter(|a| a.len() == n)?;
    // NOM-63 extras, the Claude hook's normalisation and refusal rules. Notes always release; typed
    // Other is honoured only on an isOther question.
    let other_texts = extras_array(other, n)?;
    let note_texts = extras_array(notes, n)?;
    if !answer_extras_accepted(AnswerExtras::OtherOnly, &other_texts, &note_texts) {
        return None;
    }
    let mut mapped = Answers::new();
    for ((question, raw), typed) in request.questions.iter().zip(positional).zip(&other_texts) {
        // `mapped["__proto__"] = …` sets an object's prototype in JavaScript instead of a key, so the
        // TypeScript map came up one key short and refused: copied, so such an id falls back to the Mac.
        if question.id.is_empty() || question.id == "__proto__" {
            return None;
        }
        let answer = js_trim(raw.as_str()?);
        if !typed.is_empty() && !question.is_other {
            return None;
        }
        let options = question.options.as_deref().filter(|o| !o.is_empty())?;
        // Exactly what Codex's own TUI sends (submit_answers, 0.159): the picked label (the synthetic
        // "None of the above" row when the user typed instead of picking), then the typed text as a note.
        let note = (!typed.is_empty()).then(|| format!("{CODEX_NOTE_PREFIX}{typed}"));
        if answer.is_empty()
            && let Some(note) = note
        {
            mapped.insert(
                question.id.clone(),
                vec![CODEX_OTHER_LABEL.to_owned(), note],
            );
            continue;
        }
        if answer.is_empty() || utf16_len(answer) > ANSWER_MAX {
            return None;
        }
        // The phone may echo the compact 60-character label. Re-expand only when it identifies exactly
        // one original option; a collision is ambiguous and falls back to the Mac picker.
        let mut hit: Option<&str> = None;
        for option in options {
            let label = option.label.as_str();
            if label == answer || cap_wire_text(label, QUESTION_LABEL_MAX) == answer {
                match hit {
                    Some(h) if h != label => return None,
                    _ => hit = Some(label),
                }
            }
        }
        let mut picks = vec![hit?.to_owned()];
        picks.extend(note);
        mapped.insert(question.id.clone(), picks);
    }
    // One key per question, or two questions shared an id and one pick was overwritten on the way in.
    (mapped.len() == n).then_some(mapped)
}

#[derive(Serialize)]
struct DecisionBody<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    op: &'a str,
    prio: u8,
    ts: i64,
    #[serde(rename = "attentionKind")]
    attention_kind: &'a str,
    blob: &'a str,
    #[serde(rename = "fallbackBlob")]
    fallback_blob: &'a str,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    started_at: Option<i64>,
}

#[derive(Serialize)]
struct FullTextSealed<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'a str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    content: &'a str,
    complete: bool,
}

#[derive(Serialize)]
struct FullTextBody<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'a str,
    blob: &'a str,
}

/// Why a step failed where TypeScript would have thrown into its `catch`.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("Codex remote input failed: could not seal the frame")]
    Seal,
    #[error("Codex remote input failed: could not build the frame")]
    Json,
    #[error("Codex remote input failed: could not write the hold marker")]
    Marker,
    #[error("Codex remote input failed: the phone answer is not an object")]
    AnswerShape,
}

/// What the `finally` needs once a hold exists.
struct Held {
    session: SessionId,
    /// When the hold began (the marker's `at`), the working settle's "untouched since" line.
    at: i64,
    prompt_base: JsonObject,
    fallback: JsonObject,
    fallback_blob: String,
}

struct Relay {
    request: Arc<UserInputRequest>,
    request_id: String,
    deps: Arc<RelayDeps>,
    app: AppServer,
    abort: watch::Receiver<bool>,
    created: watch::Sender<Option<bool>>,
}

/// The run's mutable facts the `finally` reads.
#[derive(Default)]
struct Outcome {
    hold_created: bool,
    held: Option<Held>,
    resumed: bool,
    attention_stalled: bool,
}

impl Relay {
    fn aborted(&self) -> bool {
        *self.abort.borrow()
    }

    /// Resolves when the prompt is resolved elsewhere (never, until then).
    async fn aborting(&self) {
        let mut abort = self.abort.clone();
        let _ = abort.wait_for(|a| *a).await;
    }

    async fn run(self) -> RemoteInputResult {
        let mut out = Outcome::default();
        let result = match self.run_inner(&mut out).await {
            Ok(result) => result,
            Err(failure) => {
                // Nothing in this task may escape: degrade to the normal error/release semantics.
                self.deps.report(failure.to_string());
                if out.hold_created {
                    resolve_on_relay(&self.deps, &self.request_id).await;
                }
                if self.aborted() {
                    RemoteInputResult::ResolvedElsewhere
                } else {
                    RemoteInputResult::TransportError
                }
            }
        };
        // The same settle-before-unlink compare-and-clear as the permission hook. A later hold owns the
        // marker/record if its pid differs; a moved record makes the settle a no-op.
        if let Some(held) = &out.held {
            let sessions = self.deps.paths.sessions_dir();
            clear_decision_hold(
                &sessions,
                &held.session,
                Pid(self.deps.hold_pid),
                None,
                || {
                    self.settle_held(held, out.resumed, out.attention_stalled);
                },
            );
        }
        if !out.hold_created {
            self.created.send_replace(Some(false));
        }
        result
    }

    fn or_elsewhere(&self, result: RemoteInputResult) -> RemoteInputResult {
        if self.aborted() {
            RemoteInputResult::ResolvedElsewhere
        } else {
            result
        }
    }

    fn seal(&self, json: &str) -> Result<String, Failure> {
        blob::seal(&self.deps.config.e2e_key, json.as_bytes()).map_err(|_| Failure::Seal)
    }

    /// `baseBlob`: the session's attention frame for this prompt, in the frozen key order.
    fn base_blob(&self, record: &Record, now: i64) -> JsonObject {
        let deps = &self.deps;
        let questions = serde_json::to_string(&self.request.questions).unwrap_or_default();
        let preview = RawValue::from_string(format!("{{\"questions\":{questions}}}"))
            .ok()
            .and_then(|raw| crate::agents::codex::request_user_input_detail(Some(&raw)));
        let pin = record.folder_pin();
        let machine = match deps
            .config
            .machine_name
            .as_deref()
            .or(record.machine().filter(|m| !m.is_empty()))
        {
            Some(name) => name.to_owned(),
            None => crate::hook::machine(&deps.seams, None),
        };
        let mut b = JsonObject::new();
        b.insert("status".to_owned(), "needsAttention".into());
        b.insert("title".to_owned(), record.title().unwrap_or("").into());
        b.insert("machine".to_owned(), machine.into());
        b.insert(
            "label".to_owned(),
            pin.label
                .filter(|l| !l.is_empty())
                .unwrap_or("session")
                .into(),
        );
        if let Some(detail) = preview {
            b.insert("detail".to_owned(), detail.into());
        }
        b.insert("agent".to_owned(), "codex".into());
        if let Some(at) = record.turn_started_at() {
            b.insert("turnStartedAt".to_owned(), at.0.into());
        }
        if let Some(model) = record.model().filter(|m| !m.is_empty()) {
            b.insert("model".to_owned(), model.into());
        }
        b.insert("at".to_owned(), now.div_euclid(1000).into());
        // The record's pinned folder key, then the folder's LIVE branch, re-read from the pinned paths.
        if let Some(key) = pin.folder_key.filter(|k| !k.is_empty()) {
            b.insert("folderKey".to_owned(), key.into());
        }
        if let Some(branch) = session_branch(pin.cwd, pin.git_dir) {
            b.insert("branch".to_owned(), branch.into());
        }
        let thread = &self.request.identity.thread_id;
        if !thread.is_empty() {
            b.insert("sid".to_owned(), thread.as_str().into());
        }
        b.extend(record.turn_keys(false));
        b
    }

    /// The record patch of a relay that stopped because THE WORKER WAS UNREACHABLE (NOM-45): Codex is
    /// unblocked at the Mac, and `attentionStalledAt` + the blob's `reconnecting` make the row read as
    /// auto-retrying on both channels instead of a question nobody can answer.
    fn stalled_fields(&self, fallback: &JsonObject, fallback_blob: &str, at: i64) -> String {
        let json = Spread {
            base: fallback,
            parts: vec![("reconnecting", Part::Int(at.div_euclid(1000)))],
        }
        .to_json()
        .ok();
        json.and_then(|j| self.seal(&j).ok())
            .unwrap_or_else(|| fallback_blob.to_owned())
    }

    /// Stamp the stall on a session this relay never got to hold (the POST itself never landed).
    fn mark_attention_stalled(
        &self,
        session: &SessionId,
        fallback: &JsonObject,
        fallback_blob: &str,
    ) {
        let at = self.deps.now();
        let sealed = self.stalled_fields(fallback, fallback_blob, at);
        let _ = settle_decision_hold_record_at(
            &self.deps.paths.sessions_dir(),
            session,
            &[
                ("ts", FieldValue::Int(at)),
                ("blob", FieldValue::Text(&sealed)),
                ("attentionStalledAt", FieldValue::Int(at)),
            ],
            None,
        );
    }

    /// The hold's exit from the record: WORKING when the phone (or the Mac) answered, RECONNECTING on a
    /// give-up after the miss ceiling, else back to the plain attention frame.
    fn settle_held(&self, held: &Held, resumed: bool, stalled: bool) {
        let settled_at = self.deps.now();
        let sessions = self.deps.paths.sessions_dir();
        if resumed || self.aborted() {
            let json = Spread {
                base: &held.prompt_base,
                parts: vec![
                    ("status", Part::Str("working")),
                    ("at", Part::Int(settled_at.div_euclid(1000))),
                ],
            }
            .to_json();
            let Some(sealed) = json.ok().and_then(|j| self.seal(&j).ok()) else {
                return;
            };
            let _ = settle_decision_hold_record_at(
                &sessions,
                &held.session,
                &[
                    ("ts", FieldValue::Int(settled_at)),
                    ("lastEvent", FieldValue::Text("working")),
                    ("op", FieldValue::Text("update")),
                    ("prio", FieldValue::Int(0)),
                    ("sentDone", FieldValue::Bool(false)),
                    ("attentionKind", FieldValue::Absent),
                    // The phone answered (or the Mac did): contact plainly exists, so no stall rides forward.
                    ("attentionStalledAt", FieldValue::Absent),
                    ("blob", FieldValue::Text(&sealed)),
                    // Owed to the relay (NOM-246 H8): the card left the phone on needsAttention.
                    ("updatePending", FieldValue::Bool(true)),
                ],
                // A working settle claims a record untouched since the hold began (the hook hold's rule).
                Some(crate::base::clock::UnixMillis(held.at)),
            );
        } else if stalled {
            let sealed = self.stalled_fields(&held.fallback, &held.fallback_blob, settled_at);
            let _ = settle_decision_hold_record_at(
                &sessions,
                &held.session,
                &[
                    ("ts", FieldValue::Int(settled_at)),
                    ("blob", FieldValue::Text(&sealed)),
                    ("attentionStalledAt", FieldValue::Int(settled_at)),
                ],
                None,
            );
        } else {
            let _ = settle_decision_hold_record_at(
                &sessions,
                &held.session,
                &[
                    ("ts", FieldValue::Int(settled_at)),
                    ("blob", FieldValue::Text(&held.fallback_blob)),
                    ("attentionStalledAt", FieldValue::Absent),
                ],
                None,
            );
        }
    }

    /// One relay request, raced against "resolved elsewhere" (an abort cancels it, like a fetch signal).
    async fn send(&self, request: &Request) -> Option<Response> {
        tokio::select! {
            result = self.deps.relay.send(request) => result.ok(),
            () = self.aborting() => None,
        }
    }

    fn apply_tier(&self, response: &Response) {
        let signal = tier_signal(response.status, || Some(response.body_text().into_owned()));
        apply_tier(&self.deps.paths, signal, self.deps.seams.clock.now());
    }

    /// The uncut questions, parked sealed for the remote pull (NOM-239): STARTED before the card's POST and
    /// never awaited (nothing can exit under the helper, and the hold must not wait on it).
    fn post_full_text(&self, session: &SessionId, content: &str) {
        if is_free_mode(&self.deps.paths, self.deps.seams.clock.now()) {
            return; // a free pairing uploads no permission text
        }
        let what = "permission-questions";
        let Some(sealed) = to_js_json(&FullTextSealed {
            session_id: session.as_str(),
            what,
            request_id: &self.request_id,
            content,
            complete: record_full_text_is_complete(content),
        })
        .ok()
        .and_then(|json| self.seal(&json).ok()) else {
            return;
        };
        let Ok(body) = to_js_json(&FullTextBody {
            v: 2,
            session_id: session.as_str(),
            what,
            blob: &sealed,
        }) else {
            return;
        };
        let request = full_text_request(
            &self.deps.config.url,
            self.deps.auth(),
            &PluginVersion::current(),
            body,
        );
        let deps = Arc::clone(&self.deps);
        tokio::spawn(async move {
            if let Ok(response) = deps.relay.send(&request).await {
                let signal =
                    tier_signal(response.status, || Some(response.body_text().into_owned()));
                apply_tier(&deps.paths, signal, deps.seams.clock.now());
            }
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "runRemoteInput's steps in their one order (gates → card → POST → hold → poll); the order is the contract"
    )]
    async fn run_inner(&self, out: &mut Outcome) -> Result<RemoteInputResult, Failure> {
        let deps = &self.deps;
        let questions_json =
            serde_json::to_value(&self.request.questions).map_err(|_| Failure::Json)?;
        let Some(tool_input) = renderable_codex_user_input(&questions_json) else {
            return Ok(RemoteInputResult::Unsupported);
        };
        let thread_id = self.request.identity.thread_id.as_str();
        // A thread id that cannot be a file name has no record (plan D14).
        let Some(session) = SessionId::parse(thread_id) else {
            return Ok(RemoteInputResult::Unsupported);
        };
        let Some(record) = Record::read(&deps.paths.sessions_dir(), &session) else {
            return Ok(RemoteInputResult::Unsupported);
        };
        if record.agent() != Some(Agent::Codex) {
            return Ok(RemoteInputResult::Unsupported);
        }
        if self.aborted() {
            return Ok(RemoteInputResult::ResolvedElsewhere);
        }
        let questions = build_permission_questions(&tool_input, Caps::Wire);
        if questions.len() != self.request.questions.len() {
            return Ok(RemoteInputResult::Unsupported);
        }
        let now = deps.now();
        let fallback = self.base_blob(&record, now);
        // The encrypted fallback keeps a compact preview for old/status-only clients. The live question
        // frame carries the structured picker instead; repeating the preview wastes the push budget.
        let mut prompt_base = fallback.clone();
        remove_key(&mut prompt_base, "detail");
        let summary = build_permission_summary("AskUserQuestion", &tool_input);
        let card = CardBase {
            base: &prompt_base,
            summary: summary.as_str().into(),
            request_id: &self.request_id,
            tool_name: TOOL_NAME,
            grant: None,
            card_tail: None,
        };
        let questions_full = build_permission_questions(&tool_input, Caps::Uncut);
        let tail = DiffTail::default();
        let fitted = fit_permission_detail(
            &card,
            "",
            BLOB_FIT_CHARS,
            &questions,
            &tail,
            Some(&questions_full),
        )
        .map_err(|_| Failure::Json)?;
        // A label-only picker is still fully actionable; only fall back to Desktop when even that cannot fit.
        if fitted.questions.len() != self.request.questions.len() {
            return Ok(RemoteInputResult::Unsupported);
        }
        // THE frame the fit measured (the one shared builder, so it can never drift from it).
        let prompt_frame = CardFrame {
            card: &card,
            detail: "",
            omitted: 0,
            questions: &fitted.questions,
            tail: &tail,
            questions_truncated: fitted.questions_truncated,
        }
        .to_json(None)
        .map_err(|_| Failure::Json)?;
        let full_text = questions_full_text(&questions_full, fitted.questions_truncated);
        let card_blob = self.seal(&prompt_frame)?;
        let fallback_blob = self.seal(&to_js_json(&fallback).map_err(|_| Failure::Json)?)?;
        // Remote approvals paused on this Mac ($nomo-approvals off): the Mac picker owns this decision, as
        // the permission hook's no-hold flag. A free pairing (2.5.0) never holds for the phone either.
        if local_approvals(&deps.paths) == Approvals::Off
            || is_free_mode(&deps.paths, deps.seams.clock.now())
        {
            return Ok(RemoteInputResult::Unsupported);
        }
        if self.aborted() {
            return Ok(RemoteInputResult::ResolvedElsewhere);
        }

        // NOM-239: the uncut questions, teed for the LAN read (awaited, local) and parked sealed for the
        // remote pull (started before the card's POST). Both no-op when nothing was cut.
        let full = PermissionFull::new(None, full_text.as_deref(), Some(&self.request_id));
        if record.permission_full_changed(&full) {
            // Best-effort: the phone keeps the preview.
            let _ = stamp_permission_full_at(&deps.paths.sessions_dir(), &session, &full);
        }
        if let Some(content) = full_text.as_deref() {
            self.post_full_text(&session, content);
        }

        let waits = HoldWaits::from_scale(deps.seams.hold_scale);
        let version = PluginVersion::current();
        let body = to_js_json(&DecisionBody {
            v: 2,
            session_id: thread_id,
            request_id: &self.request_id,
            op: "update",
            prio: 1,
            ts: now,
            attention_kind: "userInput",
            blob: &card_blob,
            fallback_blob: &fallback_blob,
            started_at: record.session_started_at().map(|t| t.0),
        })
        .map_err(|_| Failure::Json)?;
        let mut post =
            decision_request(&deps.config.url, deps.auth(), &version, body, POST_TIMEOUT);
        post.headers.push((
            "x-cc-approvals",
            HeaderValue::Plain(Approvals::On.header_value().to_owned()),
        ));
        let mut response = None;
        for attempt in 1..=POST_MAX_ATTEMPTS {
            if self.aborted() {
                break;
            }
            // Every HTTP status is authoritative; only transport failures retry (with the SAME ts).
            if let Some(r) = self.send(&post).await {
                response = Some(r);
                break;
            }
            if attempt < POST_MAX_ATTEMPTS && !self.aborted() {
                tokio::select! {
                    () = tokio::time::sleep(waits.post_retry_pause) => {}
                    () = self.aborting() => {}
                }
            }
        }
        // ABORT ORDERING. The abort check DELIBERATELY comes AFTER the response is classified. Checking it
        // before `hold_created` is set is how a prompt resolved on the Mac while the POST was in flight left
        // a live card on the phone: the worker HAD created the hold, but retire() only resolves when
        // `hold_created` says so. Every branch below either retires the hold itself or records that one
        // exists, and only then honours the abort.
        let Some(response) = response else {
            // Both responses were ambiguous (including an abort that cancelled the fetch). Retire a same-id
            // hold if either POST committed before its reply was lost; a true no-create 404s and costs nothing.
            resolve_on_relay(deps, &self.request_id).await;
            // An ABORT is a resolution on the Mac, not a lost worker: only a genuine transport failure stalls.
            if !self.aborted() {
                self.mark_attention_stalled(&session, &fallback, &fallback_blob);
            }
            return Ok(self.or_elsewhere(RemoteInputResult::TransportError));
        };
        self.apply_tier(&response);
        if !(200..300).contains(&response.status) {
            return Ok(self.or_elsewhere(RemoteInputResult::TransportError));
        }
        let mut scratch = None;
        let created = from_json_text::<Value>(&response.body_text(), &mut scratch).filter(truthy);
        let Some(created) = created else {
            // A 200 we cannot parse may still have created the hold. Retire it rather than leave an orphan.
            deps.report("Unparseable relay response to the decision hold POST");
            resolve_on_relay(deps, &self.request_id).await;
            return Ok(self.or_elsewhere(RemoteInputResult::TransportError));
        };
        if created.get("hold") != Some(&Value::Bool(true)) {
            return Ok(self.or_elsewhere(RemoteInputResult::NotHeld));
        }
        // The hold EXISTS on the worker. Publish that fact BEFORE honouring the abort, so an abort that lost
        // the race still retires the card through retire()'s wait on `hold_created`.
        out.hold_created = true;
        // Worker hold and local LAN marker are one lifecycle. The marker carries the helper's pid because
        // this relay is in-process; a helper crash makes it dead on the next liveness pass, and the
        // 10-minute marker TTL remains the pid-reuse backstop. Written before the hold is published, so
        // every exit from here has a marker it can compare-and-clear.
        write_decision_hold(
            &deps.paths.sessions_dir(),
            &session,
            &DecisionHold {
                blob: &card_blob,
                at: now,
                pid: deps.hold_pid,
                hold_id: None,
                request_id: None,
                call: None,
            },
        )
        .map_err(|_| Failure::Marker)?;
        out.held = Some(Held {
            session,
            at: now,
            prompt_base,
            fallback,
            fallback_blob,
        });
        self.created.send_replace(Some(true));
        if self.aborted() {
            return Ok(RemoteInputResult::ResolvedElsewhere);
        }
        self.poll(out, waits).await
    }

    async fn poll(
        &self,
        out: &mut Outcome,
        waits: HoldWaits,
    ) -> Result<RemoteInputResult, Failure> {
        let deps = &self.deps;
        // THE STORE IS THIS MACHINE'S AUTHORITY on a request it is holding, and it OUTRANKS whatever the
        // worker says about that request. The listener that stores a LAN answer also echoes
        // /cc/decision/resolve, which flips the worker record to `superseded`: the phone's answer routinely
        // lands while a poll is in flight, and that poll returns TERMINAL for a prompt this process can
        // answer. Honouring it dropped the pick on the floor (field 2026-08-05). `put` strictly precedes the
        // echo, so a terminal status caused by our own echo can never outrun this peek.
        let local_answer = || {
            deps.answers
                .peek(&self.request_id, deps.seams.clock.now())
                .map(|a| a.answer_blob)
        };
        let version = PluginVersion::current();
        let mut misses = 0u32;
        let mut definitive = 0u32;
        let mut polls = 0u32;
        // The permission hook's adaptive per-GET ceiling: first contact on the 4 s floor, then bounded by
        // what THIS relay's own completed round trips cost (2 s healthy, up to 8 s on a slow tunnel).
        let mut budget = PollBudget::default();
        while !self.aborted() {
            if let Some(blob) = local_answer() {
                return self.apply_answer(out, &blob).await;
            }
            polls += 1;
            let request = decision_poll_request(
                &deps.config.url,
                deps.auth(),
                &version,
                &self.request_id,
                budget.next(polls),
            );
            let started = std::time::Instant::now();
            if let Some(response) = self.send(&request).await {
                let ok = (200..300).contains(&response.status);
                let data = if ok {
                    parse_poll_reply(&response.body_text())
                } else {
                    None
                };
                // A response ARRIVED: a real measurement. A throw is never fed (it measures nothing).
                budget.observe(i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX));
                match data {
                    None | Some(PollReply::Falsy) => {
                        misses += 1;
                        if ok {
                            deps.report("Unparseable relay poll response");
                        }
                        // DEFINITIVE vs transient: 401/403/404/410 mean this pairing cannot read this
                        // record AT ALL; two CONSECUTIVE strikes give up at once instead of burning the
                        // shared per-pairing poll budget on a doomed request.
                        if !ok && is_definitive(response.status) {
                            definitive += 1;
                            if definitive >= MAX_DEFINITIVE_POLL_FAILURES {
                                return Ok(RemoteInputResult::TransportError);
                            }
                        } else {
                            definitive = 0;
                        }
                    }
                    Some(PollReply::Data {
                        status,
                        answer_blob,
                    }) => {
                        misses = 0;
                        definitive = 0;
                        match (status.as_deref(), answer_blob) {
                            (Some("answered"), Some(blob)) => {
                                return self.apply_answer(out, &blob).await;
                            }
                            (Some(terminal @ ("expired" | "superseded")), _) => {
                                // Honoured only when the store holds nothing (see local_answer).
                                if let Some(raced) = local_answer() {
                                    return self.apply_answer(out, &raced).await;
                                }
                                return Ok(if terminal == "expired" {
                                    RemoteInputResult::Expired
                                } else {
                                    RemoteInputResult::Superseded
                                });
                            }
                            _ => {}
                        }
                    }
                }
            } else {
                misses += 1;
                definitive = 0; // a transport throw says nothing about the record: never a strike
            }
            if misses >= MAX_CONSECUTIVE_MISSES {
                // ~5 min of consecutive unusable polls: the worker is gone, not slow. Fail open, and let
                // the settle tell the phone it is a RECONNECTING row rather than a question it can answer.
                out.attention_stalled = true;
                return Ok(RemoteInputResult::TransportError);
            }
            // The race can only END this wait EARLY (a LAN answer landed), never extend it. Dropping the
            // waiter unregisters it, so no abandoned tick leaves a listener behind in the store.
            let mut waiter = deps
                .answers
                .waiter(&self.request_id, deps.seams.clock.now());
            tokio::select! {
                () = tokio::time::sleep(waits.interval) => {}
                () = waiter.arrived() => {}
                () = self.aborting() => {}
            }
        }
        Ok(RemoteInputResult::ResolvedElsewhere)
    }

    async fn report_undelivered(&self, action: &str, outcome: AnswerResult) {
        self.deps.report(format!(
            "Codex {action} was not delivered to app-server ({})",
            outcome.as_str()
        ));
        resolve_on_relay(&self.deps, &self.request_id).await;
    }

    /// Apply ONE sealed phone answer, from EITHER channel (worker poll or LAN store): the one body, so the
    /// requestId guard, the deny→interrupt mapping and the delivery behave identically. EVERY REJECTION IS
    /// REPORTED, content-free (no question, label or answer: the trace is plaintext).
    async fn apply_answer(
        &self,
        out: &mut Outcome,
        answer_blob: &str,
    ) -> Result<RemoteInputResult, Failure> {
        let reject = |why: &str, result: RemoteInputResult| {
            self.deps
                .report(format!("Codex phone answer rejected ({why})"));
            Ok(result)
        };
        let Some(text) = blob::open(&self.deps.config.e2e_key, answer_blob)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            return reject("undecryptable", RemoteInputResult::TransportError);
        };
        let mut scratch = None;
        let Some(parsed) = from_json_text::<Value>(&text, &mut scratch) else {
            return reject("undecryptable", RemoteInputResult::TransportError);
        };
        // `null.requestId` threw in TypeScript (the catch path); any other non-object reads every field as
        // absent and so mismatches the request id.
        if parsed.is_null() {
            return Err(Failure::AnswerShape);
        }
        // Something else sealed under the pairing key (a blob this computer sealed) is never an answer
        // (plan D84).
        if parsed
            .as_object()
            .is_some_and(|o| !has_only_phone_answer_keys(o))
        {
            return reject("not a phone answer", RemoteInputResult::Unsupported);
        }
        let field = |key: &str| parsed.as_object().and_then(|o| o.get(key));
        if field("requestId").and_then(Value::as_str) != Some(self.request_id.as_str()) {
            return reject("request-id mismatch", RemoteInputResult::Unsupported);
        }
        match field("decision").and_then(Value::as_str) {
            Some("deny") => {
                let result = self.app.interrupt().await;
                if matches!(result, AnswerResult::Sent | AnswerResult::AlreadySent) {
                    out.resumed = true;
                    return Ok(RemoteInputResult::Denied);
                }
                self.report_undelivered("deny", result).await;
                Ok(RemoteInputResult::TransportError)
            }
            Some("answer") => {
                let Some(mapped) = codex_answers_from_phone(
                    &self.request,
                    field("answers"),
                    field("other"),
                    field("notes"),
                ) else {
                    return reject(
                        "unmappable to the app-server questions",
                        RemoteInputResult::Unsupported,
                    );
                };
                let result = self.app.answer(mapped).await;
                if matches!(result, AnswerResult::Sent | AnswerResult::AlreadySent) {
                    out.resumed = true;
                    return Ok(RemoteInputResult::Answered);
                }
                // The relay already recorded the phone's decision, so an app-server delivery failure must
                // not look like success on the phone: report it and retire the relay record. Codex still
                // needs a Desktop answer; we never fabricate one.
                self.report_undelivered("answer", result).await;
                Ok(RemoteInputResult::TransportError)
            }
            _ => reject("unknown decision", RemoteInputResult::Unsupported),
        }
    }
}

/// `if (data)`: JavaScript truthiness of a parsed JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
// Unix only for now: the Codex bridge is not on Windows yet, not built on Windows yet.
#[cfg(unix)]
pub(crate) mod tests {
    use super::*;
    use crate::base::clock::Clock;
    use crate::base::config::{PairingId, PcSecret};
    use crate::base::fsx::testdir::TestDir;
    use crate::codex_bridge::client::tests::{Fake, accept, factory};
    use crate::codex_bridge::client::{
        ClientEvent, ClientOptions, Identity, RequestId, UserInputOption, UserInputQuestion,
        spawn_client,
    };
    use crate::crypto::SymmetricKey;
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    const KEY: [u8; 32] = [7; 32];

    fn lenient_question(q: &Value) -> UserInputQuestion {
        UserInputQuestion {
            id: q["id"].as_str().unwrap_or("").to_owned(),
            header: q["header"].as_str().unwrap_or("").to_owned(),
            question: q["question"].as_str().unwrap_or("").to_owned(),
            is_other: q["isOther"] == json!(true),
            is_secret: q["isSecret"] == json!(true),
            options: q["options"].as_array().map(|o| {
                o.iter()
                    .map(|o| UserInputOption {
                        label: o["label"].as_str().unwrap_or("").to_owned(),
                        description: o["description"].as_str().unwrap_or("").to_owned(),
                    })
                    .collect()
            }),
        }
    }

    fn request_with(questions: Vec<UserInputQuestion>, thread: &str) -> UserInputRequest {
        UserInputRequest {
            identity: Identity {
                connection_epoch: 1,
                request_id: RequestId::Num(7.0),
                thread_id: thread.to_owned(),
                turn_id: "turn-1".to_owned(),
                item_id: "item-1".to_owned(),
            },
            questions,
            auto_resolution_ms: None,
            received_at_ms: 0,
        }
    }

    #[test]
    fn ledger_codex_question_answer_rows() {
        let mut seen = 0;
        for row in rows("ledger-codex-question.json")
            .iter()
            .filter(|r| str_at(r, "/name").starts_with("codexAnswersFromPhone"))
        {
            let name = str_at(row, "/name");
            let input = &row["input"];
            let questions = input["questions"]
                .as_array()
                .unwrap()
                .iter()
                .map(lenient_question)
                .collect();
            let request = request_with(questions, "t");
            let got = codex_answers_from_phone(
                &request,
                input.get("positional"),
                input.get("other"),
                input.get("notes"),
            );
            let got =
                got.map(|m| Value::Object(m.into_iter().map(|(k, v)| (k, json!(v))).collect()));
            assert_eq!(got.unwrap_or(Value::Null), row["expected"], "{name}");
            seen += 1;
        }
        assert_eq!(seen, 25);
        // JavaScript's `__proto__` key: refused, as the TypeScript map came up short.
        let mut q = lenient_question(
            &json!({"id": "__proto__", "question": "Q", "options": [{"label": "A"}]}),
        );
        q.is_other = false;
        assert_eq!(
            codex_answers_from_phone(&request_with(vec![q], "t"), Some(&json!(["A"])), None, None),
            None
        );
    }

    // ---- a scripted relay on 127.0.0.1:0 ---------------------------------------------------------

    #[derive(Debug, Clone)]
    pub(crate) struct Seen {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    pub(crate) type Script = Arc<dyn Fn(&Seen) -> (u16, String) + Send + Sync>;

    pub(crate) struct FakeRelay {
        pub url: String,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    impl FakeRelay {
        pub async fn start(script: Script) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&seen);
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let log = Arc::clone(&log);
                    let script = Arc::clone(&script);
                    tokio::spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut reader = BufReader::new(read);
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let mut parts = line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_owned();
                        let path = parts.next().unwrap_or("").to_owned();
                        let mut headers = Vec::new();
                        let mut length = 0;
                        loop {
                            let mut h = String::new();
                            reader.read_line(&mut h).await.unwrap();
                            let h = h.trim_end().to_owned();
                            if h.is_empty() {
                                break;
                            }
                            let (k, v) = h.split_once(": ").unwrap();
                            if k.eq_ignore_ascii_case("content-length") {
                                length = v.parse().unwrap();
                            }
                            headers.push((k.to_ascii_lowercase(), v.to_owned()));
                        }
                        let mut body = vec![0; length];
                        reader.read_exact(&mut body).await.unwrap();
                        let seen = Seen {
                            method,
                            path,
                            headers,
                            body: String::from_utf8(body).unwrap(),
                        };
                        let (status, reply) = script(&seen);
                        log.lock().unwrap().push(seen);
                        let _ = write
                            .write_all(format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}", reply.len()).as_bytes())
                            .await;
                    });
                }
            });
            Self { url, seen }
        }

        pub fn find(&self, method: &str, prefix: &str) -> Vec<Seen> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|s| {
                    s.method == method
                        && (s.path == prefix
                            || (prefix.ends_with('/') && s.path.starts_with(prefix)))
                })
                .cloned()
                .collect()
        }
    }

    pub(crate) fn key() -> SymmetricKey {
        SymmetricKey::from_slice(&KEY).unwrap()
    }

    pub(crate) fn phone_answer(answer: &Value) -> String {
        blob::seal(&key(), answer.to_string().as_bytes()).unwrap()
    }

    fn open(sealed: &str) -> Value {
        serde_json::from_slice(&blob::open(&key(), sealed).unwrap()).unwrap()
    }

    struct Env {
        _dir: TestDir,
        paths: StatePaths,
        deps: Arc<RelayDeps>,
        errors: mpsc::UnboundedReceiver<String>,
        fake: Fake,
        app: AppServer,
        request: Arc<UserInputRequest>,
    }

    fn question(text: &str) -> Value {
        json!({"id": "q1", "header": "Speed", "question": text, "isOther": false, "isSecret": false,
               "options": [{"label": "Fast", "description": "quick"}, {"label": "Slow", "description": "careful"}]})
    }

    async fn env(relay: &FakeRelay, record: Value, questions: Value) -> Env {
        let dir = TestDir::new("cx-relay");
        let root = dir.path().to_string_lossy().into_owned();
        let paths = StatePaths::from_env(&|k: &str| (k == "NOMO_CC_DIR").then(|| root.clone()));
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        std::fs::write(
            paths.sessions_dir().join("thread-1.json"),
            record.to_string(),
        )
        .unwrap();
        let seams = Seams::from_env(&|k: &str| match k {
            "NOMO_HOLD_POLL_MS" => Some("30".to_owned()),
            "NOMO_TEST_HOSTNAME" => Some("mac.local".to_owned()),
            _ => None,
        });
        let config = Arc::new(Config {
            url: relay.url.clone(),
            pairing_id: PairingId::parse("0123abcd0123abcd0123abcd0123abcd").unwrap(),
            pc_secret: PcSecret::new("pc-secret"),
            e2e_key: key(),
            machine_name: None,
        });
        let (errors_tx, errors) = mpsc::unbounded_channel();
        let deps = Arc::new(RelayDeps {
            config,
            relay: RelayClient::new().unwrap(),
            answers: AnswerStore::default(),
            paths: paths.clone(),
            seams,
            hold_pid: std::process::id(),
            errors: errors_tx,
        });
        // A real client over a scripted transport, ready, with the prompt pending.
        let (factory, mut attempts) = factory();
        let (client, mut events) = spawn_client(
            ClientOptions::for_bridge("1.0.0".into(), 1.0, Clock::real()),
            factory,
        );
        let c = client.clone();
        let started = tokio::spawn(async move { c.start().await });
        let mut fake = accept(attempts.recv().await.unwrap());
        let init = fake.sent().await;
        fake.receive(json!({"id": init["id"], "result": {}})).await;
        let _ = fake.sent().await;
        assert!(started.await.unwrap());
        fake.receive(json!({"method": "item/tool/requestUserInput", "id": 7, "params": {
            "threadId": "thread-1", "turnId": "turn-1", "itemId": "item-7", "questions": questions, "autoResolutionMs": null }}))
            .await;
        let request = loop {
            if let ClientEvent::Request(r) = events.recv().await.unwrap() {
                break r;
            }
        };
        let app = AppServer {
            client,
            identity: request.identity.clone(),
        };
        // Keep the client's events draining (the bridge's job in production).
        tokio::spawn(async move { while events.recv().await.is_some() {} });
        Env {
            _dir: dir,
            paths,
            deps,
            errors,
            fake,
            app,
            request,
        }
    }

    fn codex_record() -> Value {
        json!({"agent": "codex", "label": "proj", "title": "Speed run", "op": "update", "prio": 1, "lastEvent": "needsAttention", "sessionStartedAt": 1_700_000_000_000_i64})
    }

    fn answering(decision: Value) -> Script {
        Arc::new(move |s: &Seen| {
            if s.method == "POST" && s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else if s.method == "GET" {
                let id = s.path.rsplit('/').next().unwrap();
                let mut answer = decision.clone();
                answer["requestId"] = json!(id);
                (
                    200,
                    json!({"status": "answered", "answerBlob": phone_answer(&answer)}).to_string(),
                )
            } else {
                (200, "{}".to_owned())
            }
        })
    }

    #[tokio::test(flavor = "current_thread")]
    #[expect(
        clippy::too_many_lines,
        reason = "one hold end to end: the card POST's exact header and body shape, the poll, the answer"
    )]
    async fn posts_the_question_frame_polls_and_answers_app_server() {
        let relay = FakeRelay::start(answering(
            json!({"decision": "answer", "answers": ["Fast"]}),
        ))
        .await;
        let mut e = env(&relay, codex_record(), json!([question("How fast?")])).await;
        let mut handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        let answered = e.fake.sent().await;
        assert_eq!(
            answered,
            json!({"id": 7, "result": {"answers": {"q1": {"answers": ["Fast"]}}}})
        );
        assert_eq!(
            (&mut handle.completion).await.unwrap(),
            RemoteInputResult::Answered
        );

        let post = &relay.find("POST", "/v1/cc/decision")[0];
        let names: Vec<&str> = post
            .headers
            .iter()
            .map(|(k, _)| k.as_str())
            .filter(|k| k.starts_with("x-cc") || *k == "content-type")
            .collect();
        assert_eq!(
            names,
            [
                "content-type",
                "x-cc-pairing",
                "x-cc-auth",
                "x-cc-version",
                "x-cc-os",
                "x-cc-approvals"
            ]
        );
        assert!(
            post.headers
                .contains(&("x-cc-approvals".to_owned(), "on".to_owned()))
        );
        let body: Value = serde_json::from_str(&post.body).unwrap();
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "v",
                "sessionId",
                "requestId",
                "op",
                "prio",
                "ts",
                "attentionKind",
                "blob",
                "fallbackBlob",
                "startedAt"
            ]
        );
        assert_eq!(
            (
                body["sessionId"].as_str(),
                body["attentionKind"].as_str(),
                body["startedAt"].as_i64()
            ),
            (Some("thread-1"), Some("userInput"), Some(1_700_000_000_000))
        );
        let card = open(body["blob"].as_str().unwrap());
        assert_eq!(card["status"], "decisionPending");
        assert_eq!(card["permissionToolName"], "request_user_input");
        assert_eq!(card["permissionRequestId"], body["requestId"]);
        assert_eq!(
            card["permissionQuestions"],
            json!([{"q": "How fast?", "h": "Speed", "o": ["Fast", "Slow"], "d": ["quick", "careful"]}])
        );
        assert_eq!(card["machine"], "mac");
        assert_eq!(card["sid"], "thread-1");
        assert!(card.get("detail").is_none() && card.get("permissionQuestionsTruncated").is_none());
        let fallback = open(body["fallbackBlob"].as_str().unwrap());
        assert_eq!(fallback["status"], "needsAttention");
        assert_eq!(fallback["detail"], "Speed: How fast?");
        // The marker is retired and the row settled WORKING.
        assert!(!e.paths.sessions_dir().join("thread-1.hold").exists());
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(e.paths.sessions_dir().join("thread-1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            (record["lastEvent"].as_str(), record["prio"].as_i64()),
            (Some("working"), Some(0))
        );
        assert_eq!(open(record["blob"].as_str().unwrap())["status"], "working");
        assert!(
            handle.retire().is_some() && handle.retire().is_none(),
            "retire is idempotent"
        );
        assert!(e.errors.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_lan_answer_already_stored_is_applied_without_a_worker_poll() {
        let relay =
            FakeRelay::start(Arc::new(|_: &Seen| (200, r#"{"hold":true}"#.to_owned()))).await;
        let mut e = env(&relay, codex_record(), json!([question("Lan?")])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        // Store the answer as soon as the card's requestId is known.
        let id = handle.request_id.clone();
        e.deps.answers.put(
            &id,
            &phone_answer(&json!({"requestId": id, "decision": "deny"})),
            e.deps.seams.clock.now(),
        );
        let interrupt = e.fake.sent().await;
        assert_eq!(interrupt["method"], "turn/interrupt");
        e.fake
            .receive(json!({"id": interrupt["id"], "result": {}}))
            .await;
        assert_eq!(handle.completion.await.unwrap(), RemoteInputResult::Denied);
        assert_eq!(relay.find("GET", "/v1/cc/decision/").len(), 0);
    }

    /// D84: a blob this computer sealed (a full-text upload carries the live requestId), even given a
    /// `decision`, is never applied as the phone's answer.
    #[tokio::test(flavor = "current_thread")]
    async fn a_mac_sealed_blob_replayed_as_an_answer_is_refused() {
        let relay = FakeRelay::start(answering(json!({
            "sessionId": "s", "what": "permission-questions", "content": "x", "complete": true,
            "decision": "answer", "answers": ["Fast"]
        })))
        .await;
        let mut e = env(&relay, codex_record(), json!([question("How fast?")])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        // Bounded: applied as an answer, the run would wait on app-server forever instead of failing.
        let done = tokio::time::timeout(Duration::from_secs(10), handle.completion)
            .await
            .expect("refused at once, never handed to app-server");
        assert_eq!(done.unwrap(), RemoteInputResult::Unsupported);
        let mut reports = Vec::new();
        while let Ok(m) = e.errors.try_recv() {
            reports.push(m);
        }
        assert!(
            reports.iter().any(|m| m.contains("not a phone answer")),
            "{reports:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn declines_without_a_post_when_paused_free_or_not_codex() {
        let relay = FakeRelay::start(answering(json!({"decision": "answer"}))).await;
        let e = env(&relay, codex_record(), json!([question("Paused?")])).await;
        std::fs::write(e.paths.no_hold(), "").unwrap();
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::Unsupported
        );
        std::fs::remove_file(e.paths.no_hold()).unwrap();
        std::fs::write(e.paths.free_mode(), e.deps.seams.clock.now().0.to_string()).unwrap();
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::Unsupported
        );
        std::fs::remove_file(e.paths.free_mode()).unwrap();
        std::fs::write(
            e.paths.sessions_dir().join("thread-1.json"),
            json!({"agent": "claude"}).to_string(),
        )
        .unwrap();
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::Unsupported
        );
        assert!(relay.find("POST", "/v1/cc/decision").is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn two_definitive_polls_end_the_relay_and_an_unparseable_post_retires_its_orphan() {
        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.method == "POST" && s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else if s.method == "GET" {
                (410, String::new())
            } else {
                (200, "{}".to_owned())
            }
        }))
        .await;
        let e = env(&relay, codex_record(), json!([question("Gone?")])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::TransportError
        );
        assert_eq!(relay.find("GET", "/v1/cc/decision/").len(), 2);

        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.path == "/v1/cc/decision" {
                (200, "<html>".to_owned())
            } else {
                (200, "{}".to_owned())
            }
        }))
        .await;
        let mut e = env(&relay, codex_record(), json!([question("Garbage?")])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::TransportError
        );
        assert_eq!(
            e.errors.recv().await.unwrap(),
            "Unparseable relay response to the decision hold POST"
        );
        let resolves = relay.find("POST", "/v1/cc/decision/resolve");
        assert_eq!(resolves.len(), 1);
        assert_eq!(
            resolves[0].body,
            format!(r#"{{"requestId":"{}"}}"#, handle.request_id)
        );
        assert!(relay.find("GET", "/v1/cc/decision/").is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retiring_resolves_only_a_created_hold() {
        // Pending forever: the relay polls until retired.
        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else {
                (200, r#"{"status":"pending"}"#.to_owned())
            }
        }))
        .await;
        let e = env(&relay, codex_record(), json!([question("Live?")])).await;
        let mut handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        while relay.find("GET", "/v1/cc/decision/").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(e.paths.sessions_dir().join("thread-1.hold").exists());
        handle.retire().unwrap().await.unwrap();
        assert_eq!(
            (&mut handle.completion).await.unwrap(),
            RemoteInputResult::ResolvedElsewhere
        );
        assert_eq!(relay.find("POST", "/v1/cc/decision/resolve").len(), 1);
        assert!(!e.paths.sessions_dir().join("thread-1.hold").exists());

        // Retired before any hold: no POST at all, nothing to resolve.
        let relay2 =
            FakeRelay::start(Arc::new(|_: &Seen| (200, r#"{"hold":true}"#.to_owned()))).await;
        let e2 = env(&relay2, codex_record(), json!([question("Early?")])).await;
        let mut early = start_codex_remote_input(
            Arc::clone(&e2.request),
            Arc::clone(&e2.deps),
            e2.app.clone(),
            Box::new(|| {}),
        );
        let retire = early.retire().unwrap();
        assert_eq!(
            (&mut early.completion).await.unwrap(),
            RemoteInputResult::ResolvedElsewhere
        );
        retire.await.unwrap();
        assert!(relay2.find("POST", "/v1/cc/decision/resolve").is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_cut_picker_says_so_tees_the_uncut_set_and_parks_it_sealed() {
        let relay = FakeRelay::start(answering(
            json!({"decision": "answer", "answers": ["Fast"]}),
        ))
        .await;
        let long = "L".repeat(300);
        let mut e = env(&relay, codex_record(), json!([question(&long)])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        let _ = e.fake.sent().await;
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::Answered
        );
        let post = &relay.find("POST", "/v1/cc/decision")[0];
        let card = open(
            serde_json::from_str::<Value>(&post.body).unwrap()["blob"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(
            card.as_object()
                .unwrap()
                .keys()
                .next_back()
                .map(String::as_str),
            Some("permissionQuestionsTruncated")
        );
        let full = &relay.find("POST", "/v1/cc/full")[0];
        let body: Value = serde_json::from_str(&full.body).unwrap();
        assert_eq!(
            (body["what"].as_str(), body["sessionId"].as_str()),
            (Some("permission-questions"), Some("thread-1"))
        );
        assert!(!full.body.contains(&long), "never in plaintext");
        let sealed = open(body["blob"].as_str().unwrap());
        assert_eq!(
            sealed["requestId"].as_str(),
            Some(handle.request_id.as_str())
        );
        assert!(sealed["content"].as_str().unwrap().contains(&long));
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(e.paths.sessions_dir().join("thread-1.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            record["permissionFullRequestId"].as_str(),
            Some(handle.request_id.as_str())
        );
        assert!(
            record["permissionQuestionsFull"]
                .as_str()
                .unwrap()
                .contains(&long)
        );
    }

    /// HD-84: the completion never rejects. A step that fails AFTER the hold was created (the marker write,
    /// a sealed `null` answer) is reported, retires the worker card with exactly one `/resolve`, and
    /// completes `TransportError` (CRI › a throwing dependency degrades instead of rejecting…). The report
    /// is sent before the completion resolves, so it is read without waiting.
    #[tokio::test(flavor = "current_thread")]
    async fn a_failure_after_the_hold_is_reported_resolved_and_degrades() {
        // A sealed `null` answer: `null.requestId` threw in TypeScript (the catch path).
        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.method == "POST" && s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else if s.method == "GET" {
                (
                    200,
                    json!({"status": "answered", "answerBlob": phone_answer(&Value::Null)})
                        .to_string(),
                )
            } else {
                (200, "{}".to_owned())
            }
        }))
        .await;
        let mut e = env(&relay, codex_record(), json!([question("Null?")])).await;
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::TransportError
        );
        assert_eq!(
            e.errors.try_recv().unwrap(),
            "Codex remote input failed: the phone answer is not an object"
        );
        let resolves = relay.find("POST", "/v1/cc/decision/resolve");
        assert_eq!(resolves.len(), 1);
        assert_eq!(
            resolves[0].body,
            format!(r#"{{"requestId":"{}"}}"#, handle.request_id)
        );

        // The hold marker cannot be written (a directory squats its path): the card is up, so it is
        // retired, and the relay never polls.
        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else {
                (200, r#"{"status":"pending"}"#.to_owned())
            }
        }))
        .await;
        let mut e = env(&relay, codex_record(), json!([question("Marker?")])).await;
        std::fs::create_dir(e.paths.sessions_dir().join("thread-1.hold")).unwrap();
        let handle = start_codex_remote_input(
            Arc::clone(&e.request),
            Arc::clone(&e.deps),
            e.app.clone(),
            Box::new(|| {}),
        );
        assert_eq!(
            handle.completion.await.unwrap(),
            RemoteInputResult::TransportError
        );
        assert_eq!(
            e.errors.try_recv().unwrap(),
            "Codex remote input failed: could not write the hold marker"
        );
        assert_eq!(relay.find("POST", "/v1/cc/decision/resolve").len(), 1);
        assert!(relay.find("GET", "/v1/cc/decision/").is_empty());
    }
}
