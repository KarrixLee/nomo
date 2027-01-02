//! `nomo opencode-bridge`: the engine half of the OpenCode plugin, a long-lived child of the plugin that
//! lives inside OpenCode (plan 3.9). Replaces the engine code TypeScript inlined into `dist/opencode.js`
//! (`core/hook`, `core/shared`, `core/permission`, `core/antigravity-inbox`) and its twin
//! `src/entries/opencode-bridge.ts`.
//!
//! ONE PER OPENCODE SERVER. The plugin starts it through `scripts/run.sh` and speaks JSON lines over its
//! stdin/stdout ([`proto`] holds the protocol). It answers in order, but serves concurrently: a `send` that
//! waits on the relay never holds up a `hold`, and every hold runs the shared approval hold
//! ([`crate::hold::run::run_hold`]) on its own thread.
//!
//! FAIL-OPEN: nothing here reaches OpenCode as an error. A request it cannot serve gets its negative
//! answer; a broken line is dropped. Stdin EOF (the plugin or OpenCode went away) ends the process once
//! the in-flight sends and resolves are done, abandoning running holds without a word to the phone
//! (their markers are pruned by the helper once this pid is gone). Its argv never contains `cc-watchdog`,
//! so no hook ever takes it for the helper.

mod proto;
mod remote;
mod send;

pub use proto::{LINE_MAX, Parsed, Request, overlong_id, parse};

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use indexmap::IndexMap;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::agents::Agent;
use crate::base::clock::UnixMillis;
use crate::base::config::{Config, load_config};
use crate::base::paths::{StatePaths, process_env};
use crate::base::seams::Seams;
use crate::base::trace::TraceFile;
use crate::base::version::{PLUGIN_VERSION, PluginVersion};
use crate::hold::run::{HoldCall, HoldEnv, Stdin, run_hold};
use crate::session::ConversationId;
use crate::session::folder::FolderIdentity;
use crate::wire::relay::{self, Auth, RelayClient};

use proto::{
    BadRequest, Event, Hello, HelloAnswer, Hold, HoldAnswer, OkAnswer, PROTOCOLS, ProtoRefused,
    RequestId, RequestNo,
};

/// Folder identities resolved, one per plugin instance's directory.
const FOLDERS_MAX: usize = 64;
/// Holds running at once; past this a hold answers fail-open at once (each is a thread).
const HOLDS_MAX: usize = 64;
/// Stdin lines and finished work waiting for the loop.
const QUEUE_DEPTH: usize = 64;
/// After stdin EOF, in-flight sends and resolves get this long to finish (their own budgets are 2-5 s).
const DRAIN_MAX: Duration = Duration::from_secs(10);
/// A confirmed helper is taken on trust this long (`WATCHDOG_TRUST_MS`), before `NOMO_TIME_SCALE`.
const HELPER_TRUST_MS: f64 = 60_000.0;
/// The 2.x idle guard's period (`WATCHDOG_GUARD_MS`), before `NOMO_TIME_SCALE`.
const HELPER_GUARD_MS: f64 = 15_000.0;
/// On SIGTERM/SIGINT/SIGHUP, the running holds' cards are withdrawn within this, then the bridge exits
/// (the hold's own withdraw budget, NOM-234).
const SIGNAL_WITHDRAW_CAP: Duration = Duration::from_secs(3);
/// The phone's reply/interrupt watch period (the TypeScript plugin's 1 s pump).
const REMOTE_TICK: Duration = Duration::from_secs(1);

/// Run the bridge until stdin ends. Always 0.
pub fn main() -> i32 {
    let paths = StatePaths::from_env(&process_env);
    let seams = Seams::from_env(&process_env);
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 0;
    };
    runtime.block_on(Bridge::new(paths, seams).run());
    // Never wait for anything left: running holds die with the process (fail-open, OpenCode's own
    // prompt stays), and so does a full-text upload the drain deadline cut short.
    runtime.shutdown_background();
    0
}

/// What the plugin told us in `hello`, with the pairing it found.
#[derive(Debug)]
struct Session {
    /// Shared with the tasks that upload: ownership genuinely splits across tasks.
    config: Arc<Config>,
    machine: String,
    hello: Hello,
}

