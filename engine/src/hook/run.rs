//! The Claude/Codex status pipeline driver, in the order of plan 3.5 (`hook.ts` `runHook`,
//! `retireLineageSession`, `reconcileProvisional`, `sessionOrigin`, `transcriptStartMs`; `shared.ts`
//! `postFullText`).
//!
//! The ORDER of side effects is the contract (facts, "Traps" 8 and 10): the stand-down gate before
//! anything; the liveness stamp and the Codex notify repair before the pairing gate; the interrupt before
//! every suppression and any network call; the creation guards in a fixed order; the record written (with
//! `lastEnvTs` and a pessimistic `donePending`) BEFORE the frame leaves; the full-text upload started
//! before the event is handed over and joined before exit. Every failure is silent: exit 0, stdout empty
//! except the interrupt line.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::io::Write;
use std::path::Path;
use std::thread::JoinHandle;

use serde::Serialize;

use super::guards::{self, SuppressTrace};
use super::interrupt;
use super::plan::{self, HookEvent, LimitReset, OpPlan, PRESS_ENTER_DETAIL};
use super::stash::{self, StashContext};
use super::{HookEnv, HookInput, seal_frame, stamp_liveness, stands_down};
use crate::agents::codex::discover::find_provisional_for_pid;
use crate::agents::codex::ghost;
use crate::agents::codex::plan_picker::{self, PickerState};
use crate::agents::title::parse_iso_ms;
use crate::agents::{Agent, InterruptMode, TrackedSession, claude, codex};
use crate::base::clock::{Clock, UnixMillis};
use crate::base::config::{Config, load_config, load_pending_config};
use crate::base::fsx;
use crate::base::json::{LenientStr, from_object_text, to_js_json};
use crate::base::jsstr::js_trim;
use crate::base::paths::StatePaths;
use crate::base::procs::{Pid, redact_command_line};
use crate::base::tier;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::crypto::blob;
use crate::helper::ownership::{HelperStatus, ensure_helper};
use crate::hold::codex_policy::turn_reviewer;
use crate::outbox::deliver::{self, SendEnv, SendMeta, SendResult};
use crate::session::SessionId;
use crate::session::marker::{InterruptFlag, clear_interrupt_flag, interrupt_flag_set};
use crate::session::record::{
    Approvals, Failure, Origin, Outcome, Record, SessionOrigin, Track, record_path,
    track_session_at, turn_keys,
};
use crate::wire::blob::{
    DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug, Status,
    format_plan_picker_debug, full_text_for_record, record_full_text_is_complete,
};
use crate::wire::envelope::{AttentionKind, Op, Prio, next_envelope_ts};
use crate::wire::relay::{self, Auth};

/// How much of the transcript head is read (`TITLE_SCAN_BYTES`), at most once per run, shared by the
/// title and model scanners, the creation guards and the start-time read.
pub const TITLE_SCAN_BYTES: usize = 128 * 1024;

/// `runHook(agent)`: the whole pipeline for one event. `raw` is the stdin text; `out` is stdout (only the
/// interrupt line is ever written). Never fails.
pub fn run_hook(env: &HookEnv, agent: Agent, raw: &str, out: &mut impl Write) {
    let mut full_upload: Option<JoinHandle<()>> = None;
    run(env, agent, raw, out, &mut full_upload);
    // Let the parallel full-text upload finish before the process exits (it has been in flight for the
    // whole hand-over, so this is almost always already done).
    if let Some(upload) = full_upload {
        let _ = upload.join();
    }
}

/// Facts read lazily, at most once per run.
struct Lazy<'e> {
    env: &'e HookEnv,
    transcript_path: &'e str,
    prefix: OnceCell<String>,
    hook_command: OnceCell<Option<String>>,
    ancestor_commands: OnceCell<Vec<(Pid, Option<String>)>>,
    tracked: OnceCell<Vec<TrackedSession>>,
    helper: OnceCell<HelperStatus>,
}

impl<'e> Lazy<'e> {
    fn new(env: &'e HookEnv, transcript_path: &'e str) -> Self {
        Self {
            env,
            transcript_path,
            prefix: OnceCell::new(),
            hook_command: OnceCell::new(),
            ancestor_commands: OnceCell::new(),
            tracked: OnceCell::new(),
            helper: OnceCell::new(),
        }
    }

    /// The transcript head ("" when there is none yet or it is unreadable).
    fn prefix(&self) -> &str {
        self.prefix.get_or_init(|| {
            if self.transcript_path.is_empty() {
                String::new()
            } else {
                fsx::read_prefix(Path::new(self.transcript_path), TITLE_SCAN_BYTES)
                    .unwrap_or_default()
            }
        })
    }

    /// The invoking agent process's command line (`pidCommand(process.ppid)`).
    fn hook_command(&self) -> Option<&str> {
        self.hook_command
            .get_or_init(|| self.env.pid_command(self.env.hook_pid))
            .as_deref()
    }

    /// Its ancestors' pids and command lines (`pidAncestors` + `pidCommand`).
    fn ancestor_commands(&self) -> &[(Pid, Option<String>)] {
        self.ancestor_commands
            .get_or_init(|| self.env.ancestor_commands(self.env.hook_pid))
    }

    fn ancestor_args(&self) -> Vec<Option<&str>> {
        self.ancestor_commands()
            .iter()
            .map(|(_, c)| c.as_deref())
            .collect()
    }

    fn tracked(&self) -> &[TrackedSession] {
        self.tracked
            .get_or_init(|| guards::read_tracked_sessions(&self.env.paths.sessions_dir()))
    }

    /// `ensureWatchdogStatus`, ONCE per run and only when a frame is about to go out.
    fn helper(&self) -> &HelperStatus {
        self.helper.get_or_init(|| {
            ensure_helper(&self.env.paths.watchdog_pid(), self.env.seams.skip_helper)
        })
    }
}

/// The adapter's title for this agent (`adapter.title`).
fn adapter_title(
    env: &HookEnv,
    agent: Agent,
    session_id: &str,
    prefix: &str,
    input: &HookInput<'_>,
    transcript_path: &str,
) -> Option<String> {
    match agent {
        Agent::Codex => codex::title(session_id, prefix, input, &env.codex_home),
        _ => claude::title(prefix, input, transcript_path),
    }
}

