//! The computer's command socket (NOM-294, plugin 2.5.6): one WebSocket to the relay's
//! `GET /v1/cc/commands/ws`, so a phone command arrives the moment the phone queues it instead of riding
//! back on the next watchdog POST (5 s while a session waits, minutes otherwise). No TypeScript twin.
//!
//! A THIRD DELIVERY CHANNEL, NOTHING MORE. The worker pushes the exact `{id, blob}` rows the piggyback
//! carries, and keeps each queued until this socket acks it (or the piggyback takes it, or its 120 s TTL
//! ends), so a socket that dies mid-push loses nothing. Every pushed command goes into the run loop's
//! command buffer and through the same gates as the piggyback and the LAN: the id set, the sealed nonce,
//! freshness and the ping budget. A command delivered on two channels runs once.
//!
//! The relay side hibernates: an idle socket costs nothing there, and the keepalive `{"t":"ping"}` is
//! answered `{"t":"pong"}` by the runtime without waking it. So this side owns every timer: a keepalive
//! every [`KEEPALIVE`], a reconnect when no pong comes back within [`PONG_WAIT`], and a jittered
//! exponential back-off ([`BACKOFF_MIN`] to [`BACKOFF_MAX`]) between attempts. It never hot-loops: the
//! back-off only resets after a socket that stayed up for [`STABLE_AFTER`]. A refusal that will not change
//! on its own (bad auth, pairing gone, suspended; an old relay without the route answers 404) parks the
//! task until the pairing changes or the helper restarts.
//!
//! THE `decided` WAKE-UP (Allow/Deny over the socket). A worker that just stored the phone's answer sends
//! `{"t":"decided","requestId":"…","blob":"…"}`: the phone's still-sealed answer, the same bytes the
//! decision GET would return. The helper puts that blob straight into its answer store, the same store a
//! LAN answer lands in. Every waiter already reads that store: a hook hold's loopback `answer-poll`
//! (≤ 300 ms, OpenCode's holds included) and the in-helper Codex relay's waiter (at once). Nothing is
//! trusted from the frame: the hold opens and checks the blob exactly as it would the worker poll's or the
//! LAN's (the phone sealed it; the relay is as blind carrying it here as in the GET).
//!
//! A frame with no usable blob (a worker from before NOM-297's blob, or one over the 3072-unit ceiling)
//! falls back to the hold's own authenticated `GET /v1/cc/decision/<id>`. That GET was the only path
//! before, and it cost a whole extra round trip after the frame: on a cellular + VPN path the warm,
//! reused connection still took 0.8–1.6 s (staging, 3 Dec), so the hold's own 3 s poll often won. The 3 s
//! worker poll is untouched, so a lost frame, a dead socket or an older worker only means the old speed.

use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::base::clock::Clock;
use crate::base::config::{Config, PairingId, PcSecret};
use crate::base::jsstr::utf16_len;
use crate::base::trace::TraceFile;
use crate::base::version::PluginVersion;
use crate::codex_bridge::transport::{Decoded, Decoder, encode_client_frame};
use crate::crypto::random_bytes;
use crate::hold::poll::{POLL_TIMEOUT, PollReply, parse_poll_reply};
use crate::lan::answers::{AnswerStore, PutOutcome};
use crate::lan::wire::{LAN_ANSWER_BLOB_MAX_CHARS, is_wire_id};
use crate::wire::relay::{self, Auth, RelayClient, RelayError, Upgrade};

use super::commands::{SealedCommand, commands_in_frame};

/// Commands the socket can hand the loop before the loop drains them (the command buffer's own bound). A
/// command that does not fit is not acked, so the relay keeps it for the piggyback.
pub const SOCKET_COMMAND_QUEUE_MAX: usize = 32;
/// How often the keepalive goes out. Under the ~100 s idle cut of Cloudflare's edge and of home routers'
/// NAT tables, with room to spare.
pub const KEEPALIVE: Duration = Duration::from_secs(30);
/// How long a keepalive may go unanswered before the socket counts as dead.
pub const PONG_WAIT: Duration = Duration::from_secs(10);
/// The first reconnect delay, doubled per failed attempt up to [`BACKOFF_MAX`].
pub const BACKOFF_MIN: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A socket that stayed up this long resets the back-off; a shorter one keeps climbing it, so a relay that
/// accepts and closes at once can never make this a 1 s loop.
pub const STABLE_AFTER: Duration = Duration::from_secs(30);
/// The bound on one upgrade handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const READ_CHUNK: usize = 16 * 1024;

