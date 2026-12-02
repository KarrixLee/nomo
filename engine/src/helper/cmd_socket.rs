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

use std::time::Duration;

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::base::clock::Clock;
use crate::base::config::{Config, PairingId};
use crate::base::trace::TraceFile;
use crate::base::version::PluginVersion;
use crate::codex_bridge::transport::{Decoded, Decoder, encode_client_frame};
use crate::crypto::random_bytes;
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
const OP_TEXT: u8 = 0x1;
const OP_CLOSE: u8 = 0x8;
const OP_PONG: u8 = 0xa;

/// The socket's owner on the helper's loop: [`CmdSocket::sync`] each cycle with the config the socket may
/// use (`None` = closed: unpaired, or the pairing is on the free tier), [`CmdSocket::stop`] on exit.
#[derive(Debug)]
pub struct CmdSocket {
    relay: RelayClient,
    sink: mpsc::Sender<SealedCommand>,
    trace: SocketTrace,
    running: Option<Running>,
}

/// The task for one pairing. Its key is what a re-pair changes; anything else keeps the socket.
#[derive(Debug)]
struct Running {
    pairing: PairingId,
    url: String,
    task: JoinHandle<()>,
}

impl CmdSocket {
    pub fn new(relay: RelayClient, sink: mpsc::Sender<SealedCommand>, trace: SocketTrace) -> Self {
        CmdSocket {
            relay,
            sink,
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
        let task = tokio::spawn(keep_open(
            self.relay.clone(),
            request,
            self.sink.clone(),
            self.trace.clone(),
        ));
        self.running = Some(Running {
            pairing: config.pairing_id.clone(),
            url: config.url.clone(),
            task,
        });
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

/// `{event:"cmd-socket", result, status?, code?, why?, ms?}`: status/code/why/delay only, never a header,
/// a frame or a blob.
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

/// The task: connect, serve until it ends, back off, again. Never returns except by abort.
async fn keep_open(
    relay: RelayClient,
    request: relay::Request,
    sink: mpsc::Sender<SealedCommand>,
    trace: SocketTrace,
) {
    let mut failures: u32 = 0;
    loop {
        let mut line = SocketLine::of("backoff");
        match relay.open_websocket(&request).await {
            Ok(Upgrade::Open(stream)) => {
                trace.write(&SocketLine::of("open"));
                let opened = Instant::now();
                let end = serve(stream, &sink).await;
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

/// Read frames, hand every pushed command to the loop and ack the ones it took, keep the socket alive.
async fn serve<S: AsyncRead + AsyncWrite>(stream: S, sink: &mpsc::Sender<SealedCommand>) -> End {
    let (mut reader, mut writer) = tokio::io::split(stream);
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
        let task = tokio::spawn(async move { serve(client, &tx).await });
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

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_keepalive_drops_the_socket() {
        let (client, _server) = tokio::io::duplex(64 * 1024);
        let (tx, _rx) = mpsc::channel(SOCKET_COMMAND_QUEUE_MAX);
        let task = tokio::spawn(async move { serve(client, &tx).await });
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