/// Work that finished off the loop, back for its answer and bookkeeping.
#[derive(Debug)]
enum Done {
    /// A finished async request: its answer line, ready to write.
    Answer(String),
    Hold {
        id: RequestNo,
        request_id: RequestId,
        line: Option<String>,
        granted: bool,
        delegated: bool,
    },
}

/// Everything the bridge owns. One task owns it; the hold threads and upload tasks talk back over `done`.
struct Bridge {
    paths: StatePaths,
    seams: Seams,
    /// `permission-trace.log` (emptied past 256 KiB, as `ocTrace` does once per process).
    trace: TraceFile,
    session: Option<Session>,
    folders: IndexMap<String, FolderIdentity>,
    /// requestId → its cancel flag. Shared with the hold's thread, which polls it each round.
    holds: HashMap<RequestId, Arc<AtomicBool>>,
    trusted_until: UnixMillis,
    helper_ok: Option<bool>,
    /// Helpers this process started: waited on so none stays a zombie under a long-lived bridge.
    children: Vec<std::process::Child>,
    client: Option<RelayClient>,
    inflight: usize,
    /// Leave at once (a hello in a protocol this bridge does not speak).
    quit: bool,
    done_tx: mpsc::Sender<Done>,
    done_rx: mpsc::Receiver<Done>,
}

impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("paired", &self.session.is_some())
            .field("holds", &self.holds.len())
            .finish_non_exhaustive()
    }
}

impl Bridge {
    fn new(paths: StatePaths, seams: Seams) -> Self {
        let (done_tx, done_rx) = mpsc::channel(QUEUE_DEPTH);
        Self {
            trace: TraceFile::new(paths.permission_trace()),
            paths,
            seams,
            session: None,
            folders: IndexMap::new(),
            holds: HashMap::new(),
            trusted_until: UnixMillis(0),
            helper_ok: None,
            children: Vec::new(),
            client: None,
            inflight: 0,
            quit: false,
            done_tx,
            done_rx,
        }
    }

    async fn run(mut self) {
        // FOR THE WHOLE LIFETIME, before any hold runs: once a hold has installed tokio's handlers the
        // default actions are gone, and OpenCode, a shutdown or a user's kill must still end the bridge.
        let mut signals = install_signals();
        let mut lines = spawn_stdin_reader();
        let mut remote: Option<tokio::time::Interval> = None;
        let mut guard: Option<tokio::time::Interval> = None;
        let mut closing_since: Option<tokio::time::Instant> = None;
        loop {
            if self.quit || closing_since.is_some() && self.inflight == 0 {
                return;
            }
            let drain_deadline = closing_since.map(|t| t + DRAIN_MAX);
            tokio::select! {
                line = lines.recv(), if closing_since.is_none() => match line {
                    Some(Input::Line(line)) => {
                        let v2_before = self.v2();
                        self.dispatch(&line);
                        if !v2_before && self.v2() {
                            remote = Some(every(REMOTE_TICK));
                            guard = Some(every(Duration::from_secs_f64(
                                scaled_ms(HELPER_GUARD_MS, self.seams.time_scale) / 1000.0,
                            )));
                        }
                    }
                    // Its caller must not wait forever for a request this bridge never read (NOM-259).
                    Some(Input::TooLong(Some(id))) => write_line(&BadRequest {
                        id,
                        error: "bad-request",
                    }),
                    Some(Input::TooLong(None)) => {}
                    None => closing_since = Some(tokio::time::Instant::now()),
                },
                Some(done) = self.done_rx.recv() => self.finish(done),
                name = next_signal(&mut signals) => {
                    self.withdraw_holds(name).await;
                    return;
                }
                () = tick(remote.as_mut()) => self.remote_tick(),
                () = tick(guard.as_mut()) => self.guard_tick(),
                () = sleep_until(drain_deadline) => return,
            }
        }
    }

