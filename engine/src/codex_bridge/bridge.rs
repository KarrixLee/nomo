//! The lifecycle between the shared Codex app-server process and Nomo's blind relay
//! (`codex-remote-input-bridge.ts`, HD-86..92). One bridge per pairing.
//!
//! It is silent and fail-open: without a shared Codex app-server daemon, hooks and status mirroring carry
//! on unchanged and no actionable phone picker is emitted. It subscribes ONLY threads loaded in the daemon
//! (`thread/loaded/list` + `thread/resume`), never the historical `thread/list` (that would wake old
//! sessions and create false phone rows), starts one relay per app-server prompt, and retires the phone
//! card of every prompt someone else resolved.
//!
//! NO CROSS-PROCESS ARBITRATION LIVES HERE ANY MORE (removed 2026-08-04): a `PreToolUse` hook can substitute
//! a tool INPUT, never a tool RESULT, so this bridge is the SOLE producer of a Codex question card.
//!
//! Runtime model: one task owns the state ([`spawn_bridge`]); the supervisor holds a cloneable
//! [`BridgeHandle`]. Every call is a command with a reply, so the supervisor can detach it behind a
//! deadline; the task itself never waits on network IO (each RPC runs in a small task that reports back).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::base::version::PluginVersion;

use super::client::{
    ClientEvent, ClientHandle, ClientOptions, LoadedThreads, Resolution, State, ThreadStatus,
    TransportFactory, TurnInterruptResult, UserInputRequest, spawn_client,
};
use super::remote_input::{AppServer, RelayDeps, RelayHandle, start_codex_remote_input};
use super::transport::open_codex_proxy;

/// `thread/loaded/list` page size.
const LOADED_PAGE_SIZE: u32 = 100;
/// The subscribed-thread set's bound. It holds the daemon's loaded threads (a handful) and is cleared
/// on every connection transition; past the bound a thread is simply re-resumed on the next refresh.
const MAX_SUBSCRIBED: usize = 4096;

/// `CodexThreadWaitState`: the only distinction the helper needs. `Unavailable` means there is no
/// authoritative answer (the Plan-picker nets then decide nothing from it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadWaitState {
    WaitingOnUserInput,
    NotWaitingOnUserInput,
    Unavailable,
}

/// The one map from a thread status to a wait state (`readThreadWaitState`). Client-side TUI pickers
/// report the daemon idle both before and after dismissal, so `NotWaitingOnUserInput` is never itself
/// an exit signal; errors and drift are `Unavailable`.
pub fn wait_state_of(status: &Result<ThreadStatus, String>) -> ThreadWaitState {
    match status {
        Ok(
            ThreadStatus::Idle
            | ThreadStatus::Active {
                waiting_on_user_input: false,
            },
        ) => ThreadWaitState::NotWaitingOnUserInput,
        Ok(ThreadStatus::Active {
            waiting_on_user_input: true,
        }) => ThreadWaitState::WaitingOnUserInput,
        Ok(ThreadStatus::NotLoaded | ThreadStatus::SystemError) | Err(_) => {
            ThreadWaitState::Unavailable
        }
    }
}

pub(crate) enum Command {
    Start(oneshot::Sender<bool>),
    Stop(oneshot::Sender<()>),
    Refresh(oneshot::Sender<()>),
    WaitState(String, oneshot::Sender<ThreadWaitState>),
    InterruptTurn(String, String, oneshot::Sender<TurnInterruptResult>),
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Command")
    }
}

/// A handle on one bridge task. Dropping every handle ends the task (and with it the client and the
/// proxy child); call [`BridgeHandle::stop`] first to retire live phone cards.
#[derive(Debug, Clone)]
pub struct BridgeHandle {
    commands: mpsc::UnboundedSender<Command>,
}