/// HTTP answers to the upgrade that no retry can change: bad auth, pairing gone (or a relay without the
/// route), suspended, revoked.
const STOP_STATUSES: [u16; 4] = [401, 403, 404, 410];
/// The relay's close codes for the same (`pairing-window.ts`): suspended, revoked. `4409 replaced` is
/// not here: a newer socket of this pairing took the slot, and the back-off retries as usual.
const STOP_CLOSE_CODES: [u16; 2] = [4403, 4410];

const PING_FRAME: &str = r#"{"t":"ping"}"#;
/// Frames the loop may queue for one open socket (a pong per ping; the ping budget keeps it far below).
const OUTGOING_MAX: usize = 4;
/// `decided` wake-ups waiting for the fetcher; past this one is dropped (its hold's own poll still reads
/// the answer). The fetches run one at a time, so this also bounds what a chatty relay can make us send.
const DECIDED_QUEUE_MAX: usize = 8;

/// The open socket's outgoing frames, published once the relay's hello said it takes them, `None` otherwise
/// (connecting, backing off, parked, or a relay from before the socket pong).
type Outgoing = Option<mpsc::Sender<String>>;
const OP_TEXT: u8 = 0x1;
const OP_CLOSE: u8 = 0x8;
const OP_PONG: u8 = 0xa;

/// The socket's owner on the helper's loop: [`CmdSocket::sync`] each cycle with the config the socket may
/// use (`None` = closed: unpaired, or the pairing is on the free tier), [`CmdSocket::stop`] on exit.
#[derive(Debug)]
pub struct CmdSocket {
    relay: RelayClient,
    sink: mpsc::Sender<SealedCommand>,
    /// The helper's one answer store, where a `decided` fetch puts the answer it read.
    answers: AnswerStore,
    trace: SocketTrace,
    running: Option<Running>,
}

/// The task for one pairing. Its key is what a re-pair changes; anything else keeps the socket.
#[derive(Debug)]
struct Running {
    pairing: PairingId,
    url: String,
    task: JoinHandle<()>,
    outgoing: watch::Receiver<Outgoing>,
}

impl CmdSocket {
    pub fn new(
        relay: RelayClient,
        sink: mpsc::Sender<SealedCommand>,
        answers: AnswerStore,
        trace: SocketTrace,
    ) -> Self {
        CmdSocket {
            relay,
            sink,
            answers,
            trace,
            running: None,
        }
    }

    /// Open the socket for `config`, keep the one already open for it, or close it (`None`, or another
    /// pairing). A parked task (refused) counts as open: only a pairing change retries it.
    pub fn sync(&mut self, config: Option<&Config>) {
        if let (Some(running), Some(config)) = (&self.running, config)
            && running.pairing == config.pairing_id
            && running.url == config.url
        {
            return;
        }
        self.stop();
        let Some(config) = config else {
            return;
        };
        let request = relay::commands_socket_request(
            &config.url,
            Auth {
                pairing_id: &config.pairing_id,
                pc_secret: &config.pc_secret,
            },
            &PluginVersion::current(),
            HANDSHAKE_TIMEOUT,
        );
        // Each task owns its handles: the relay client is a shared pool (`Clone` = one more reference), the
        // sink one more sender, the trace a path.
        let (ready, outgoing) = watch::channel(None);
        // The fetch owns its copy of the PC auth (a second zeroizing string), like `request` above.
        let decided = Decided {
            relay: self.relay.clone(),
            url: config.url.clone(),
            pairing_id: config.pairing_id.clone(),
            pc_secret: PcSecret::new(config.pc_secret.expose()),
            answers: self.answers.share(),
            trace: self.trace.clone(),
        };
        let task = tokio::spawn(keep_open(
            self.relay.clone(),
            request,
            self.sink.clone(),
            self.trace.clone(),
            ready,
            decided,
        ));
        self.running = Some(Running {
            pairing: config.pairing_id.clone(),
            url: config.url.clone(),
            task,
            outgoing,
        });
    }

    /// Send the connection-test pong `{"t":"pong","blob"}` on the open socket instead of `POST /v1/cc/pong`
    /// (the relay parks it in the same row). `false` when there is no open socket whose relay takes it, or
    /// its queue is full: the caller POSTs as before.
    pub fn send_pong(&self, blob: &str) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        let outgoing = running.outgoing.borrow();
        outgoing
            .as_ref()
            .is_some_and(|tx| tx.try_send(pong_frame(blob)).is_ok())
    }

    /// Close the socket now (the connection drops with the task). Idempotent.
    pub fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.task.abort();
            self.trace.write(&SocketLine::of("closed").why("stopped"));
        }
    }
}