    fn v2(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.hello.controls.is_some())
    }

    fn dispatch(&mut self, line: &str) {
        match parse(line) {
            Parsed::Request(request) => self.serve(request),
            Parsed::Bad(Some(id)) => write_line(&BadRequest {
                id,
                error: "bad-request",
            }),
            Parsed::Bad(None) => {}
        }
    }

    fn serve(&mut self, request: Request) {
        match request {
            Request::Hello(id, hello) => self.hello(id, hello),
            Request::Send(id, request) => self.send(id, *request),
            Request::Hold(id, hold) => self.hold(id, *hold),
            Request::Cancel(request_id) => {
                if let Some(flag) = self.holds.get(&request_id) {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            Request::Resolve(id, request_id) => self.resolve(id, &request_id),
            Request::Receipt {
                id,
                session,
                mid,
                state,
            } => {
                let ok = ConversationId::parse(session.as_str()).is_some_and(|conv| {
                    crate::session::marker::write_receipt(
                        &self.paths.sessions_dir(),
                        &conv,
                        &mid,
                        state,
                    )
                    .is_ok()
                });
                write_line(&OkAnswer { id, ok });
            }
            Request::Take(id, session) => self.take(id, &session),
            Request::Trace(event) => self.trace_line(&event),
        }
    }

    /// `{ts, pid, ...event, agent:"opencode"}` into `permission-trace.log`.
    fn trace_line<E: Serialize + ?Sized>(&self, event: &E) {
        self.trace
            .write_tagged(self.seams.clock.now(), event, Some("opencode"));
    }

    fn hello(&mut self, id: RequestNo, hello: Hello) {
        if !PROTOCOLS.contains(&hello.proto) {
            self.trace_line(&ProtoTrace {
                event: "oc-proto",
                plugin: hello.proto,
                supported: PROTOCOLS,
            });
            write_line(&ProtoRefused {
                id,
                error: "proto",
                supported: PROTOCOLS,
            });
            self.quit = true;
            return;
        }
        let proto = hello.proto;
        let Some(config) = load_config(&self.paths) else {
            write_line(&HelloAnswer {
                id,
                proto,
                paired: false,
                machine: None,
                version: PLUGIN_VERSION,
            });
            return;
        };
        let machine = crate::hook::machine(&self.seams, config.machine_name.as_deref());
        write_line(&HelloAnswer {
            id,
            proto,
            paired: true,
            machine: Some(&machine),
            version: PLUGIN_VERSION,
        });
        self.session = Some(Session {
            config: Arc::new(config),
            machine,
            hello,
        });
    }

    fn relay_client(&mut self) -> Option<RelayClient> {
        if self.client.is_none() {
            self.client = RelayClient::new().ok();
        }
        self.client.clone()
    }

    /// Run one async job that answers later (counted in-flight until it does).
    fn spawn_answer(&mut self, job: impl Future<Output = String> + Send + 'static) {
        self.inflight += 1;
        let done = self.done_tx.clone();
        tokio::spawn(async move {
            let answer = job.await;
            let _ = done.send(Done::Answer(answer)).await;
        });
    }

    fn finish(&mut self, done: Done) {
        match done {
            Done::Answer(line) => {
                self.inflight = self.inflight.saturating_sub(1);
                write_raw(&line);
            }
            Done::Hold {
                id,
                request_id,
                line,
                granted,
                delegated,
            } => {
                self.holds.remove(&request_id);
                write_line(&HoldAnswer {
                    id,
                    line: line.as_deref(),
                    granted,
                    delegated,
                });
            }
        }
    }

    // ---- hold --------------------------------------------------------------------------------------

    fn hold(&mut self, id: RequestNo, hold: Hold) {
        let refuse = |id| {
            write_line(&HoldAnswer {
                id,
                line: None,
                granted: false,
                delegated: false,
            });
        };
        if self.session.is_none()
            || self.holds.contains_key(&hold.request_id)
            || self.holds.len() >= HOLDS_MAX
        {
            refuse(id);
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let card_extra = hold
            .card_extra
            .as_ref()
            .and_then(|c| match serde_json::to_value(c) {
                Ok(serde_json::Value::Object(obj)) if !obj.is_empty() => Some(obj),
                _ => None,
            });
        let job = HoldJob {
            id,
            request_id: hold.request_id,
            input: hold.input,
            detail: hold.detail,
            grant: hold.grant,
            card_extra,
            cancelled: Arc::clone(&cancelled),
            paths: self.paths.clone(),
            seams: self.seams.clone(),
            done: self.done_tx.clone(),
        };
        let request_id = job.request_id.clone();
        let spawned = std::thread::Builder::new()
            .name("opencode-hold".into())
            .spawn(move || job.run());
        if spawned.is_ok() {
            self.holds.insert(request_id, cancelled);
        } else {
            refuse(id);
        }
    }

    /// A signal: every running hold ends fail-open (no answer is written, so no reply is ever posted and
    /// OpenCode's own prompt stays) and its card is withdrawn (`/v1/cc/decision/resolve`), all at once and
    /// within [`SIGNAL_WITHDRAW_CAP`], exactly as a signalled hook hold does (NOM-234). Then the bridge exits.
    async fn withdraw_holds(&mut self, signal: &'static str) {
        self.trace_line(&SignalTrace {
            event: "signal",
            signal,
        });
        for cancelled in self.holds.values() {
            cancelled.store(true, Ordering::SeqCst);
        }
        let client = self.relay_client();
        let (Some(session), Some(client)) = (self.session.as_ref(), client) else {
            return;
        };
        let config = &session.config;
        let withdrawals: Vec<_> = self
            .holds
            .keys()
            .filter_map(|request_id| {
                let body = serde_json::to_string(&ResolveBody {
                    request_id: request_id.as_str(),
                })
                .ok()?;
                let request = relay::decision_resolve_request(
                    &config.url,
                    Auth {
                        pairing_id: &config.pairing_id,
                        pc_secret: &config.pc_secret,
                    },
                    &PluginVersion::current(),
                    body,
                    SIGNAL_WITHDRAW_CAP,
                );
                let client = client.clone();
                Some(tokio::spawn(async move { client.send(&request).await }))
            })
            .collect();
        let _ = tokio::time::timeout(SIGNAL_WITHDRAW_CAP, async {
            for withdrawal in withdrawals {
                let _ = withdrawal.await;
            }
        })
        .await;
    }

    // ---- resolve -----------------------------------------------------------------------------------

    /// `POST /v1/cc/decision/resolve`: retire a card OpenCode resolved without us. Best-effort: the
    /// worker's liveness sweep expires the card if this misses.
    fn resolve(&mut self, id: RequestNo, request_id: &RequestId) {
        let client = self.relay_client();
        let (Some(session), Some(client)) = (self.session.as_ref(), client) else {
            write_line(&OkAnswer { id, ok: false });
            return;
        };
        let Ok(body) = serde_json::to_string(&ResolveBody {
            request_id: request_id.as_str(),
        }) else {
            write_line(&OkAnswer { id, ok: false });
            return;
        };
        let config = &session.config;
        let request = relay::decision_resolve_request(
            &config.url,
            Auth {
                pairing_id: &config.pairing_id,
                pc_secret: &config.pc_secret,
            },
            &PluginVersion::current(),
            body,
            relay::HOOK_POST_TIMEOUT,
        );
        self.spawn_answer(async move {
            let ok = client
                .send(&request)
                .await
                .is_ok_and(|r| (200..300).contains(&r.status));
            answer_text(&OkAnswer { id, ok })
        });
    }

    // ---- the helper --------------------------------------------------------------------------------

    /// The resident twin of a hook's `ensure_helper`, trusted for a minute once confirmed. SPAWNS a
    /// detached `nomo cc-watchdog` when needed (reaped by [`Self::reap_children`]).
    fn ensure_helper_trusted(&mut self, now: UnixMillis) {
        if now.0 < self.trusted_until.0 {
            return;
        }
        let confirmed = self.check_helper();
        self.trusted_until = if confirmed {
            UnixMillis(now.0.saturating_add(self.trust_ms()))
        } else {
            UnixMillis(0)
        };
    }

    /// One FULL helper check (logged for `NOMO_TEST_WATCHDOG_CHECK_LOG`): whether a suitable helper was
    /// already running.
    fn check_helper(&mut self) -> bool {
        if let Some(log) = &self.seams.watchdog_check_log {
            let _ = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(log)
                .and_then(|mut f| f.write_all(b"check\n"));
        }
        self.reap_children();
        let mut started = Vec::new();
        let status = crate::helper::ownership::ensure_helper_with(
            &self.paths.watchdog_pid(),
            self.seams.skip_helper,
            false,
            &mut || {
                if let Ok(child) = crate::helper::ownership::spawn_helper_child() {
                    started.push(child);
                }
            },
        );
        self.children.extend(started);
        status.confirmed
    }

    fn trust_ms(&self) -> i64 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "at most 60 000 ms scaled down by a factor in (0, 1]"
        )]
        let ms = scaled_ms(HELPER_TRUST_MS, self.seams.time_scale) as i64;
        ms
    }

    /// Wait on the helpers that exited (a long-lived parent must, or each stays a zombie).
    fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    /// The 2.x idle guard (NOM-213): an idle session posts no frames, so a helper started meanwhile by an
    /// OLDER plugin — which drops OpenCode-only phone commands — would own the command queue. The cheap
    /// test first (a pidfile read and a liveness probe); only when it fails, the full check, whose
    /// highest-version-wins rule evicts the older helper.
    fn guard_tick(&mut self) {
        self.reap_children();
        let mut ok = remote::helper_serves_us(&self.paths);
        if !ok {
            ok = self.check_helper();
            let now = self.seams.clock.now();
            self.trusted_until = if ok {
                UnixMillis(now.0.saturating_add(self.trust_ms()))
            } else {
                UnixMillis(0)
            };
        }
        if self.helper_ok != Some(ok) {
            self.helper_ok = Some(ok);
            write_line(&Event::Helper { ok });
        }
    }

    // ---- the phone's replies and interrupts ---------------------------------------------------------

    fn remote_tick(&self) {
        if let Some(session) = self.session.as_ref() {
            remote::announce(&self.paths.sessions_dir(), session.hello.pid);
        }
    }

    fn take(&self, id: RequestNo, session: &crate::session::SessionId) {
        let hello = self.session.as_ref().map(|s| &s.hello);
        let controls = hello.and_then(|h| h.controls).unwrap_or_default();
        remote::take(self, id, session, hello.map(|h| h.pid), controls);
    }
}