impl BridgeHandle {
    /// A handle whose commands land on the returned receiver (the supervisor's tests stand in for a bridge).
    #[cfg(test)]
    pub(crate) fn test_pair() -> (Self, mpsc::UnboundedReceiver<Command>) {
        let (commands, rx) = mpsc::unbounded_channel();
        (Self { commands }, rx)
    }

    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Command, gone: T) -> T {
        let (reply, rx) = oneshot::channel();
        if self.commands.send(make(reply)).is_err() {
            return gone;
        }
        rx.await.unwrap_or(gone)
    }

    /// Connect, then subscribe the loaded threads. `false` = unavailable now (the client retries quietly).
    pub async fn start(&self) -> bool {
        self.ask(Command::Start, false).await
    }

    /// Stop the client, retire every live phone card, and wait for every retirement POST.
    pub async fn stop(&self) {
        self.ask(Command::Stop, ()).await;
    }

    /// Discover and subscribe threads loaded since the last refresh (one refresh in flight at a time).
    pub async fn refresh_subscriptions(&self) {
        self.ask(Command::Refresh, ()).await;
    }

    /// `thread/read` for an already-pending Plan picker; `Unavailable` unless ready.
    pub async fn read_thread_wait_state(&self, thread_id: &str) -> ThreadWaitState {
        self.ask(
            |r| Command::WaitState(thread_id.to_owned(), r),
            ThreadWaitState::Unavailable,
        )
        .await
    }

    /// The phone's "Interrupt" for a Codex turn; `Unavailable` while the bridge is down or stopping.
    pub async fn interrupt_turn(&self, thread_id: &str, turn_id: &str) -> TurnInterruptResult {
        self.ask(
            |r| Command::InterruptTurn(thread_id.to_owned(), turn_id.to_owned(), r),
            TurnInterruptResult::Unavailable,
        )
        .await
    }
}

/// The production bridge: a client over `codex app-server proxy` (no socket override), reconnect base
/// 5 s (scaled by `NOMO_TIME_SCALE`), introducing itself with this build's plugin version.
pub fn spawn_bridge(deps: Arc<RelayDeps>) -> BridgeHandle {
    let options = ClientOptions::for_bridge(
        PluginVersion::current().as_str().to_owned(),
        deps.seams.time_scale,
        deps.seams.clock,
    );
    let factory: TransportFactory = Box::new(|| Box::pin(open_codex_proxy()));
    spawn_bridge_with(deps, options, factory)
}

/// A bridge over any transport factory (tests use an in-memory one).
pub fn spawn_bridge_with(
    deps: Arc<RelayDeps>,
    options: ClientOptions,
    factory: TransportFactory,
) -> BridgeHandle {
    let (client, events) = spawn_client(options, factory);
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (internal_tx, internal_rx) = mpsc::unbounded_channel();
    let actor = Actor {
        deps,
        client,
        internal_tx,
        stopping: false,
        subscribed: HashSet::new(),
        handles: HashMap::new(),
        retirements: Vec::new(),
        refresh: None,
    };
    tokio::spawn(actor.run(command_rx, events, internal_rx));
    BridgeHandle { commands }
}

/// Who waits for a refresh to finish.
enum RefreshWaiter {
    Plain(oneshot::Sender<()>),
    /// `start()` replies `true` after its refresh.
    Start(oneshot::Sender<bool>),
}

impl RefreshWaiter {
    fn done(self) {
        match self {
            RefreshWaiter::Plain(tx) => {
                let _ = tx.send(());
            }
            RefreshWaiter::Start(tx) => {
                let _ = tx.send(true);
            }
        }
    }
}

struct Refresh {
    queue: VecDeque<String>,
    next_cursor: Option<String>,
    waiters: Vec<RefreshWaiter>,
}

enum Internal {
    Started(bool, oneshot::Sender<bool>),
    ClientStopped(oneshot::Sender<()>),
    Listed(Result<LoadedThreads, String>),
    Resumed(String, bool),
    RelayDone(String, String),
}

/// A prompt's dedupe key: `[connectionEpoch, typeof requestId, requestId, threadId, turnId, itemId]`.
fn request_key(request: &UserInputRequest) -> String {
    let id = &request.identity;
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
        id.connection_epoch,
        id.request_id.key(),
        id.thread_id,
        id.turn_id,
        id.item_id
    )
}