impl Drop for CmdSocket {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.task.abort();
        }
    }
}

/// Where the `cmd-socket` lines go (the session trace; `status` reads the last one).
#[derive(Debug, Clone)]
pub struct SocketTrace {
    file: TraceFile,
    clock: Clock,
}

impl SocketTrace {
    pub fn new(file: TraceFile, clock: Clock) -> Self {
        SocketTrace { file, clock }
    }

    fn write(&self, line: &SocketLine) {
        self.file.write(self.clock.now(), line);
    }
}

/// `{event:"cmd-socket", result, status?, code?, why?, ms?, since_start_ms?}`: status/code/why/delay only,
/// never a header, a frame or a blob. `since_start_ms` (the helper process's age, as in `helper-start`) only on
/// a task's first `open`: how long after the process started the phone could reach it.
#[derive(Debug, Serialize)]
struct SocketLine {
    event: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    since_start_ms: Option<u64>,
}

impl SocketLine {
    fn of(result: &'static str) -> Self {
        SocketLine {
            event: "cmd-socket",
            result,
            status: None,
            code: None,
            why: None,
            ms: None,
            since_start_ms: None,
        }
    }
    fn why(mut self, why: &'static str) -> Self {
        self.why = Some(why);
        self
    }
}

/// How one open socket ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The relay sent a close frame (its code, when it gave one).
    Closed(Option<u16>),
    /// The connection ended without one, or failed.
    Dropped(&'static str),
}