/// The pinned folder identity of a plugin instance's directory, resolved once (git dir walk included) and
/// kept for every later frame. The oldest directory is forgotten past [`FOLDERS_MAX`].
fn folder_of<'f>(
    folders: &'f mut IndexMap<String, FolderIdentity>,
    dir: Option<&str>,
) -> &'f FolderIdentity {
    let key = dir.unwrap_or("");
    if !folders.contains_key(key) && folders.len() >= FOLDERS_MAX {
        folders.shift_remove_index(0);
    }
    folders
        .entry(key.to_owned())
        .or_insert_with(|| crate::session::folder::folder_identity(dir, None))
}

#[derive(Serialize)]
struct SignalTrace {
    event: &'static str,
    signal: &'static str,
}

#[derive(Serialize)]
struct ProtoTrace {
    event: &'static str,
    plugin: u32,
    supported: &'static [u32],
}

#[derive(Serialize)]
struct ResolveBody<'a> {
    #[serde(rename = "requestId")]
    request_id: &'a str,
}

/// One hold, moved onto its own thread.
struct HoldJob {
    id: RequestNo,
    request_id: RequestId,
    input: String,
    detail: Option<String>,
    grant: Option<String>,
    card_extra: Option<crate::base::json::JsonObject>,
    cancelled: Arc<AtomicBool>,
    paths: StatePaths,
    seams: Seams,
    done: mpsc::Sender<Done>,
}