struct Actor {
    deps: Arc<RelayDeps>,
    client: ClientHandle,
    internal_tx: mpsc::UnboundedSender<Internal>,
    stopping: bool,
    subscribed: HashSet<String>,
    /// Live relays by prompt key. Bounded by the client's pending prompts (each leaves on completion or
    /// resolution).
    handles: HashMap<String, RelayHandle>,
    /// In-flight retirement POSTs, so `stop()` can wait for them; finished ones are pruned on every push.
    retirements: Vec<JoinHandle<()>>,
    refresh: Option<Refresh>,
}

impl Actor {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut events: mpsc::UnboundedReceiver<ClientEvent>,
        mut internal: mpsc::UnboundedReceiver<Internal>,
    ) {
        loop {
            tokio::select! {
                biased;
                Some(event) = internal.recv() => self.on_internal(event, &mut events),
                Some(event) = events.recv() => self.on_client_event(event),
                command = commands.recv() => match command {
                    Some(command) => self.on_command(command),
                    None => return, // every handle is gone
                },
            }
        }
    }

    fn spawn_internal<F>(&self, work: F)
    where
        F: std::future::Future<Output = Internal> + Send + 'static,
    {
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(work.await);
        });
    }

    fn ready(&self) -> bool {
        self.client.state() == State::Ready && !self.stopping
    }

    fn on_command(&mut self, command: Command) {
        match command {
            Command::Start(reply) => {
                self.stopping = false;
                let client = self.client.clone();
                self.spawn_internal(async move { Internal::Started(client.start().await, reply) });
            }
            Command::Stop(reply) => {
                if self.stopping {
                    let _ = reply.send(());
                    return;
                }
                self.stopping = true;
                let client = self.client.clone();
                self.spawn_internal(async move {
                    client.stop().await;
                    Internal::ClientStopped(reply)
                });
            }
            Command::Refresh(reply) => self.refresh(RefreshWaiter::Plain(reply)),
            Command::WaitState(thread, reply) => {
                if !self.ready() {
                    let _ = reply.send(ThreadWaitState::Unavailable);
                    return;
                }
                let client = self.client.clone();
                tokio::spawn(async move {
                    let _ = reply.send(wait_state_of(&client.read_thread_status(&thread).await));
                });
            }
            Command::InterruptTurn(thread, turn, reply) => {
                if !self.ready() {
                    let _ = reply.send(TurnInterruptResult::Unavailable);
                    return;
                }
                let client = self.client.clone();
                tokio::spawn(async move {
                    let _ = reply.send(client.interrupt_turn(&thread, &turn).await);
                });
            }
        }
    }

    fn on_client_event(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Request(request) => self.on_request(request),
            ClientEvent::Resolved(request, resolution) => self.on_resolved(&request, resolution),
            ClientEvent::State(state) => match state {
                State::Ready => {
                    self.subscribed.clear();
                    // Nobody waits for this one (the receiver is dropped at once).
                    let (tx, _) = oneshot::channel();
                    self.refresh(RefreshWaiter::Plain(tx));
                }
                State::Disconnected | State::Stopped => self.subscribed.clear(),
                State::Connecting => {}
            },
            ClientEvent::Error(message) => {
                let _ = self.deps.errors.send(message);
            }
        }
    }

    fn on_request(&mut self, request: Arc<UserInputRequest>) {
        if self.stopping {
            return;
        }
        let key = request_key(&request);
        if self.handles.contains_key(&key) {
            return;
        }
        let app = AppServer {
            client: self.client.clone(),
            identity: request.identity.clone(),
        };
        let internal = self.internal_tx.clone();
        let done_key = key.clone();
        // The request id is only known once the handle exists: the done message carries the key, and the
        // handle's own request id disambiguates a key that was reused meanwhile.
        let (id_tx, id_rx) = oneshot::channel::<String>();
        let on_done: Box<dyn FnOnce() + Send> = Box::new(move || {
            tokio::spawn(async move {
                if let Ok(request_id) = id_rx.await {
                    let _ = internal.send(Internal::RelayDone(done_key, request_id));
                }
            });
        });
        let handle = start_codex_remote_input(request, Arc::clone(&self.deps), app, on_done);
        let _ = id_tx.send(handle.request_id.clone());
        self.handles.insert(key, handle);
    }

    fn on_resolved(&mut self, request: &UserInputRequest, resolution: Resolution) {
        let Some(handle) = self.handles.remove(&request_key(request)) else {
            return;
        };
        // A response/interrupt sent by this bridge is the acknowledgement of our own phone action. Every
        // other resolution means Desktop, another interrupt, or a disconnect won: retire the phone card.
        if !matches!(
            resolution,
            Resolution::ResponseSent | Resolution::InterruptSent
        ) {
            self.retire(handle);
        }
    }

    fn retire(&mut self, mut handle: RelayHandle) {
        self.retirements.retain(|task| !task.is_finished());
        if let Some(task) = handle.retire() {
            self.retirements.push(task);
        }
    }

    fn on_internal(&mut self, event: Internal, events: &mut mpsc::UnboundedReceiver<ClientEvent>) {
        match event {
            Internal::Started(connected, reply) => {
                if connected {
                    self.refresh(RefreshWaiter::Start(reply));
                } else {
                    let _ = reply.send(false);
                }
            }
            Internal::ClientStopped(reply) => {
                // The disconnect inside client.stop() resolved every pending prompt BEFORE replying: handle
                // those resolutions now (they retire their cards), then retire whatever is still live.
                while let Ok(event) = events.try_recv() {
                    self.on_client_event(event);
                }
                let live: Vec<RelayHandle> = self.handles.drain().map(|(_, h)| h).collect();
                for handle in live {
                    self.retire(handle);
                }
                self.subscribed.clear();
                // Abandoning those POSTs on exit would leave live Answer/Deny cards for dead prompts.
                let pending = std::mem::take(&mut self.retirements);
                tokio::spawn(async move {
                    for task in pending {
                        let _ = task.await;
                    }
                    let _ = reply.send(());
                });
            }
            Internal::Listed(result) => match result {
                Ok(page) => {
                    if let Some(refresh) = self.refresh.as_mut() {
                        refresh.queue = page.data.into();
                        refresh.next_cursor = page.next_cursor;
                    }
                    self.refresh_step();
                }
                Err(_) => self.finish_refresh(),
            },
            Internal::Resumed(thread, ok) => {
                // A thread can unload between list and resume: the next sweep can try again.
                if ok {
                    if self.subscribed.len() >= MAX_SUBSCRIBED {
                        self.subscribed.clear();
                    }
                    self.subscribed.insert(thread);
                }
                self.refresh_step();
            }
            Internal::RelayDone(key, request_id) => {
                if self
                    .handles
                    .get(&key)
                    .is_some_and(|h| h.request_id == request_id)
                {
                    self.handles.remove(&key);
                }
            }
        }
    }

    // ---- the refresh (one in flight; TypeScript's shared refreshPromise) ----

    fn refresh(&mut self, waiter: RefreshWaiter) {
        if !self.ready() {
            waiter.done();
            return;
        }
        if let Some(refresh) = self.refresh.as_mut() {
            refresh.waiters.push(waiter);
            return;
        }
        self.refresh = Some(Refresh {
            queue: VecDeque::new(),
            next_cursor: None,
            waiters: vec![waiter],
        });
        self.list_page(None);
    }

    fn list_page(&self, cursor: Option<String>) {
        let client = self.client.clone();
        self.spawn_internal(async move {
            Internal::Listed(
                client
                    .list_loaded_threads(cursor.as_deref(), LOADED_PAGE_SIZE)
                    .await,
            )
        });
    }

    /// Resume the next not-yet-subscribed thread of the page, or move to the next page, or finish.
    fn refresh_step(&mut self) {
        loop {
            if !self.ready() {
                self.finish_refresh();
                return;
            }
            let Some(refresh) = self.refresh.as_mut() else {
                return;
            };
            match refresh.queue.pop_front() {
                Some(thread) if self.subscribed.contains(&thread) => {}
                Some(thread) => {
                    let client = self.client.clone();
                    self.spawn_internal(async move {
                        let ok = client.resume_thread(&thread).await.is_ok();
                        Internal::Resumed(thread, ok)
                    });
                    return;
                }
                None => {
                    match refresh.next_cursor.take() {
                        Some(cursor) => self.list_page(Some(cursor)),
                        None => self.finish_refresh(),
                    }
                    return;
                }
            }
        }
    }

    fn finish_refresh(&mut self) {
        if let Some(refresh) = self.refresh.take() {
            for waiter in refresh.waiters {
                waiter.done();
            }
        }
    }
}