/// The adapter's model for this agent (`adapter.model`).
fn adapter_model(
    env: &HookEnv,
    agent: Agent,
    prefix: &str,
    input: &HookInput<'_>,
    transcript_path: &str,
) -> Option<String> {
    match agent {
        Agent::Codex => codex::model(input, prefix, transcript_path, &env.codex_home),
        _ => claude::model(prefix, transcript_path),
    }
}

/// `transcriptStartMs`: the first JSONL line of the head that parses with a top-level string `timestamp`
/// `Date.parse` accepts (Claude's meta lines carry none; Codex's `session_meta` does).
pub fn transcript_start_ms(prefix: &str) -> Option<UnixMillis> {
    #[derive(serde::Deserialize)]
    struct Row<'a> {
        #[serde(borrow, default)]
        timestamp: LenientStr<'a>,
    }
    prefix
        .split('\n')
        .filter(|line| line.contains("\"timestamp\""))
        .find_map(|line| {
            let mut scratch = None;
            let row = from_object_text::<Row<'_>>(line, &mut scratch)?;
            parse_iso_ms(row.timestamp.get()?).map(UnixMillis)
        })
}

/// `sessionOrigin`: the record's local provenance, from the payload and the invoking process. The caller
/// passes the command line already REDACTED (NOM-242): the raw argv never reaches a record or a trace.
pub fn session_origin<'a>(
    input: &'a HookInput<'a>,
    ppid: Pid,
    redacted_command: Option<&'a str>,
) -> SessionOrigin<'a> {
    SessionOrigin {
        hook_event_name: input.event(),
        source: input.source.non_empty(),
        agent_id: input.agent_id.non_empty(),
        agent_type: input.agent_type.non_empty(),
        cwd: input.cwd.non_empty(),
        ppid: ppid.0,
        ppid_command: redacted_command,
    }
}

#[derive(Serialize)]
struct RetireTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hook_event_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    queued: Option<bool>,
}

#[derive(Serialize)]
struct CreateTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    hook_event_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a str>,
    origin: SessionOrigin<'a>,
}

#[derive(Serialize)]
struct HoldYieldTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    agent: &'static str,
    hook_event_name: &'a str,
}

#[derive(Serialize)]
struct PlanPickerTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    source: &'static str,
    classifier: &'a str,
    marker: &'static str,
    #[serde(rename = "daemonQuery")]
    daemon_query: &'static str,
    #[serde(rename = "daemonIgnored")]
    daemon_ignored: bool,
    #[serde(rename = "ttlFired")]
    ttl_fired: bool,
    settle: &'static str,
    #[serde(rename = "correctionPosted")]
    correction_posted: bool,
    #[serde(rename = "doneBy")]
    done_by: Option<&'static str>,
}

/// `tracePlanPickerDecision` for the hook and the notify backstop: the fixed-shape Plan-picker line, with
/// the explicit defaults that keep grep/jq queries stable (`doneBy: null` when nobody sent a done).
pub fn trace_plan_picker(
    env: &HookEnv,
    session_id: &str,
    source: &'static str,
    classifier: &str,
    marker: &'static str,
    done_by: Option<&'static str>,
) {
    env.trace.write(
        env.seams.clock.now(),
        &PlanPickerTrace {
            event: "plan-picker",
            session_id,
            source,
            classifier,
            marker,
            daemon_query: "not-queried",
            daemon_ignored: false,
            ttl_fired: false,
            settle: "none",
            correction_posted: false,
            done_by,
        },
    );
}

/// What a full text is (`FullTextKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullTextKind {
    Plan,
    PermissionDetail,
    PermissionQuestions,
}

impl FullTextKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            FullTextKind::Plan => "plan",
            FullTextKind::PermissionDetail => "permission-detail",
            FullTextKind::PermissionQuestions => "permission-questions",
        }
    }
}

#[derive(Serialize)]
struct FullTextPlain<'a> {
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'static str,
    #[serde(rename = "requestId", skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
    content: &'a str,
    complete: bool,
}

#[derive(Serialize)]
struct FullTextBody<'a> {
    v: u8,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    what: &'static str,
    blob: &'a str,
}

/// `postFullText`, STARTED: seal `{sessionId, what, requestId?, content, complete}` and upload it to
/// `POST /v1/cc/full` on its own thread, so it rides in parallel with the event; the caller joins the
/// handle before exiting. Nothing when there is no content (nothing was cut) or the pairing is free.
/// Never retried; the tier marker follows the answer. `sessionId` and `what` ride inside the seal too:
/// the relay is blind, so a substituted body would otherwise be undetectable.
pub fn start_full_text_upload(
    paths: &StatePaths,
    config: &Config,
    clock: Clock,
    session_id: &str,
    what: FullTextKind,
    content: Option<&str>,
    request_id: Option<&str>,
) -> Option<JoinHandle<()>> {
    let content = content?;
    if tier::is_free_mode(paths, clock.now()) {
        return None;
    }
    let plain = to_js_json(&FullTextPlain {
        session_id,
        what: what.as_str(),
        request_id,
        content,
        complete: record_full_text_is_complete(content),
    })
    .ok()?;
    let sealed = blob::seal(&config.e2e_key, plain.as_bytes()).ok()?;
    let body = to_js_json(&FullTextBody {
        v: 2,
        session_id,
        what: what.as_str(),
        blob: &sealed,
    })
    .ok()?;
    let request = relay::full_text_request(
        &config.url,
        Auth {
            pairing_id: &config.pairing_id,
            pc_secret: &config.pc_secret,
        },
        &PluginVersion::current(),
        body,
    );
    // The upload thread owns its copy of the state paths: ownership genuinely splits across threads.
    let paths = paths.clone();
    std::thread::Builder::new()
        .name("full-text".into())
        .spawn(move || {
            if let Ok(response) = relay::send_blocking(&request) {
                let signal =
                    tier::tier_signal(response.status, || Some(response.body_text().into_owned()));
                tier::apply_tier(&paths, signal, clock.now());
            }
        })
        .ok()
}

/// The hand-over context of this process.
fn send_env(env: &HookEnv) -> SendEnv<'_> {
    SendEnv {
        paths: &env.paths,
        seams: &env.seams,
        trace: &env.trace,
        uid: env.outbox_uid(),
    }
}