impl HoldJob {
    fn run(self) {
        let mut line = None;
        let mut granted = false;
        let mut delegated = false;
        let cancelled = &self.cancelled;
        let env = HoldEnv {
            paths: self.paths,
            seams: self.seams,
            env: &process_env,
        };
        run_hold(
            &mut HoldCall {
                agent: Agent::OpenCode,
                stdin: Stdin::Given(self.input),
                // Paused approvals or a free pairing: the plugin paints the plain attention row itself.
                delegate: &mut || delegated = true,
                emit: &mut |l| line = Some(l),
                deadline_at: None,
                abandoned: Some(&mut || cancelled.load(Ordering::SeqCst)),
                stop: None,
                grant: self.grant,
                detail: self.detail,
                card_extra: self.card_extra,
                exact: None,
                // Every hold of this server shares this process: the decision id tells their markers apart.
                hold_id: Some(self.request_id.as_str().to_owned()),
                request_id: Some(self.request_id.as_str().to_owned()),
                on_granted: Some(&mut || granted = true),
            },
            &env,
        );
        let _ = self.done.blocking_send(Done::Hold {
            id: self.id,
            request_id: self.request_id,
            line,
            granted,
            delegated,
        });
    }
}

// ---- stdin and stdout ---------------------------------------------------------------------------------