/// The task: the connection loop and the `decided` fetcher, side by side in one task, so the abort that
/// closes the socket ends both. Never returns except by abort.
async fn keep_open(
    relay: RelayClient,
    request: relay::Request,
    sink: mpsc::Sender<SealedCommand>,
    trace: SocketTrace,
    ready: watch::Sender<Outgoing>,
    decided: Decided,
) {
    let (decided_tx, decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
    tokio::join!(
        connect_loop(relay, request, sink, trace, ready, decided_tx),
        decided.run(decided_rx),
    );
}

/// Connect, serve until it ends, back off, again. Never returns except by abort.
async fn connect_loop(
    relay: RelayClient,
    request: relay::Request,
    sink: mpsc::Sender<SealedCommand>,
    trace: SocketTrace,
    ready: watch::Sender<Outgoing>,
    decided: mpsc::Sender<Wake>,
) {
    let mut failures: u32 = 0;
    let mut first_open = true;
    loop {
        let mut line = SocketLine::of("backoff");
        match relay.open_websocket(&request).await {
            Ok(Upgrade::Open(stream)) => {
                let mut open = SocketLine::of("open");
                if std::mem::take(&mut first_open) {
                    open.since_start_ms = crate::base::procs::this_process_age_ms();
                }
                trace.write(&open);
                let opened = Instant::now();
                let end = serve(stream, &sink, &ready, &decided).await;
                ready.send_replace(None);
                let mut closed = SocketLine::of("closed");
                match end {
                    End::Closed(code) => closed.code = code,
                    End::Dropped(why) => closed.why = Some(why),
                }
                trace.write(&closed);
                if let End::Closed(Some(code)) = end
                    && STOP_CLOSE_CODES.contains(&code)
                {
                    let mut refused = SocketLine::of("refused");
                    refused.code = Some(code);
                    trace.write(&refused);
                    return park().await;
                }
                if opened.elapsed() >= STABLE_AFTER {
                    failures = 0;
                }
                line.code = closed.code;
            }
            Ok(Upgrade::Refused(status)) if STOP_STATUSES.contains(&status) => {
                let mut refused = SocketLine::of("refused");
                refused.status = Some(status);
                trace.write(&refused);
                return park().await;
            }
            Ok(Upgrade::Refused(status)) => line.status = Some(status),
            Err(RelayError::Timeout) => line.why = Some("timeout"),
            Err(_) => line.why = Some("network"),
        }
        let delay = backoff(failures, jitter());
        failures = failures.saturating_add(1);
        line.ms = u64::try_from(delay.as_millis()).ok();
        trace.write(&line);
        tokio::time::sleep(delay).await;
    }
}

/// A refusal no retry can change: wait for the abort (a pairing change or the helper's exit).
async fn park() {
    std::future::pending::<()>().await;
}

/// The delay before attempt `failures + 1`: `BACKOFF_MIN · 2^failures` capped at [`BACKOFF_MAX`], scaled
/// into its upper half by `jitter` (0..=255), so computers that lost the relay together do not come back
/// in step.
fn backoff(failures: u32, jitter: u8) -> Duration {
    let ceiling = BACKOFF_MIN
        .saturating_mul(1_u32.checked_shl(failures.min(16)).unwrap_or(u32::MAX))
        .min(BACKOFF_MAX);
    let half = ceiling / 2;
    half + half.mul_f64(f64::from(jitter) / 255.0)
}

/// One random byte for the back-off; no randomness means no jitter, never no back-off.
fn jitter() -> u8 {
    random_bytes::<1>().map_or(u8::MAX, |[b]| b)
}

/// Read frames, hand every pushed command to the loop and ack the ones it took, pass each `decided`
/// wake-up to the fetcher, write what the loop queues (once the relay's hello says it takes it), keep
/// the socket alive. Any other frame is ignored, so a newer relay's frames never break this one.
async fn serve<S: AsyncRead + AsyncWrite>(
    stream: S,
    sink: &mpsc::Sender<SealedCommand>,
    ready: &watch::Sender<Outgoing>,
    decided: &mpsc::Sender<Wake>,
) -> End {
    let (mut reader, mut writer) = tokio::io::split(stream);
    // One channel per socket: a frame queued for a socket that died is dropped with it, never written to
    // the next one late. The sender is handed out only on the relay's hello.
    let (out_tx, mut out_rx) = mpsc::channel::<String>(OUTGOING_MAX);
    let mut out_tx = Some(out_tx);
    let mut decoder = Decoder::after_upgrade();
    let mut chunk = vec![0_u8; READ_CHUNK];
    let mut events = Vec::new();
    let mut next_ping = Instant::now() + KEEPALIVE;
    let mut pong_due: Option<Instant> = None;
    loop {
        tokio::select! {
            read = reader.read(&mut chunk) => {
                let n = match read {
                    Ok(0) => return End::Dropped("eof"),
                    Ok(n) => n,
                    Err(_) => return End::Dropped("read"),
                };
                // Any bytes from the relay prove the path is alive, not only the pong.
                pong_due = None;
                events.clear();
                let pushed = decoder.push(chunk.get(..n).unwrap_or_default(), &mut events);
                for event in events.drain(..) {
                    match event {
                        Decoded::Message(frame) => {
                            if is_hello_with_pong(&frame) && let Some(tx) = out_tx.take() {
                                ready.send_replace(Some(tx));
                            }
                            if let Some(wake) = decided_wake(&frame) {
                                // Full = the fetcher is behind: drop it, the hold's own poll reads the answer.
                                let _ = decided.try_send(wake);
                            }
                            let ids = hand_over(commands_in_frame(&frame), sink);
                            if !ids.is_empty() && send(&mut writer, OP_TEXT, ack_frame(&ids).as_bytes()).await.is_err() {
                                return End::Dropped("write");
                            }
                        }
                        Decoded::Ping(payload) => {
                            if send(&mut writer, OP_PONG, &payload).await.is_err() {
                                return End::Dropped("write");
                            }
                        }
                        Decoded::Close(payload) => {
                            let _ = send(&mut writer, OP_CLOSE, &payload).await;
                            return End::Closed(close_code(&payload));
                        }
                        Decoded::Upgraded => {}
                    }
                }
                if pushed.is_err() {
                    return End::Dropped("protocol");
                }
            }
            Some(frame) = out_rx.recv() => {
                if send(&mut writer, OP_TEXT, frame.as_bytes()).await.is_err() {
                    return End::Dropped("write");
                }
            }
            () = tokio::time::sleep_until(pong_due.unwrap_or(next_ping)) => {
                if pong_due.is_some() {
                    return End::Dropped("keepalive");
                }
                if send(&mut writer, OP_TEXT, PING_FRAME.as_bytes()).await.is_err() {
                    return End::Dropped("write");
                }
                let now = Instant::now();
                pong_due = Some(now + PONG_WAIT);
                next_ping = now + KEEPALIVE;
            }
        }
    }
}

/// Queue each command for the loop; the ids it took are the ones to ack. A full queue (the loop is
/// behind) leaves the rest unacked, so the relay keeps them for the piggyback.
fn hand_over(commands: Vec<SealedCommand>, sink: &mpsc::Sender<SealedCommand>) -> Vec<String> {
    let mut taken = Vec::with_capacity(commands.len());
    for command in commands {
        // Ownership splits here: the command goes to the loop, its id stays for the ack.
        let id = command.id.clone();
        if sink.try_send(command).is_err() {
            break;
        }
        taken.push(id);
    }
    taken
}

/// The relay's `{"t":"hello","pong":1}`, sent first on every socket by a relay that parks socket pongs.
fn is_hello_with_pong(frame: &serde_json::Value) -> bool {
    frame.get("t").and_then(serde_json::Value::as_str) == Some("hello")
        && frame.get("pong").and_then(serde_json::Value::as_i64) == Some(1)
}

/// One `decided` frame: the record to read, and the sealed answer when the relay sent it along.
#[derive(Debug, PartialEq, Eq)]
struct Wake {
    request_id: String,
    /// `None` = fetch it with the GET (an older relay, or a blob outside the ceiling).
    blob: Option<String>,
}

/// The relay's `{"t":"decided","requestId":"…","blob"?:"…"}`, when its id is a wire id (the charset the
/// worker and the LAN accept, so it is safe in the GET's path). The blob is kept only inside the answer
/// ceiling every other channel enforces (the worker's 3072 units); anything else means "GET it".
fn decided_wake(frame: &serde_json::Value) -> Option<Wake> {
    if frame.get("t").and_then(serde_json::Value::as_str) != Some("decided") {
        return None;
    }
    let request_id = frame
        .get("requestId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| is_wire_id(id))?;
    let blob = frame
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .filter(|b| (1..=LAN_ANSWER_BLOB_MAX_CHARS).contains(&utf16_len(b)));
    Some(Wake {
        request_id: request_id.to_owned(),
        blob: blob.map(str::to_owned),
    })
}

/// The `decided` fetcher of one socket task: the PC auth to read a decision record with, and where the
/// answer goes.
#[derive(Debug)]
struct Decided {
    relay: RelayClient,
    url: String,
    pairing_id: PairingId,
    pc_secret: PcSecret,
    answers: AnswerStore,
    trace: SocketTrace,
}

/// `{event:"socket-decided", requestId, via, result, status?, ms?}`: what one wake-up found. `via` is
/// `frame` (the blob came on the socket) or `get` (fetched). `result` is `stored` (the answer is in the
/// store now), `already` (it was there: LAN, or a twin frame), `pending` (the record is not answered:
/// nothing to do), `timeout` or `network`. Never the blob.
#[derive(Debug, Serialize)]
struct DecidedLine<'a> {
    event: &'static str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    via: &'static str,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<u64>,
}

impl Decided {
    /// One wake-up at a time, in order, until the socket task ends: the frame's blob into the store, or
    /// one fetch when it brought none.
    async fn run(self, mut wakes: mpsc::Receiver<Wake>) {
        while let Some(Wake { request_id, blob }) = wakes.recv().await {
            let started = Instant::now();
            let (via, (result, status)) = match blob {
                Some(blob) => ("frame", (self.store(&request_id, &blob), None)),
                None => ("get", self.fetch(&request_id).await),
            };
            let ms = u64::try_from(started.elapsed().as_millis()).ok();
            self.trace.file.write(
                self.trace.clock.now(),
                &DecidedLine {
                    event: "socket-decided",
                    request_id: &request_id,
                    via,
                    result,
                    status,
                    ms,
                },
            );
        }
    }

    /// Put a still-sealed answer in the store: the hold that takes it opens and checks it as it would the
    /// worker's or the LAN's.
    fn store(&self, request_id: &str, blob: &str) -> &'static str {
        match self.answers.put(request_id, blob, self.trace.clock.now()) {
            PutOutcome::Stored => "stored",
            PutOutcome::Duplicate => "already",
        }
    }

    /// The hold's own `GET /v1/cc/decision/<id>` (same auth, same 2 s ceiling); an `answered` record's blob
    /// goes into the store ([`Decided::store`]).
    async fn fetch(&self, request_id: &str) -> (&'static str, Option<u16>) {
        let now = self.trace.clock.now();
        if self.answers.peek(request_id, now).is_some() {
            return ("already", None);
        }
        let request = relay::decision_poll_request(
            &self.url,
            Auth {
                pairing_id: &self.pairing_id,
                pc_secret: &self.pc_secret,
            },
            &PluginVersion::current(),
            request_id,
            POLL_TIMEOUT,
        );
        let response = match self.relay.send(&request).await {
            Ok(response) => response,
            Err(RelayError::Timeout) => return ("timeout", None),
            Err(_) => return ("network", None),
        };
        let status = Some(response.status);
        let reply = (200..300)
            .contains(&response.status)
            .then(|| parse_poll_reply(&response.body_text()))
            .flatten();
        let Some(PollReply::Data {
            status: Some(state),
            answer_blob: Some(blob),
        }) = reply
        else {
            return ("pending", status);
        };
        if state != "answered" || blob.is_empty() {
            return ("pending", status);
        }
        (self.store(request_id, &blob), status)
    }
}