/// `retireLineageSession`: send a session's blob-less end (the relay's HARD DELETE) through the outbox,
/// queued behind any of its frames still there (a frame sent after the delete would recreate the row),
/// and unlink its record EVEN IF the end was not delivered (a same-pid record left behind looks healthy
/// to the helper forever; the worker's eviction is the network backstop).
fn retire_lineage_session(
    env: &HookEnv,
    lazy: &Lazy<'_>,
    config: &Config,
    session_id: &SessionId,
    agent: Agent,
    input: &HookInput<'_>,
    reason: &str,
) {
    // Never at or below the last ts this session sealed (NOM-265): the relay drops an end stamped below the
    // row's last ts as stale, so after a clock step back the delete never landed and the row stayed a ghost.
    let sessions_dir = env.paths.sessions_dir();
    let latest = Record::read(&sessions_dir, session_id).and_then(|r| r.latest_ts());
    let ts = next_envelope_ts(latest, env.seams.clock.now());
    let Ok(json) = super::bare_end_json(session_id.as_str(), ts) else {
        return;
    };
    let result = deliver::send_hook_frame(
        &send_env(env),
        config,
        &deliver::Envelope {
            session_id: session_id.as_str(),
            op: Op::End,
            prio: Prio::Normal,
            blob: None,
            json: &json,
        },
        &SendMeta {
            agent: agent.as_str(),
            event: input.event(),
            helper: Some(lazy.helper()),
            queue_behind_session: true,
            stderr: true,
        },
        || {},
    );
    fsx::remove_if_present(&record_path(&sessions_dir, session_id));
    env.trace.write(
        env.seams.clock.now(),
        &RetireTrace {
            event: "retire",
            session_id: session_id.as_str(),
            agent: agent.as_str(),
            hook_event_name: input.hook_event_name.get(),
            source: input.source.get(),
            reason,
            delivered: Some(matches!(result, SendResult::Direct(o) if o.settled())),
            queued: (result == SendResult::Queued).then_some(true),
        },
    );
}

#[derive(Serialize)]
struct ProvisionalMissTrace {
    event: &'static str,
    #[serde(rename = "hookPid")]
    hook_pid: u32,
    provisionals: Vec<String>,
}

#[derive(Serialize)]
struct ProvisionalEndTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    by: &'static str,
    #[serde(rename = "hookPid")]
    hook_pid: u32,
    delivered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    ms: u64,
}

/// `reconcileProvisional` (Codex, direct path only): a real hook fired for this TUI, so end the
/// PROVISIONAL row the helper surfaced ahead of it (matched by pid, with an ancestor fallback). Its file
/// is deleted only on a 2xx (or in free mode, with no request): it is the ONLY retry handle, and both
/// retry paths match provisionals by their file. No tier or gone-strike handling here.
/// REMOVABLE with the discovery feature once openai/codex#15269 ships.
fn reconcile_provisional(env: &HookEnv, config: &Config) {
    let sessions_dir = env.paths.sessions_dir();
    let provisionals = guards::read_provisionals(&sessions_dir);
    if provisionals.is_empty() {
        return;
    }
    let Some(sentinel) =
        find_provisional_for_pid(&provisionals, env.hook_pid, |p| env.ancestors(p))
    else {
        // The trace that tells a ppid mismatch (a hook run from a daemon) apart from a lost end.
        env.trace.write(
            env.seams.clock.now(),
            &ProvisionalMissTrace {
                event: "provisional-miss",
                hook_pid: env.hook_pid.0,
                provisionals: provisionals
                    .iter()
                    .map(|p| format!("{}@{}", p.session_id.as_str(), p.pid.0))
                    .collect(),
            },
        );
        return;
    };
    let clock = env.seams.clock;
    let started = std::time::Instant::now();
    // A free pairing: the relay holds no row for it, so there is nothing to end.
    let mut delivered = tier::is_free_mode(&env.paths, clock.now());
    let mut status = None;
    let mut error = None;
    // Past the row's start (NOM-265): the relay's last ts for a provisional is its start's, which the
    // record keeps as `ts` (heartbeats never advance it), and an end below it is dropped as stale. Past a
    // `lastEnvTs` too, should the record carry one (NOM-282): the same rule as the lineage retire.
    let latest = Record::read(&sessions_dir, &sentinel.session_id).and_then(|r| r.latest_ts());
    let ts = next_envelope_ts(latest, clock.now());
    if !delivered && let Ok(json) = super::bare_end_json(sentinel.session_id.as_str(), ts) {
        let request = relay::event_request(
            &config.url,
            Auth {
                pairing_id: &config.pairing_id,
                pc_secret: &config.pc_secret,
            },
            &PluginVersion::current(),
            tier::local_approvals(&env.paths),
            relay::Role::Hook,
            json,
        );
        match relay::send_blocking(&request) {
            Ok(response) => {
                status = Some(response.status);
                delivered = (200..300).contains(&response.status);
            }
            Err(e) => error = Some(deliver::PostError::from_relay(&e).as_str()),
        }
    }
    env.trace.write(
        clock.now(),
        &ProvisionalEndTrace {
            event: "provisional-end",
            session_id: sentinel.session_id.as_str(),
            by: "hook",
            hook_pid: env.hook_pid.0,
            delivered,
            status,
            error,
            ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        },
    );
    if delivered {
        fsx::remove_if_present(&record_path(&sessions_dir, &sentinel.session_id));
    }
}

/// Does this event open a turn, so that its anchor (`turnStartedAt`) starts now?
///
/// A prompt does, and any `SessionStart` but a mid-turn compaction. So does ANYTHING that goes on after the
/// turn failed: the phone keeps "Failed" for every later done with the same anchor, so a turn that recovers
/// (Claude Code resumes after its limit, by itself or on Enter; work goes on after a new sign-in; a
/// background agent wakes the session) would end as "Failed". No list of events: any of them can be first.
fn opens_turn(input: &HookInput<'_>, plan: OpPlan, existing: Option<&Record>) -> bool {
    match input.event() {
        "UserPromptSubmit" => return true,
        "SessionStart" => return input.source.get() != Some("compact"),
        // The same failed turn ending once more is not a turn going on.
        "StopFailure" | "Interrupt" | "SessionEnd" => return false,
        _ => {}
    }
    if plan::limit_reset(input).is_some() {
        return true;
    }
    existing.is_some_and(|record| {
        // The "press Enter" row already has the new anchor. An answer with no tool call is its first event
        // after that, and "done in 0 s" would be wrong.
        let finishes_after_enter = plan.op == Op::Done && record.op() != Some(Op::Done);
        // After an Esc only a new tool call proves that work goes on (a background agent woke the session);
        // a tool that was already running still reports its end.
        let woken = record.outcome() == Some(Outcome::Interrupted) && input.event() == "PreToolUse";
        woken || (record.turn_failed() && !finishes_after_enter)
    })
}