/// One stdin line, as the reader thread hands it to the loop.
#[derive(Debug)]
enum Input {
    Line(String),
    /// Longer than [`LINE_MAX`]: drained, never parsed; the id its first bytes carried, if any.
    TooLong(Option<RequestNo>),
}

/// Read stdin lines on a thread of their own (a blocking read must not hold the loop); `None` from the
/// channel is EOF. A line longer than [`LINE_MAX`] is drained, never buffered whole.
fn spawn_stdin_reader() -> mpsc::Receiver<Input> {
    let (tx, rx) = mpsc::channel(QUEUE_DEPTH);
    let _ = std::thread::Builder::new()
        .name("opencode-stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut line = Vec::new();
            loop {
                let input = match read_capped_line(&mut stdin, &mut line, LINE_MAX) {
                    Ok(LineRead::Eof) | Err(_) => return,
                    Ok(LineRead::TooLong) => Input::TooLong(proto::overlong_id(&line)),
                    Ok(LineRead::Line) => Input::Line(String::from_utf8_lossy(&line).into_owned()),
                };
                if tx.blocking_send(input).is_err() {
                    return;
                }
            }
        });
    rx
}

/// What [`read_capped_line`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum LineRead {
    Line,
    TooLong,
    Eof,
}

/// Read one `\n`-terminated line into `out` (without the newline), keeping at most `cap` bytes: a longer
/// line is consumed to its newline and reported [`LineRead::TooLong`], with its first `cap` bytes in
/// `out` (where its `id` is). A last line without a newline still counts.
///
/// # Errors
///
/// The reader's I/O error.
pub fn read_capped_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<LineRead> {
    out.clear();
    let mut too_long = false;
    let mut any = false;
    loop {
        let buf = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(match (any, too_long) {
                (false, _) => LineRead::Eof,
                (true, true) => LineRead::TooLong,
                (true, false) => LineRead::Line,
            });
        }
        any = true;
        let (chunk, used, end) = match buf.iter().position(|b| *b == b'\n') {
            Some(at) => (buf.get(..at).unwrap_or_default(), at + 1, true),
            None => (buf, buf.len(), false),
        };
        if !too_long {
            let room = cap - out.len();
            if chunk.len() > room {
                too_long = true;
                out.extend_from_slice(chunk.get(..room).unwrap_or_default());
            } else {
                out.extend_from_slice(chunk);
            }
        }
        reader.consume(used);
        if end {
            return Ok(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            });
        }
    }
}

/// One answer or event as a JSON line. A failed write means the plugin went away; stdin EOF follows.
fn write_line<T: Serialize>(message: &T) {
    write_raw(&answer_text(message));
}

/// [`write_line`], saying whether the line was written (false: the plugin is gone).
fn wrote_line<T: Serialize>(message: &T) -> bool {
    write_raw(&answer_text(message))
}

fn answer_text<T: Serialize>(message: &T) -> String {
    serde_json::to_string(message).unwrap_or_default()
}

fn write_raw(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    let mut out = std::io::stdout().lock();
    out.write_all(line.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush())
        .is_ok()
}

// ---- signals --------------------------------------------------------------------------------------------