/// `{"t":"pong","blob":"<sealed>"}`: the same sealed blob `POST /v1/cc/pong` carries.
fn pong_frame(blob: &str) -> String {
    #[derive(Serialize)]
    struct Pong<'a> {
        t: &'static str,
        blob: &'a str,
    }
    serde_json::to_string(&Pong { t: "pong", blob }).unwrap_or_default()
}

/// `{"t":"ack","ids":[…]}`.
fn ack_frame(ids: &[String]) -> String {
    #[derive(Serialize)]
    struct Ack<'a> {
        t: &'static str,
        ids: &'a [String],
    }
    serde_json::to_string(&Ack { t: "ack", ids }).unwrap_or_default()
}

/// The close frame's status code (its first two bytes), if it carried one.
fn close_code(payload: &[u8]) -> Option<u16> {
    match payload {
        [a, b, ..] => Some(u16::from_be_bytes([*a, *b])),
        _ => None,
    }
}

/// One masked client frame. No randomness for the mask is a write failure (the socket reconnects).
async fn send<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mask = random_bytes::<4>().map_err(|_| std::io::Error::other("no randomness"))?;
    writer
        .write_all(&encode_client_frame(opcode, payload, mask))
        .await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_one_second_to_the_cap_inside_its_upper_half() {
        assert_eq!(backoff(0, 255), BACKOFF_MIN);
        assert_eq!(backoff(0, 0), BACKOFF_MIN / 2);
        assert_eq!(backoff(1, 255), Duration::from_secs(2));
        assert_eq!(backoff(5, 255), Duration::from_secs(32));
        for failures in [6, 7, 31, 32, u32::MAX] {
            assert_eq!(backoff(failures, 255), BACKOFF_MAX, "{failures}");
            assert!(backoff(failures, 0) >= BACKOFF_MAX / 2, "{failures}");
        }
    }

    #[test]
    fn the_ack_names_exactly_the_ids_taken() {
        assert_eq!(
            ack_frame(&["a".to_owned(), "b\"".to_owned()]),
            r#"{"t":"ack","ids":["a","b\""]}"#
        );
    }

    #[test]
    fn a_full_loop_queue_leaves_the_rest_unacked() {
        let (tx, mut rx) = mpsc::channel(1);
        let cmd = |id: &str| SealedCommand {
            id: id.to_owned(),
            blob: "B".to_owned(),
        };
        assert_eq!(
            hand_over(vec![cmd("1"), cmd("2")], &tx),
            vec!["1".to_owned()]
        );
        assert_eq!(rx.try_recv().map(|c| c.id), Ok("1".to_owned()));
    }

    #[test]
    fn close_codes() {
        assert_eq!(close_code(&[0x11, 0x33, b'x']), Some(4403));
        assert_eq!(close_code(&[]), None);
        assert_eq!(close_code(&[1]), None);
    }

    /// The whole exchange over an in-memory pipe standing in for the upgraded connection: a push is
    /// handed to the loop and acked, the keepalive goes out on time, and a revoked close ends the socket.
    #[tokio::test(start_paused = true)]
    async fn push_is_handed_over_and_acked_then_keepalive_then_close() {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let (tx, mut rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let (ready, _outgoing) = watch::channel(None);
        let (decided_tx, _decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
        let task = tokio::spawn(async move { serve(client, &tx, &ready, &decided_tx).await });
        let push = br#"{"t":"cmds","commands":[{"id":"c1","blob":"QQ=="},{"id":"","blob":"x"}]}"#;
        server
            .write_all(&server_frame(OP_TEXT, push))
            .await
            .unwrap();
        assert_eq!(next_text(&mut server).await, r#"{"t":"ack","ids":["c1"]}"#);
        assert_eq!(rx.recv().await.map(|c| c.id), Some("c1".to_owned()));
        tokio::time::advance(KEEPALIVE).await;
        assert_eq!(next_text(&mut server).await, PING_FRAME);
        server
            .write_all(&server_frame(OP_CLOSE, &4410_u16.to_be_bytes()))
            .await
            .unwrap();
        assert_eq!(task.await.unwrap(), End::Closed(Some(4410)));
    }

    /// The socket pong: nothing may be written before the relay's hello (an older relay would drop it and
    /// the phone's ping would be lost); after it, a queued pong goes out as `{"t":"pong","blob"}`; when the
    /// socket ends the sender is gone with it.
    #[tokio::test(start_paused = true)]
    async fn pongs_go_out_only_after_the_relays_hello() {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let (tx, _rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let (ready, outgoing) = watch::channel(None);
        let (decided_tx, _decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
        let task = tokio::spawn(async move {
            let end = serve(client, &tx, &ready, &decided_tx).await;
            ready.send_replace(None);
            end
        });
        tokio::task::yield_now().await;
        assert!(outgoing.borrow().is_none());
        server
            .write_all(&server_frame(OP_TEXT, br#"{"t":"hello","pong":1}"#))
            .await
            .unwrap();
        let mut seen = outgoing.clone();
        seen.wait_for(Option::is_some).await.unwrap();
        let sent = outgoing
            .borrow()
            .as_ref()
            .is_some_and(|tx| tx.try_send(pong_frame("S3AL")).is_ok());
        assert!(sent);
        assert_eq!(
            next_text(&mut server).await,
            r#"{"t":"pong","blob":"S3AL"}"#
        );
        server
            .write_all(&server_frame(OP_CLOSE, &1000_u16.to_be_bytes()))
            .await
            .unwrap();
        assert_eq!(task.await.unwrap(), End::Closed(Some(1000)));
        assert!(outgoing.borrow().is_none());
    }

    #[test]
    fn only_a_hello_naming_pong_1_enables_the_socket_pong() {
        let v = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        assert!(is_hello_with_pong(&v(r#"{"t":"hello","pong":1}"#)));
        for other in [
            r#"{"t":"hello"}"#,
            r#"{"t":"hello","pong":true}"#,
            r#"{"t":"cmds","pong":1}"#,
            r#"{"t":"pong"}"#,
        ] {
            assert!(!is_hello_with_pong(&v(other)), "{other}");
        }
    }

    /// `decided` names a record to re-read: it goes to the fetcher with the sealed blob when the frame
    /// carries a usable one (none, empty, not a string or over the ceiling = fetch it), and nothing is
    /// written back (no ack). A bad id and a frame this build does not know are ignored, and the socket
    /// stays up.
    #[tokio::test(start_paused = true)]
    async fn a_decided_frame_wakes_the_fetcher_and_unknown_frames_are_ignored() {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let (tx, _rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let (ready, _outgoing) = watch::channel(None);
        let (decided_tx, mut decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
        let task = tokio::spawn(async move { serve(client, &tx, &ready, &decided_tx).await });
        for frame in [
            r#"{"t":"later","x":1}"#,
            r#"{"t":"decided","requestId":"a/b","blob":"S3AL"}"#,
            r#"{"t":"decided"}"#,
            r#"{"t":"decided","requestId":"r-1_A"}"#,
            r#"{"t":"decided","requestId":"r-2","blob":"S3AL"}"#,
            r#"{"t":"decided","requestId":"r-3","blob":""}"#,
            r#"{"t":"decided","requestId":"r-4","blob":7}"#,
        ] {
            server
                .write_all(&server_frame(OP_TEXT, frame.as_bytes()))
                .await
                .unwrap();
        }
        let wake = |id: &str, blob: Option<&str>| Wake {
            request_id: id.to_owned(),
            blob: blob.map(str::to_owned),
        };
        for want in [
            wake("r-1_A", None),
            wake("r-2", Some("S3AL")),
            wake("r-3", None),
            wake("r-4", None),
        ] {
            assert_eq!(decided_rx.recv().await, Some(want));
        }
        assert!(decided_rx.try_recv().is_err());
        tokio::time::advance(KEEPALIVE).await;
        assert_eq!(next_text(&mut server).await, PING_FRAME);
        server
            .write_all(&server_frame(OP_CLOSE, &1000_u16.to_be_bytes()))
            .await
            .unwrap();
        assert_eq!(task.await.unwrap(), End::Closed(Some(1000)));
    }

    /// The blob ceiling is the worker's 3072 UTF-16 units, as on the LAN: one over means "GET it".
    #[test]
    fn a_decided_blob_over_the_ceiling_falls_back_to_the_get() {
        let frame =
            |blob: &str| serde_json::json!({"t": "decided", "requestId": "r1", "blob": blob});
        let at_cap = "A".repeat(LAN_ANSWER_BLOB_MAX_CHARS);
        let over = "A".repeat(LAN_ANSWER_BLOB_MAX_CHARS + 1);
        assert_eq!(
            decided_wake(&frame(&at_cap)).and_then(|w| w.blob),
            Some(at_cap)
        );
        assert_eq!(decided_wake(&frame(&over)).map(|w| w.blob), Some(None));
    }

    /// NOM-297: a `decided` frame that carries the sealed blob lands it in the answer store with no
    /// network at all. The decision GET it used to make cost a whole extra round trip after the frame
    /// (0.8–1.6 s on a cellular + VPN path). The relay here is a listener that is never answered: before
    /// the fix the wake-up's GET connected and hung there, so the store stayed empty; now no connection is
    /// ever made.
    #[tokio::test]
    async fn a_decided_frame_with_its_blob_is_stored_without_a_fetch() {
        let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        relay.set_nonblocking(true).unwrap();
        let url = format!("http://{}", relay.local_addr().unwrap());
        let dir = crate::base::fsx::testdir::TestDir::new("cmd-socket-decided");
        let trace_path = dir.path().join("session-trace.log");
        let answers = AnswerStore::new(120_000, 8);
        let decided = Decided {
            relay: RelayClient::new().unwrap(),
            url,
            pairing_id: PairingId::parse("0123456789abcdef0123456789abcdef").unwrap(),
            pc_secret: PcSecret::new("pc-secret"),
            answers: answers.share(),
            trace: SocketTrace::new(TraceFile::new(trace_path.clone()), Clock::real()),
        };
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let (tx, _rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let (ready, _outgoing) = watch::channel(None);
        let (decided_tx, decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
        let socket = tokio::spawn(async move { serve(client, &tx, &ready, &decided_tx).await });
        let fetcher = tokio::spawn(decided.run(decided_rx));
        let mut arrived = answers.waiter("r-1_A", Clock::real().now());
        server
            .write_all(&server_frame(
                OP_TEXT,
                br#"{"t":"decided","requestId":"r-1_A","blob":"S3ALED"}"#,
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), arrived.arrived())
            .await
            .expect("the frame's blob reaches the store");
        let stored = answers.peek("r-1_A", Clock::real().now()).unwrap();
        assert_eq!(stored.answer_blob, "S3ALED");
        assert_eq!(
            relay.accept().map_err(|e| e.kind()).err(),
            Some(std::io::ErrorKind::WouldBlock),
            "no request went to the relay"
        );
        let line = std::fs::read_to_string(&trace_path).unwrap();
        assert!(
            line.contains(r#""via":"frame","result":"stored""#),
            "{line}"
        );
        assert!(!line.contains("S3ALED"), "the trace never carries the blob");
        socket.abort();
        fetcher.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_keepalive_drops_the_socket() {
        let (client, _server) = tokio::io::duplex(64 * 1024);
        let (tx, _rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let (ready, _outgoing) = watch::channel(None);
        let (decided_tx, _decided_rx) = mpsc::channel(DECIDED_QUEUE_MAX);
        let task = tokio::spawn(async move { serve(client, &tx, &ready, &decided_tx).await });
        tokio::time::advance(KEEPALIVE + PONG_WAIT + Duration::from_millis(1)).await;
        assert_eq!(task.await.unwrap(), End::Dropped("keepalive"));
    }

    fn server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x80 | opcode, u8::try_from(payload.len()).unwrap()];
        frame.extend_from_slice(payload);
        frame
    }

    /// The client's next masked text frame, read off the server end.
    async fn next_text(server: &mut tokio::io::DuplexStream) -> String {
        let mut head = [0_u8; 2];
        server.read_exact(&mut head).await.unwrap();
        assert_eq!(head[0], 0x80 | OP_TEXT);
        let mut mask = [0_u8; 4];
        server.read_exact(&mut mask).await.unwrap();
        let mut body = vec![0_u8; usize::from(head[1] & 0x7f)];
        server.read_exact(&mut body).await.unwrap();
        let plain: Vec<u8> = body
            .iter()
            .zip(mask.iter().cycle())
            .map(|(b, m)| b ^ m)
            .collect();
        String::from_utf8(plain).unwrap()
    }
}