/// Who reviews this Codex turn. Only its rollout says so, and `read` searches the end of that file: once per
/// turn, then the answer is kept on the record, "it does not say" included. Not at the prompt, where the turn's
/// context is not written yet.
fn turn_approvals(
    event: &str,
    turn_id: Option<&str>,
    existing: Option<&Record>,
    read: impl FnOnce(&str) -> Option<Approvals>,
) -> Option<Approvals> {
    let turn = turn_id.filter(|t| !t.is_empty())?;
    existing
        .filter(|r| r.turn_id() == Some(turn))
        .and_then(Record::approvals)
        .or_else(|| {
            let opening = matches!(event, "SessionStart" | "UserPromptSubmit");
            (!opening).then(|| read(turn).unwrap_or(Approvals::Unknown))
        })
}

/// The `detail` of the needsAttention blob the record last sent, opened with the current key
/// (`attentionDetailOf`): the plaintext never lands on disk a second time. Any failure: no detail.
fn attention_detail_of(record: Option<&Record>, config: &Config) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Plain<'a> {
        #[serde(borrow, default)]
        detail: LenientStr<'a>,
    }
    let record = record?;
    if record.last_event() != Some("needsAttention") {
        return None;
    }
    let opened = blob::open(&config.e2e_key, record.blob()?).ok()?;
    let text = String::from_utf8(opened).ok()?;
    let mut scratch = None;
    let plain = from_object_text::<Plain<'_>>(&text, &mut scratch)?;
    plain.detail.non_empty().map(str::to_owned)
}

/// The optional fields of a `suppress` line.
#[derive(Debug, Default, Clone, Copy)]
struct SuppressExtra<'a> {
    broker_pid: Option<u32>,
    broker_match: Option<&'static str>,
    predecessor: Option<&'a str>,
    effective: Option<&'a str>,
}