#[cfg(unix)]
type SignalStreams = Vec<(tokio::signal::unix::Signal, &'static str)>;

/// Windows: no console-signal handling yet (NOM-328); the bridge still ends when its stdin does.
#[cfg(windows)]
#[derive(Debug)]
struct SignalStreams;

#[cfg(windows)]
fn install_signals() -> SignalStreams {
    SignalStreams
}

/// Windows: never resolves, as on Unix when no handler could be installed.
#[cfg(windows)]
async fn next_signal(_streams: &mut SignalStreams) -> &'static str {
    std::future::pending().await
}

/// SIGTERM, SIGINT and SIGHUP, caught for the bridge's whole life. One that cannot be installed is left
/// to its default action (which ends the process, the outcome wanted anyway).
#[cfg(unix)]
fn install_signals() -> SignalStreams {
    use tokio::signal::unix::{SignalKind, signal};
    [
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::interrupt(), "SIGINT"),
        (SignalKind::hangup(), "SIGHUP"),
    ]
    .into_iter()
    .filter_map(|(kind, name)| signal(kind).ok().map(|s| (s, name)))
    .collect()
}

/// The next signal's name. Never resolves when none could be installed.
#[cfg(unix)]
async fn next_signal(streams: &mut SignalStreams) -> &'static str {
    std::future::poll_fn(|cx| {
        for (stream, name) in streams.iter_mut() {
            if let std::task::Poll::Ready(Some(())) = stream.poll_recv(cx) {
                return std::task::Poll::Ready(*name);
            }
        }
        std::task::Poll::Pending
    })
    .await
}

// ---- timers ---------------------------------------------------------------------------------------------

/// `scaled(ms, NOMO_TIME_SCALE)`: at least 1 ms.
fn scaled_ms(ms: f64, scale: f64) -> f64 {
    if (scale - 1.0).abs() < f64::EPSILON {
        ms
    } else {
        (ms * scale).round().max(1.0)
    }
}

/// A period whose first tick is one period away (like `setInterval`), never bunching missed ticks.
fn every(period: Duration) -> tokio::time::Interval {
    let mut i = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    i.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    i
}

async fn tick(interval: Option<&mut tokio::time::Interval>) {
    match interval {
        Some(i) => {
            i.tick().await;
        }
        None => std::future::pending().await,
    }
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8], cap: usize) -> Vec<(LineRead, String)> {
        let mut reader = std::io::BufReader::with_capacity(4, input);
        let mut out = Vec::new();
        let mut got = Vec::new();
        loop {
            let r = read_capped_line(&mut reader, &mut out, cap).unwrap();
            if r == LineRead::Eof {
                return got;
            }
            got.push((r, String::from_utf8_lossy(&out).into_owned()));
        }
    }

    #[test]
    fn lines_are_split_and_a_long_one_is_drained_keeping_only_its_head() {
        assert_eq!(
            lines(b"ab\n\nlonger-than-cap\nok\ntail\n0123456789", 8),
            vec![
                (LineRead::Line, "ab".into()),
                (LineRead::Line, String::new()),
                (LineRead::TooLong, "longer-t".into()),
                (LineRead::Line, "ok".into()),
                (LineRead::Line, "tail".into()),
                (LineRead::TooLong, "01234567".into()),
            ]
        );
        assert_eq!(
            lines(b"exactly8\n", 8),
            vec![(LineRead::Line, "exactly8".into())]
        );
        assert_eq!(lines(b"", 8), Vec::new());
    }

    #[test]
    fn folders_stay_bounded() {
        let dir = tempfile_dir();
        let mut bridge = Bridge::new(StatePaths::at(&dir), Seams::from_env(&|_: &str| None));
        for i in 0..(FOLDERS_MAX + 5) {
            let d = format!("/nonexistent/{i}");
            assert_eq!(
                folder_of(&mut bridge.folders, Some(&d)).label,
                i.to_string()
            );
        }
        assert_eq!(bridge.folders.len(), FOLDERS_MAX);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scaled_waits_shorten_only() {
        assert!((scaled_ms(15_000.0, 1.0) - 15_000.0).abs() < f64::EPSILON);
        assert!((scaled_ms(15_000.0, 0.1) - 1_500.0).abs() < f64::EPSILON);
        assert!((scaled_ms(10.0, 0.000_01) - 1.0).abs() < f64::EPSILON);
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "oc-bridge-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }
}