#[cfg(test)]
// Unix only for now: the Codex bridge is not on Windows yet, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::clock::Clock;
    use crate::base::config::{Config, PairingId, PcSecret};
    use crate::base::fsx::testdir::TestDir;
    use crate::base::paths::StatePaths;
    use crate::base::seams::Seams;
    use crate::codex_bridge::client::tests::{Fake, accept, factory};
    use crate::codex_bridge::remote_input::tests::{FakeRelay, Script, Seen, key, phone_answer};
    use crate::lan::answers::AnswerStore;
    use crate::wire::relay::RelayClient;
    use serde_json::{Value, json};
    use std::time::Duration;

    struct Env {
        _dir: TestDir,
        bridge: BridgeHandle,
        fake: Fake,
        errors: mpsc::UnboundedReceiver<String>,
    }

    async fn env(
        relay: &FakeRelay,
    ) -> (
        Env,
        mpsc::UnboundedReceiver<
            oneshot::Sender<
                Result<super::super::transport::Link, super::super::transport::TransportError>,
            >,
        >,
    ) {
        let dir = TestDir::new("cx-bridge");
        let root = dir.path().to_string_lossy().into_owned();
        let paths = StatePaths::from_env(&|k: &str| (k == "NOMO_CC_DIR").then(|| root.clone()));
        std::fs::create_dir_all(paths.sessions_dir()).unwrap();
        std::fs::write(
            paths.sessions_dir().join("thread-1.json"),
            json!({"agent": "codex", "label": "proj", "op": "update", "prio": 1, "lastEvent": "needsAttention"}).to_string(),
        )
        .unwrap();
        let (errors_tx, errors) = mpsc::unbounded_channel();
        let deps = Arc::new(RelayDeps {
            config: Arc::new(Config {
                url: relay.url.clone(),
                pairing_id: PairingId::parse("0123abcd0123abcd0123abcd0123abcd").unwrap(),
                pc_secret: PcSecret::new("pc-secret"),
                e2e_key: key(),
                machine_name: None,
            }),
            relay: RelayClient::new().unwrap(),
            answers: AnswerStore::default(),
            paths,
            seams: Seams::from_env(&|k: &str| (k == "NOMO_HOLD_POLL_MS").then(|| "30".to_owned())),
            hold_pid: std::process::id(),
            errors: errors_tx,
        });
        let (factory, mut attempts) = factory();
        let bridge = spawn_bridge_with(
            deps,
            ClientOptions::for_bridge("2.5.4".into(), 0.001, Clock::real()),
            factory,
        );
        let b = bridge.clone();
        let started = tokio::spawn(async move { b.start().await });
        let mut fake = accept(attempts.recv().await.unwrap());
        let init = fake.sent().await;
        assert_eq!(init["params"]["clientInfo"]["version"], "2.5.4");
        fake.receive(json!({"id": init["id"], "result": {}})).await;
        assert_eq!(fake.sent().await, json!({"method": "initialized"}));
        // The first refresh: one empty page.
        let list = fake.sent().await;
        assert_eq!(list["params"], json!({"cursor": null, "limit": 100}));
        fake.receive(json!({"id": list["id"], "result": {"data": [], "nextCursor": null}}))
            .await;
        assert!(started.await.unwrap());
        (
            Env {
                _dir: dir,
                bridge,
                fake,
                errors,
            },
            attempts,
        )
    }

    fn holding() -> Script {
        Arc::new(|s: &Seen| {
            if s.path == "/v1/cc/decision" {
                (200, r#"{"hold":true}"#.to_owned())
            } else {
                (200, r#"{"status":"pending"}"#.to_owned())
            }
        })
    }

    fn prompt(id: u64, question: &str) -> Value {
        json!({"method": "item/tool/requestUserInput", "id": id, "params": {
            "threadId": "thread-1", "turnId": "turn-1", "itemId": format!("item-{id}"), "autoResolutionMs": null,
            "questions": [{"id": "q1", "header": "Pick", "question": question, "isOther": false, "isSecret": false,
                           "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]}})
    }

    async fn wait_for(mut check: impl FnMut() -> bool) {
        for _ in 0..400 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("condition never held");
    }

    #[test]
    fn wait_states_never_guess() {
        assert_eq!(
            wait_state_of(&Ok(ThreadStatus::Idle)),
            ThreadWaitState::NotWaitingOnUserInput
        );
        assert_eq!(
            wait_state_of(&Ok(ThreadStatus::Active {
                waiting_on_user_input: true
            })),
            ThreadWaitState::WaitingOnUserInput
        );
        assert_eq!(
            wait_state_of(&Ok(ThreadStatus::Active {
                waiting_on_user_input: false
            })),
            ThreadWaitState::NotWaitingOnUserInput
        );
        assert_eq!(
            wait_state_of(&Ok(ThreadStatus::NotLoaded)),
            ThreadWaitState::Unavailable
        );
        assert_eq!(
            wait_state_of(&Ok(ThreadStatus::SystemError)),
            ThreadWaitState::Unavailable
        );
        assert_eq!(
            wait_state_of(&Err("x".into())),
            ThreadWaitState::Unavailable
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn subscribes_every_loaded_page_once_and_picks_up_new_threads() {
        let relay = FakeRelay::start(holding()).await;
        let (mut e, _attempts) = env(&relay).await;
        let b = e.bridge.clone();
        let refreshed = tokio::spawn(async move { b.refresh_subscriptions().await });
        let page = e.fake.sent().await;
        e.fake
            .receive(
                json!({"id": page["id"], "result": {"data": ["t1", "t2"], "nextCursor": "p1"}}),
            )
            .await;
        for t in ["t1", "t2"] {
            let resume = e.fake.sent().await;
            assert_eq!(resume["method"], "thread/resume");
            assert_eq!(resume["params"], json!({"threadId": t}));
            e.fake
                .receive(json!({"id": resume["id"], "result": {"thread": {"id": t}}}))
                .await;
        }
        let page = e.fake.sent().await;
        assert_eq!(page["params"], json!({"cursor": "p1", "limit": 100}));
        e.fake
            .receive(json!({"id": page["id"], "result": {"data": ["t3"], "nextCursor": null}}))
            .await;
        let resume = e.fake.sent().await;
        e.fake
            .receive(json!({"id": resume["id"], "result": {"thread": {"id": "t3"}}}))
            .await;
        refreshed.await.unwrap();
        // Again: only the new thread is resumed.
        let b = e.bridge.clone();
        let refreshed = tokio::spawn(async move { b.refresh_subscriptions().await });
        let page = e.fake.sent().await;
        e.fake.receive(json!({"id": page["id"], "result": {"data": ["t1", "t2", "t3", "t4"], "nextCursor": null}})).await;
        let resume = e.fake.sent().await;
        assert_eq!(resume["params"], json!({"threadId": "t4"}));
        e.fake
            .receive(json!({"id": resume["id"], "result": {"thread": {"id": "t4"}}}))
            .await;
        refreshed.await.unwrap();
        // Wait state and interrupt go through the ready client.
        let b = e.bridge.clone();
        let state = tokio::spawn(async move { b.read_thread_wait_state("t1").await });
        let read = e.fake.sent().await;
        e.fake.receive(json!({"id": read["id"], "result": {"thread": {"id": "t1", "status": {"type": "active", "activeFlags": ["waitingOnUserInput"]}}}})).await;
        assert_eq!(state.await.unwrap(), ThreadWaitState::WaitingOnUserInput);
        assert!(e.errors.try_recv().is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_desktop_resolution_retires_the_card_and_our_own_answer_does_not() {
        let relay = FakeRelay::start(holding()).await;
        let (e, _attempts) = env(&relay).await;
        e.fake.receive(prompt(7, "Desktop?")).await;
        wait_for(|| !relay.find("GET", "/v1/cc/decision/").is_empty()).await;
        let id = serde_json::from_str::<Value>(&relay.find("POST", "/v1/cc/decision")[0].body)
            .unwrap()["requestId"]
            .clone();
        e.fake.receive(json!({"method": "serverRequest/resolved", "params": {"requestId": 7, "threadId": "thread-1"}})).await;
        wait_for(|| relay.find("POST", "/v1/cc/decision/resolve").len() == 1).await;
        assert_eq!(
            serde_json::from_str::<Value>(&relay.find("POST", "/v1/cc/decision/resolve")[0].body)
                .unwrap()["requestId"],
            id
        );
        // A duplicate delivery of a live prompt makes no second card.
        e.fake.receive(prompt(8, "Live?")).await;
        e.fake.receive(prompt(8, "Live?")).await;
        wait_for(|| relay.find("POST", "/v1/cc/decision").len() == 2).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(relay.find("POST", "/v1/cc/decision").len(), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_waits_for_every_retirement_post() {
        let relay = FakeRelay::start(holding()).await;
        let (e, _attempts) = env(&relay).await;
        e.fake.receive(prompt(7, "One?")).await;
        e.fake.receive(prompt(9, "Two?")).await;
        wait_for(|| relay.find("GET", "/v1/cc/decision/").len() >= 2).await;
        e.bridge.stop().await;
        // Both resolves landed before stop() returned.
        assert_eq!(relay.find("POST", "/v1/cc/decision/resolve").len(), 2);
        assert_eq!(
            e.bridge.read_thread_wait_state("t").await,
            ThreadWaitState::Unavailable
        );
        assert_eq!(
            e.bridge.interrupt_turn("t", "u").await,
            TurnInterruptResult::Unavailable
        );
    }

    /// HD-92: a relay that fails is terminally handled. Rust's relay task cannot reject (every failure
    /// maps to a result, and a panic aborts the process), so the TypeScript case "a rejected relay
    /// completion" is the relay's failure path: it is reported, the handle is still evicted (a later
    /// resolution finds nothing to retire, and the same prompt again starts a FRESH relay), and the bridge
    /// keeps working (BR › a rejected relay completion is reported and never escapes…).
    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_relay_is_reported_evicted_and_the_bridge_survives() {
        // Every poll answers a sealed `null`: the relay's failure path.
        let relay = FakeRelay::start(Arc::new(|s: &Seen| {
            if s.path == "/v1/cc/decision" {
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
        let failed = "Codex remote input failed: the phone answer is not an object";
        let (mut e, _attempts) = env(&relay).await;
        e.fake.receive(prompt(7, "Blow up?")).await;
        wait_for(|| relay.find("POST", "/v1/cc/decision/resolve").len() == 1).await;
        assert_eq!(e.errors.recv().await.unwrap(), failed);
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Desktop resolves the prompt: an evicted handle has no card left to retire.
        e.fake.receive(json!({"method": "serverRequest/resolved", "params": {"requestId": 7, "threadId": "thread-1"}})).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            relay.find("POST", "/v1/cc/decision/resolve").len(),
            1,
            "evicted: nothing retired twice"
        );
        // The same prompt again starts a fresh relay; the bridge is alive.
        e.fake.receive(prompt(7, "Blow up?")).await;
        wait_for(|| relay.find("POST", "/v1/cc/decision/resolve").len() == 2).await;
        assert_eq!(e.errors.recv().await.unwrap(), failed);
        assert_eq!(relay.find("POST", "/v1/cc/decision").len(), 2);
        e.bridge.stop().await;
        assert!(e.errors.try_recv().is_err());
    }
}