/// The same event with another field value: TypeScript spreads a new object (`{...input, key}`).
fn with_field<'a>(input: &HookInput<'a>, edit: impl FnOnce(&mut HookInput<'a>)) -> HookInput<'a> {
    let mut copy = input.clone();
    edit(&mut copy);
    copy
}

#[expect(
    clippy::too_many_lines,
    reason = "one pipeline in the documented order; splitting it would hide the order that is the contract"
)]
fn run(
    env: &HookEnv,
    entry_agent: Agent,
    raw: &str,
    out: &mut impl Write,
    full_upload: &mut Option<JoinHandle<()>>,
) {
    let mut scratch = None;
    let Some(input) = HookInput::parse(raw, &mut scratch) else {
        return;
    };
    // Cursor, Devin and Grok run Claude-shaped hooks with their own payloads: FIRST, before the stamp.
    if stands_down(env, entry_agent, &input, raw) {
        return;
    }
    // No (or an unsafe) session id: nothing is written or sent, not even the liveness stamp (plan 5.6
    // D14, D28).
    let Some(reported) = input.session() else {
        return;
    };

    // Codex ≥0.142 runs installed Claude Code plugins as hook sources, so the CLAUDE entry can fire inside
    // a Codex session. A per-turn `turn_id`, or a transcript under `/.codex/` (session-scoped Codex events
    // carry no turn_id), restamps the agent to Codex for the whole run. A `/.claude/` path never flips. On
    // Windows the transcript is `C:\Users\me\.codex\…`, so `\` counts as a separator there (NOM-343).
    let agent = if entry_agent == Agent::Claude
        && (input.turn_id.non_empty().is_some()
            || input
                .transcript_path
                .get()
                .is_some_and(|p| crate::base::paths::node::goes_through(p, ".codex")))
    {
        Agent::Codex
    } else {
        entry_agent
    };

    stamp_liveness(env, agent);
    // The notify self-repair: Codex only, SessionStart only, BEFORE the pairing gate (an unpaired machine
    // can carry a broken notify line too). Fail-open.
    if agent == Agent::Codex && input.event() == "SessionStart" {
        let _ = super::notify_wire::repair_notify_wiring(env.home.as_deref(), &env.codex_home);
    }

    let transcript_path = input.transcript_path.get().unwrap_or("");
    let lazy = Lazy::new(env, transcript_path);
    let clock = env.seams.clock;

    let Some(config) = load_config(&env.paths) else {
        // A PENDING pairing stashes this event for the completer; unpaired-and-not-pairing is inert.
        if let Some(pending) = load_pending_config(&env.paths) {
            let machine = env.machine(pending.machine_name.as_deref());
            let title = adapter_title(
                env,
                agent,
                reported.as_str(),
                lazy.prefix(),
                &input,
                transcript_path,
            );
            let model = adapter_model(env, agent, lazy.prefix(), &input, transcript_path);
            stash::stash_pending_event(
                &env.paths,
                &input,
                &StashContext {
                    agent,
                    machine: &machine,
                    title: title.as_deref(),
                    model: model.as_deref(),
                    now: clock.now(),
                    pid: env.hook_pid,
                },
            );
        }
        return;
    };
    let machine = env.machine(config.machine_name.as_deref());
    let hook_name = input.event();
    let sessions_dir = env.paths.sessions_dir();

    // PHONE INTERRUPT, before every suppression return and any network call, keyed on the REPORTED id
    // (the record file's stem, which the phone sealed into the command). The line is flushed before the
    // hook goes on; Claude Code acts on it when this process exits.
    let mut interrupted = false;
    if agent.interrupt_mode() == InterruptMode::HookFlag {
        if interrupt::clears_interrupt_flag(&input) {
            clear_interrupt_flag(&sessions_dir, &reported, InterruptFlag::Claude);
        } else if let Some(line) = interrupt::interrupt_line(hook_name)
            && interrupt_flag_set(&sessions_dir, &reported, clock.now(), InterruptFlag::Claude)
        {
            interrupted = true;
            interrupt::write_interrupt_line(out, line);
        }
    }

    let source = input.source.get().unwrap_or("");
    let source_field = (!source.is_empty()).then_some(source);
    let suppress = |guard: &'static str, reason: &str, extra: SuppressExtra<'_>| {
        env.trace.write(
            clock.now(),
            &SuppressTrace {
                event: "suppress",
                session_id: reported.as_str(),
                agent: agent.as_str(),
                hook_event_name: hook_name,
                source: source_field,
                guard,
                reason,
                broker_pid: extra.broker_pid,
                broker_match: extra.broker_match,
                predecessor_session_id: extra.predecessor,
                effective_session_id: extra.effective,
            },
        );
    };

    // One record read serves every guard. A Codex retired-owner marker counts as no record FOR A CODEX HOOK: a
    // genuine interactive hook rebuilds it whole, a headless resume stays suppressed. To any other agent's hook
    // it is still Codex's row (NOM-282: hidden here, it slipped past the check below and the frame went out).
    let mut existing = Record::read(&sessions_dir, &reported).filter(|r| {
        !(agent == Agent::Codex && r.agent_literal() == Some("codex") && r.retired_at().is_some())
    });
    // Another agent's row under this id is never taken over (NOM-266): no rewrite, no frame, no deletion.
    if existing.as_ref().is_some_and(|r| r.agent() != Some(agent)) {
        suppress(
            "other-agent",
            "the record under this session id belongs to another agent",
            SuppressExtra::default(),
        );
        return;
    }

    // Claude's openai-codex companion runs a headless Codex app-server under a dedicated broker: delegated
    // work, never a user's session. Structural proof from the process ancestry (missing data fails open);
    // it applies to an EXISTING row too, which an older plugin minted and which is retired here.
    if agent == Agent::Codex
        && let Some(broker) = ghost::companion_broker_evidence(
            env.hook_pid,
            lazy.hook_command(),
            lazy.ancestor_commands(),
        )
    {
        let reason = format!("broker ancestry proven by {}", broker.matched_by.as_str());
        if existing.is_some() {
            retire_lineage_session(
                env,
                &lazy,
                &config,
                &reported,
                agent,
                &input,
                &format!("codex companion {reason}"),
            );
        }
        suppress(
            "codex-companion-broker",
            &reason,
            SuppressExtra {
                broker_pid: Some(broker.pid.0),
                broker_match: Some(broker.matched_by.as_str()),
                ..SuppressExtra::default()
            },
        );
        return;
    }

    // `/clear` lineage (Claude): a new id on the SAME process, and no SessionEnd for the old one. Retire the
    // newest old Claude row on this pid. (TypeScript then drops it from the cached tracked list for later
    // guards; the only later reader of that list is the Codex child-ghost guard, never reached by Claude.)
    let clear_lineage = existing.is_none()
        && hook_name == "SessionStart"
        && source == "clear"
        && agent == Agent::Claude;
    if clear_lineage
        && let Some(predecessor) =
            claude::clear_predecessor(reported.as_str(), env.hook_pid, lazy.tracked())
    {
        retire_lineage_session(
            env,
            &lazy,
            &config,
            &predecessor.session_id,
            agent,
            &input,
            "claude SessionStart source:clear",
        );
    }

    // Claude daemon fork/replay: the command names the old transcript; a tracked predecessor's row is
    // reused for this SessionStart (not a blanket suppression: a later real prompt under the new id takes
    // no alias and creates the continued fork normally).
    let mut fork_predecessor: Option<SessionId> = None;
    let mut alias_input: Option<HookInput<'_>> = None;
    if existing.is_none()
        && hook_name == "SessionStart"
        && agent == Agent::Claude
        && let Some(predecessor) =
            claude::fork_resume_predecessor(lazy.hook_command()).and_then(|p| SessionId::parse(&p))
        && let Some(predecessor_record) = Record::read(&sessions_dir, &predecessor)
    {
        suppress(
            "claude-fork-reemission",
            "daemon fork/resume SessionStart reused the already-tracked predecessor row",
            SuppressExtra {
                predecessor: Some(predecessor.as_str()),
                effective: Some(predecessor.as_str()),
                ..SuppressExtra::default()
            },
        );
        alias_input = Some(with_field(&input, |i| {
            i.session_id = LenientStr(Some(Cow::Owned(predecessor.as_str().to_owned())));
        }));
        existing = Some(predecessor_record);
        fork_predecessor = Some(predecessor);
    }
    // The effective session: the reported one, or the predecessor whose row the replay reuses.
    let reused_fork_predecessor = fork_predecessor.is_some();
    let session_id = fork_predecessor.as_ref().unwrap_or(&reported);

    // App-server child ghosts (Codex): a never-tracked empty child id sharing a pid with a tracked session.
    if existing.is_none()
        && agent == Agent::Codex
        && !lazy.tracked().is_empty()
        && ghost::child_session_ghost(
            reported.as_str(),
            lazy.prefix(),
            env.hook_pid,
            lazy.tracked(),
        )
    {
        suppress(
            "codex-child-session",
            "never-tracked empty child id shares a pid with a tracked Codex session",
            SuppressExtra::default(),
        );
        return;
    }

    let prompt_bearing = hook_name == "UserPromptSubmit"
        && input.prompt.get().is_some_and(|p| !js_trim(p).is_empty());

    // Adapter creation suppression (Codex subagent / headless exec / promptless / internal-job rollouts).
    if existing.is_none()
        && agent == Agent::Codex
        && let Some(s) = ghost::creation_suppression(
            reported.as_str(),
            lazy.prefix(),
            transcript_path,
            prompt_bearing,
            &env.codex_home,
        )
    {
        suppress(s.guard, s.reason, SuppressExtra::default());
        return;
    }

    // Headless/daemon invocations (Claude): a never-tracked id from a `claude -p`-shaped invoker or a
    // daemon/launcher ancestry never gets a Stop. A continued fork's real prompt is not deferred.
    let continued_fork_prompt = prompt_bearing
        && agent == Agent::Claude
        && claude::fork_resume_predecessor(lazy.hook_command()).is_some();
    if existing.is_none()
        && !continued_fork_prompt
        && agent == Agent::Claude
        && claude::headless_invocation(
            lazy.hook_command(),
            &lazy.ancestor_args(),
            env.claude_entrypoint.as_deref(),
        )
    {
        suppress(
            "claude-headless-invocation",
            "invoking process or ancestor matches a non-interactive/daemon discriminator",
            SuppressExtra::default(),
        );
        return;
    }

    // Desktop-app phantoms (Claude): a never-tracked desktop id waits for its first prompt-bearing hook
    // (opening the app mints ~9 ids that never prompt, and it re-warms old conversations in the background).
    if existing.is_none()
        && !prompt_bearing
        && agent == Agent::Claude
        && claude::desktop_invocation(
            lazy.hook_command(),
            &lazy.ancestor_args(),
            env.claude_entrypoint.as_deref(),
        )
    {
        suppress(
            "claude-desktop-no-prompt",
            "never-tracked desktop-app session id has not carried a user prompt yet",
            SuppressExtra::default(),
        );
        return;
    }

    // The LAST NON-EMPTY title and model: a hook whose bounded reads find nothing keeps the record's.
    let title = adapter_title(
        env,
        agent,
        reported.as_str(),
        lazy.prefix(),
        &input,
        transcript_path,
    )
    .or_else(|| existing.as_ref().and_then(|r| r.title().map(str::to_owned)));
    // A clear transition without any title is not a useful row yet (the predecessor is already retired).
    if existing.is_none() && clear_lineage && title.as_deref().is_none_or(str::is_empty) {
        suppress(
            "claude-clear-untitled",
            "clear-lineage SessionStart has no prompt/title yet",
            SuppressExtra::default(),
        );
        return;
    }
    let model = adapter_model(env, agent, lazy.prefix(), &input, transcript_path)
        .or_else(|| existing.as_ref().and_then(|r| r.model().map(str::to_owned)));
    let sent_done = existing.as_ref().is_some_and(Record::sent_done);
    let started_at = existing
        .as_ref()
        .and_then(Record::session_started_at)
        .or_else(|| transcript_start_ms(lazy.prefix()));
    // "Opened, no prompt yet": over no record (a fresh open), a done record (a resume at the idle prompt)
    // or a record already awaiting; never through the fork alias (a replay of ANOTHER session's row).
    let awaiting_prompt = hook_name == "SessionStart"
        && !reused_fork_predecessor
        && match &existing {
            Some(r) => sent_done || r.awaiting_prompt(),
            None => source != "compact",
        };
    let turn_id = input.turn_id.non_empty();

    // A hook-stopped turn fires no Stop and leaves no "interrupted" line: the event that stopped it reports
    // the done itself, planned AND sealed as a Stop (traces keep the true event name). The flag is not
    // consumed, so sibling tool events of the same message take this path too.
    let base_input = alias_input.as_ref().unwrap_or(&input);
    let stop_input = interrupted.then(|| {
        with_field(base_input, |i| {
            i.hook_event_name = LenientStr(Some(Cow::Borrowed("Stop")));
        })
    });
    let event_input = stop_input.as_ref().unwrap_or(base_input);
    let Some(mut plan) = plan::plan_op(if interrupted { event_input } else { &input }, sent_done)
    else {
        return;
    };
    // A live approval hold outranks the mid-turn events: dropped whole (no record write, no POST), so
    // neither the LAN feed nor the worker's decision overlay loses the card. Never an interrupted event.
    if !interrupted
        && guards::yields_to_live_hold(&input)
        && guards::session_hold_is_live(&sessions_dir, session_id, clock.now())
        && !guards::held_call_ended(&sessions_dir, session_id, &input)
    {
        env.trace.write(
            clock.now(),
            &HoldYieldTrace {
                event: "hold-yield",
                session_id: session_id.as_str(),
                agent: agent.as_str(),
                hook_event_name: hook_name,
            },
        );
        return;
    }

    // The turn anchor (epoch SECONDS), re-stamped by whatever opens a turn.
    let turn_started_at = if opens_turn(&input, plan, existing.as_ref()) {
        Some(clock.now().to_seconds())
    } else {
        existing.as_ref().and_then(Record::turn_started_at)
    };

    // The Codex TUI may sit on its hookless Plan picker after the model turn completed (Stop only: an
    // interrupted turn never ends on a picker).
    let mut pending_plan_picker = false;
    let mut verification_pending = false;
    let mut attention_kind: Option<AttentionKind> = None;
    let mut proposed_plan: Option<String> = None;
    let mut picker_classifier: &str = if plan.op == Op::Done {
        "none"
    } else {
        plan.status.as_str()
    };
    if hook_name == "Stop" && plan.op == Op::Done && agent == Agent::Codex {
        let evidence = plan_picker::pid_evidence(env.hook_pid, transcript_path, &env.codex_home);
        picker_classifier = evidence.state.as_str();
        match evidence.state {
            PickerState::Pending => {
                plan = OpPlan {
                    op: Op::Update,
                    prio: Prio::High,
                    status: Status::NeedsAttention,
                };
                attention_kind = Some(AttentionKind::UserInput);
                pending_plan_picker = true;
                proposed_plan = evidence.plan;
            }
            PickerState::Incomplete => {
                // Never guess done and never sleep in a short-lived hook: keep working, and leave a durable
                // marker for the helper to settle after the flush.
                plan = OpPlan {
                    op: Op::Update,
                    prio: Prio::Normal,
                    status: Status::Working,
                };
                verification_pending = true;
            }
            _ => {}
        }
    }
    let dbg = (agent == Agent::Codex).then(|| {
        format_plan_picker_debug(&PlanPickerDebug {
            event: if hook_name.is_empty() {
                "event"
            } else {
                hook_name
            },
            classifier: picker_classifier,
            marker: if pending_plan_picker {
                DebugMarker::Pending
            } else if verification_pending {
                DebugMarker::Verification
            } else {
                DebugMarker::None
            },
            daemon: DaemonQuery::NotAsked,
            disposition: DaemonDisposition::NotApplicable,
            ttl: Some(if pending_plan_picker || verification_pending {
                "0m"
            } else {
                "-"
            }),
            by: DebugActor::Hook,
            version: None,
        })
    });
    // A permission Notification says nothing about WHAT is asked; keep the detail of the attention it
    // lands on (the computer-use app list, ~6-10 s earlier).
    let awaits_enter = plan::limit_reset(&input) == Some(LimitReset::AwaitsEnter);
    let kept_detail = if awaits_enter {
        Some(PRESS_ENTER_DETAIL.to_owned())
    } else {
        (hook_name == "Notification" && plan.status == Status::NeedsAttention)
            .then(|| attention_detail_of(existing.as_ref(), &config))
            .flatten()
    };
    // A failed Codex request fires no hook: the helper reads it in the rollout (`helper/nets/interrupt.rs`).
    let outcome = (matches!(agent, Agent::Claude | Agent::Codex) && plan.op == Op::Done)
        .then(|| plan::turn_outcome(event_input))
        .flatten();
    let approvals = if agent == Agent::Codex {
        turn_approvals(hook_name, turn_id, existing.as_ref(), |turn| {
            turn_reviewer(transcript_path, turn, session_id.as_str(), lazy.prefix())
        })
    } else {
        None
    };
    let extra = turn_keys(outcome, approvals);
    // "Press Enter" is not the turn going on yet: the record keeps that the turn failed, so whatever goes on
    // opens a new turn ([`opens_turn`]). It is no done, so nothing shows it.
    let record_outcome = outcome.or_else(|| {
        (awaits_enter && existing.as_ref().is_some_and(Record::turn_failed))
            .then_some(Outcome::Failed(Failure::Other))
    });
    // Never at or below the last ts this session sealed (a clock that stepped back).
    let envelope_ts =
        next_envelope_ts(existing.as_ref().and_then(Record::last_env_ts), clock.now());
    let event = HookEvent {
        input: event_input,
        agent,
        machine: &machine,
        title: title.as_deref(),
        now: envelope_ts,
        sent_done,
        started_at,
        turn_started_at,
        // The session's FIRST-SEEN folder: a mid-session `cd` must not move the row.
        pin: existing.as_ref().map(Record::folder_pin),
        model: model.as_deref(),
        plan_override: Some(plan),
        attention_override: attention_kind,
        proposed_plan: proposed_plan.as_deref(),
        dbg_override: dbg.as_deref(),
        detail_override: kept_detail.as_deref(),
        extra: Some(&extra),
    };
    let Ok(Some(sealed)) = seal_frame(&event, &config.e2e_key) else {
        return;
    };
    // The unabridged plan, only when the blob's copy had to be cut (compared with the REAL fitted value).
    let plan_full = full_text_for_record(
        proposed_plan.as_deref(),
        sealed.frame.blob.fitted_plan.as_deref(),
    );
    // The cut plan's remote twin, started strictly before the hand-over and joined at exit.
    *full_upload = start_full_text_upload(
        &env.paths,
        &config,
        clock,
        session_id.as_str(),
        FullTextKind::Plan,
        plan_full.as_deref(),
        None,
    );

    let creates_record = existing.is_none() && plan.op != Op::End;
    let retires_record = existing.is_some() && plan.op == Op::End;
    // Only a NEW origin carries the invoker's command line (a record keeps its first origin): read and
    // redact it only then, not on every tool event of a tracked session (a `KERN_PROCARGS2` query).
    let redacted_command = OnceCell::new();
    let new_origin = || {
        let command = redacted_command
            .get_or_init(|| lazy.hook_command().map(redact_command_line))
            .as_deref();
        session_origin(&input, env.hook_pid, command)
    };
    let origin = match existing.as_ref().and_then(Record::origin) {
        Some(o) => Origin::Existing(o),
        None => Origin::New(new_origin()),
    };
    // A replay alias must not steal liveness ownership from the real predecessor: keep its pid and
    // transcript, so the short-lived daemon exiting cannot make the helper reap a live row.
    let record_pid = if reused_fork_predecessor {
        existing
            .as_ref()
            .and_then(Record::pid)
            .unwrap_or(env.hook_pid)
    } else {
        env.hook_pid
    };
    let record_transcript = if reused_fork_predecessor {
        existing
            .as_ref()
            .and_then(Record::transcript)
            .unwrap_or(transcript_path)
    } else {
        transcript_path
    };
    let _ = track_session_at(
        &sessions_dir,
        session_id,
        &Track {
            pid: record_pid,
            machine: &machine,
            folder: &sealed.frame.folder,
            now: clock.now(),
            transcript: record_transcript,
            op: plan.op,
            prio: plan.prio,
            status: plan.status,
            blob: Some(&sealed.sealed),
            agent,
            plugin_version: PLUGIN_VERSION,
            session_started_at: started_at,
            turn_started_at,
            turn_id,
            title: title.as_deref(),
            pairing_id: Some(config.pairing_id.as_str()),
            model: model.as_deref(),
            pending_plan_picker,
            plan_picker_verification_pending: verification_pending,
            dbg: dbg.as_deref(),
            origin: Some(origin),
            // READ BACK OFF THE ENVELOPE: a Codex `request_user_input` derives it in the composer, and the
            // LAN feed rebuilds its frames from this record.
            attention_kind: sealed.frame.attention_kind,
            plan_full: plan_full.as_deref(),
            awaiting_prompt,
            // Written with the record, BEFORE the frame leaves, so the next hook's stamp sees it.
            last_env_ts: Some(envelope_ts),
            outcome: record_outcome,
            approvals,
        },
    );
    let cleared_picker_marker = !pending_plan_picker
        && !verification_pending
        && existing.as_ref().is_some_and(|r| {
            r.pending_plan_picker()
                || r.plan_picker_verification_pending()
                || r.plan_picker_settled()
        });
    if agent == Agent::Codex
        && (hook_name == "Stop"
            || pending_plan_picker
            || verification_pending
            || cleared_picker_marker)
    {
        let marker = if pending_plan_picker {
            "set-pending"
        } else if verification_pending {
            "set-verification"
        } else if cleared_picker_marker {
            "cleared"
        } else {
            "none"
        };
        trace_plan_picker(
            env,
            session_id.as_str(),
            "hook",
            picker_classifier,
            marker,
            (plan.op == Op::Done).then_some("hook"),
        );
    }
    if creates_record {
        env.trace.write(
            clock.now(),
            &CreateTrace {
                event: "create",
                session_id: session_id.as_str(),
                agent: agent.as_str(),
                hook_event_name: hook_name,
                source: source_field,
                origin: new_origin(),
            },
        );
    } else if retires_record {
        env.trace.write(
            clock.now(),
            &RetireTrace {
                event: "retire",
                session_id: session_id.as_str(),
                agent: agent.as_str(),
                hook_event_name: Some(hook_name),
                source: source_field,
                reason: "hook op:end",
                delivered: None,
                queued: None,
            },
        );
    }

    // The hand-over: the outbox when a live helper that can drain it is confirmed, else a direct upload.
    // Codex, direct path only: end a provisional row for this TUI first (the helper's sweep covers the
    // outbox path within ~5 s).
    let _ = deliver::send_hook_frame(
        &send_env(env),
        &config,
        &sealed.envelope(),
        &SendMeta {
            agent: agent.as_str(),
            event: hook_name,
            helper: Some(lazy.helper()),
            queue_behind_session: false,
            stderr: true,
        },
        || {
            if agent == Agent::Codex {
                reconcile_provisional(env, &config);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Does the event open a turn over this record?
    fn opens(event: &str, record: &str) -> bool {
        let mut scratch = None;
        let input = HookInput::parse(event, &mut scratch).unwrap();
        let record = Record::parse(record).unwrap();
        let plan = plan::plan_op(&input, record.sent_done()).unwrap();
        opens_turn(&input, plan, Some(&record))
    }

    const BUSY: &str = r#"{"op":"update","lastEvent":"working"}"#;
    const LIMITED: &str = r#"{"op":"done","sentDone":true,"outcome":"failed","stopCode":"limit"}"#;
    const SIGNED_OUT: &str =
        r#"{"op":"done","sentDone":true,"outcome":"failed","stopCode":"signIn"}"#;
    const AWAITS_ENTER: &str = r#"{"op":"update","lastEvent":"needsAttention","outcome":"failed"}"#;
    const TOOL: &str = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#;
    const STOP: &str = r#"{"hook_event_name":"Stop"}"#;

    #[test]
    fn a_limit_claude_resumed_from_opens_a_new_turn() {
        let fired =
            r#"{"hook_event_name":"Notification","notification_type":"quota_auto_resume_fired"}"#;
        for record in [LIMITED, BUSY] {
            assert!(opens(fired, record), "{record}");
        }
    }

    #[test]
    fn a_limit_that_waits_for_enter_opens_a_new_turn_and_so_does_the_enter() {
        let stale =
            r#"{"hook_event_name":"Notification","notification_type":"quota_auto_resume_stale"}"#;
        for record in [LIMITED, BUSY] {
            assert!(opens(stale, record), "{record}");
        }
        assert!(opens(TOOL, AWAITS_ENTER), "the clock starts at the Enter");
        assert!(
            !opens(STOP, AWAITS_ENTER),
            "an answer with no tool call keeps the anchor the waiting row got"
        );
    }

    #[test]
    fn a_failed_turn_that_goes_on_without_a_prompt_opens_a_new_turn() {
        for record in [SIGNED_OUT, LIMITED, r#"{"op":"done","outcome":"failed"}"#] {
            for event in [
                TOOL,
                STOP,
                r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
                r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash"}"#,
            ] {
                assert!(opens(event, record), "{event} {record}");
            }
            // The same turn ending again.
            for event in ["StopFailure", "Interrupt"] {
                let event = format!(r#"{{"hook_event_name":"{event}"}}"#);
                assert!(!opens(&event, record), "{event} {record}");
            }
        }
    }

    /// The rollout is searched once per Codex turn, also when it does not say, and never at the prompt.
    #[test]
    fn a_codex_turn_is_asked_once_who_reviews_it() {
        let ask = |event: &str, turn: Option<&str>, record: Option<&str>, says| {
            let record = record.and_then(Record::parse);
            let mut reads = 0;
            let got = turn_approvals(event, turn, record.as_ref(), |_| {
                reads += 1;
                says
            });
            (got, reads)
        };
        let (auto, unknown) = (Some(Approvals::Auto), Some(Approvals::Unknown));
        assert_eq!(ask("UserPromptSubmit", Some("t1"), None, auto), (None, 0));
        assert_eq!(ask("PreToolUse", Some("t1"), None, auto), (auto, 1));
        assert_eq!(ask("PreToolUse", Some("t1"), None, None), (unknown, 1));
        assert_eq!(ask("PreToolUse", None, None, auto), (None, 0));
        let asked = Some(r#"{"turnId":"t1","approvals":"unknown"}"#);
        assert_eq!(ask("PostToolUse", Some("t1"), asked, auto), (unknown, 0));
        assert_eq!(ask("PostToolUse", Some("t2"), asked, auto), (auto, 1));
    }

    #[test]
    fn a_running_or_finished_turn_keeps_its_anchor() {
        let done = r#"{"op":"done","sentDone":true}"#;
        let interrupted = r#"{"op":"done","sentDone":true,"outcome":"interrupted"}"#;
        for record in [BUSY, done] {
            for event in [TOOL, STOP] {
                assert!(!opens(event, record), "{event} {record}");
            }
        }
        // After an Esc: a tool that starts is new work, one that ends was already running.
        assert!(opens(TOOL, interrupted));
        assert!(!opens(
            r#"{"hook_event_name":"PostToolUse","tool_name":"Bash"}"#,
            interrupted
        ));
        assert!(opens(r#"{"hook_event_name":"UserPromptSubmit"}"#, BUSY));
        assert!(!opens(
            r#"{"hook_event_name":"SessionStart","source":"compact"}"#,
            BUSY
        ));
    }

    #[test]
    fn start_times() {
        let head = "{\"type\":\"mode\"}\n{\"x\":\"\\\"timestamp\\\"\"}\n{\"timestamp\":\"2026-07-07T16:14:10.165Z\",\"type\":\"user\"}";
        assert_eq!(
            transcript_start_ms(head),
            Some(UnixMillis(1_783_440_850_165))
        );
        assert_eq!(
            transcript_start_ms("{\"timestamp\":5}\n{\"timestamp\":\"bad\"}"),
            None
        );
    }

    /// `ledger-hook-transcript-head`: TS `transcriptStartMs(prefix)`, epoch ms or null.
    #[test]
    fn ledger_hook_transcript_head_vectors() {
        for r in crate::crypto::vectors::rows("ledger-hook-transcript-head.json") {
            let got = transcript_start_ms(crate::crypto::vectors::str_at(&r, "/input/prefix"))
                .map_or(serde_json::Value::Null, |t| t.0.into());
            assert_eq!(
                got,
                r["expected"]["startedAt"],
                "{}",
                crate::crypto::vectors::str_at(&r, "/name")
            );
        }
    }
}
