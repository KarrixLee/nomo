//! The WebSocket the bridge speaks over `codex app-server proxy`'s stdio (`codex-proxy-transport.ts`,
//! HD-105..110).
//!
//! `codex app-server proxy` does not speak JSONL: it exposes one raw connection to the app-server's unix
//! control socket on stdin/stdout, HTTP Upgrade and WebSocket framing included. The framing is ours, not a
//! library's, because the caps and the error TEXTS are a contract: every error below is traced verbatim
//! (`{event:"bridge", msg}`), and the supervisor substring-matches [`CODEX_PROXY_STDOUT_ENDED`].
//!
//! Layers, from pure to process:
//! - [`Decoder`]: bytes in, handshake/frames out. Pure and synchronous (the fuzz target drives it).
//! - [`connect`]: one connection over any `AsyncRead`/`AsyncWrite` pair (tests use `tokio::io::duplex`).
//!   It resolves once the upgrade is accepted and hands back a [`Link`]; a task keeps the connection.
//! - [`open_codex_proxy`]: the thin child-process part (spawn, exit, SIGTERM). One child per connect.

use std::future::Future;
use std::pin::pin;

use serde_json::Value;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::base::json::from_json_text;
use crate::base::jsstr::{is_js_whitespace, js_trim};
use crate::crypto::{b64, random_bytes};

/// The transport failure that means THE SHARED DAEMON IS GONE, rather than "this connection had a bad
/// day": `codex app-server proxy` closed its stdout without the transport asking it to. proxy does one
/// thing, relay the app-server's control socket, so its stream ending unbidden means it could not reach
/// (or lost) that socket. The supervisor matches on it to conclude "daemon down" and arm the
/// cooldown-gated restart: in the 2026-08-09 outage this exact error arrived 240 times in five hours and
/// nothing anywhere drew that conclusion. A whole-message constant, so the match is a substring test
/// against the text actually produced, not a pattern re-guessing the wording.
pub const CODEX_PROXY_STDOUT_ENDED: &str = "Codex app-server proxy stdout ended";

/// JSON-RPC messages should be far smaller than 1 MiB; the cap on a message in either direction.
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;
/// The cap on the HTTP upgrade response.
pub const MAX_HANDSHAKE_BYTES: usize = 16 << 10;
/// Largest unmasked server frame header: 2 bytes + an 8-byte extended length.
const MAX_FRAME_HEADER_BYTES: usize = 10;
const WEBSOCKET_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// How much of the proxy's stderr rides on its exit error (UTF-16 units, `slice(-4096)`).
const STDERR_TAIL_UNITS: usize = 4096;
const READ_CHUNK: usize = 64 * 1024;

/// Why a connection could not open or ended. Each `Display` is the exact TypeScript error text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// Node's spawn error text, `spawn codex ENOENT`.
    #[error("{0}")]
    Spawn(String),
    #[error("Could not create websocket key")]
    Random,
    #[error("Codex app-server websocket upgrade failed: {0}")]
    UpgradeStatus(String),
    #[error("Codex app-server returned an invalid websocket upgrade response")]
    UpgradeHeaders,
    #[error("Codex app-server returned an invalid Sec-WebSocket-Accept header")]
    UpgradeAccept,
    #[error("Codex websocket handshake exceeded its limit")]
    HandshakeTooLarge,
    #[error("Codex proxy transport receive buffer exceeded its limit")]
    ReceiveBufferFull,
    #[error("Unsupported websocket extension bits")]
    ExtensionBits,
    #[error("Codex app-server sent a masked websocket frame")]
    MaskedFrame,
    #[error("Websocket frame exceeds transport limit")]
    FrameTooLarge,
    #[error("Invalid websocket control frame")]
    BadControlFrame,
    #[error("Unexpected websocket continuation frame")]
    UnexpectedContinuation,
    #[error("New websocket data frame before fragmented message finished")]
    InterleavedData,
    #[error("Codex app-server sent an unsupported binary websocket frame")]
    BinaryFrame,
    #[error("Invalid websocket close payload")]
    BadClosePayload,
    #[error("Unsupported websocket opcode {0}")]
    UnknownOpcode(u8),
    #[error("Websocket message exceeds transport limit")]
    MessageTooLarge,
    #[error("Codex app-server sent invalid UTF-8")]
    InvalidUtf8,
    #[error("Codex app-server sent invalid JSON")]
    InvalidJson,
    #[error("Codex proxy transport is not open")]
    NotOpen,
    #[error("Codex RPC message exceeds transport limit")]
    OutboundTooLarge,
    #[error("Codex proxy transport is closed")]
    Closed,
    /// A stdio stream failed: Node's `write EPIPE` / `read ECONNRESET`.
    #[error("{0}")]
    Stream(String),
    #[error("Codex app-server proxy stdout ended")]
    StdoutEnded,
    /// `code N` or `signal S`, then `: <stderr tail>` when there is one.
    #[error("Codex app-server proxy exited with {0}")]
    Exited(String),
    #[error("Codex proxy transport closed during websocket upgrade")]
    ClosedDuringUpgrade,
    /// The open (spawn + websocket upgrade) ran past its bound (NOM-265).
    #[error("Codex app-server proxy did not answer the websocket upgrade in time")]
    UpgradeTimeout,
}

// ---- the pure decoder --------------------------------------------------------------------------------

/// What the decoder found in the bytes so far.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// The 101 response was valid: the connection is open.
    Upgraded,
    /// One whole text message, strict UTF-8, parsed the way `JSON.parse` parses.
    Message(Value),
    /// Answer with a masked pong carrying the same payload.
    Ping(Vec<u8>),
    /// Echo it once, then finish.
    Close(Vec<u8>),
}

/// The inbound half of one connection: the upgrade response, then server frames.
#[derive(Debug)]
pub struct Decoder {
    buf: Vec<u8>,
    upgraded: bool,
    /// The `Sec-WebSocket-Accept` the server must answer with.
    accept: String,
    /// A fragmented text message being reassembled.
    fragments: Option<Vec<u8>>,
}

impl Decoder {
    /// A decoder for a handshake sent with `key_b64` as its `Sec-WebSocket-Key`.
    pub fn new(key_b64: &str) -> Self {
        Self {
            buf: Vec::new(),
            upgraded: false,
            accept: websocket_accept(key_b64),
            fragments: None,
        }
    }

    /// A decoder for a connection whose upgrade an HTTP client already accepted (the relay's command
    /// socket, `helper/cmd_socket.rs`: reqwest checked the 101 and the accept key): frames only.
    pub fn after_upgrade() -> Self {
        Self {
            buf: Vec::new(),
            upgraded: true,
            accept: String::new(),
            fragments: None,
        }
    }

    pub fn upgraded(&self) -> bool {
        self.upgraded
    }

    /// Feed one chunk. Events found before an error are in `out` (TypeScript delivered them as it went);
    /// an error means the connection must finish.
    ///
    /// # Errors
    ///
    /// The protocol violation, with its exact text.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<Decoded>) -> Result<(), TransportError> {
        // Symmetric with send(), which bounds the PAYLOAD at the cap: a legal maximum-size message also
        // carries its frame header, and counting that against the same number would tear down the
        // connection on a message we would happily have sent ourselves.
        let limit = if self.upgraded {
            MAX_MESSAGE_BYTES + MAX_FRAME_HEADER_BYTES
        } else {
            MAX_HANDSHAKE_BYTES + MAX_MESSAGE_BYTES + MAX_FRAME_HEADER_BYTES
        };
        if self.buf.len() + chunk.len() > limit {
            return Err(TransportError::ReceiveBufferFull);
        }
        self.buf.extend_from_slice(chunk);
        if !self.upgraded && !self.consume_handshake(out)? {
            return Ok(());
        }
        self.consume_frames(out)
    }

    fn consume_handshake(&mut self, out: &mut Vec<Decoded>) -> Result<bool, TransportError> {
        let Some(boundary) = find(&self.buf, b"\r\n\r\n") else {
            if self.buf.len() > MAX_HANDSHAKE_BYTES {
                return Err(TransportError::HandshakeTooLarge);
            }
            return Ok(false);
        };
        let end = boundary + 4;
        if end > MAX_HANDSHAKE_BYTES {
            return Err(TransportError::HandshakeTooLarge);
        }
        parse_upgrade_response(self.buf.get(..end).unwrap_or_default(), &self.accept)?;
        self.buf.drain(..end);
        self.upgraded = true;
        out.push(Decoded::Upgraded);
        Ok(true)
    }

    fn consume_frames(&mut self, out: &mut Vec<Decoded>) -> Result<(), TransportError> {
        let mut pos = 0;
        let result = loop {
            match self.next_frame(pos) {
                Ok(Some((fin, opcode, start, end))) => {
                    let payload = self.buf.get(start..end).unwrap_or_default().to_vec();
                    pos = end;
                    if let Err(e) = self.on_frame(fin, opcode, payload, out) {
                        break Err(e);
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        // One compaction per chunk, so a chunk of many small frames costs one copy, not one per frame.
        self.buf.drain(..pos);
        result
    }

    /// The frame starting at `pos`: `(fin, opcode, payload start, payload end)`, `None` until complete.
    fn next_frame(&self, pos: usize) -> Result<Option<(bool, u8, usize, usize)>, TransportError> {
        let rest = self.buf.get(pos..).unwrap_or_default();
        let (Some(&first), Some(&second)) = (rest.first(), rest.get(1)) else {
            return Ok(None);
        };
        let fin = first & 0x80 != 0;
        let opcode = first & 0x0f;
        if first & 0x70 != 0 {
            return Err(TransportError::ExtensionBits);
        }
        if second & 0x80 != 0 {
            return Err(TransportError::MaskedFrame);
        }
        let (length, offset) = match second & 0x7f {
            126 => {
                let Some(&[a, b]) = rest.get(2..4).and_then(|s| <&[u8; 2]>::try_from(s).ok())
                else {
                    return Ok(None);
                };
                (u64::from(u16::from_be_bytes([a, b])), 4)
            }
            127 => {
                let Some(bytes) = rest.get(2..10).and_then(|s| <[u8; 8]>::try_from(s).ok()) else {
                    return Ok(None);
                };
                (u64::from_be_bytes(bytes), 10)
            }
            short => (u64::from(short), 2),
        };
        let length = usize::try_from(length)
            .ok()
            .filter(|n| *n <= MAX_MESSAGE_BYTES)
            .ok_or(TransportError::FrameTooLarge)?;
        if opcode >= 0x8 && (!fin || length > 125) {
            return Err(TransportError::BadControlFrame);
        }
        if rest.len() < offset + length {
            return Ok(None);
        }
        Ok(Some((fin, opcode, pos + offset, pos + offset + length)))
    }

    fn on_frame(
        &mut self,
        fin: bool,
        opcode: u8,
        payload: Vec<u8>,
        out: &mut Vec<Decoded>,
    ) -> Result<(), TransportError> {
        match opcode {
            0x0 => {
                let Some(fragments) = self.fragments.as_mut() else {
                    return Err(TransportError::UnexpectedContinuation);
                };
                append_fragment(fragments, &payload)?;
                if fin {
                    let whole = self.fragments.take().unwrap_or_default();
                    out.push(deliver_text(&whole)?);
                }
            }
            0x1 => {
                if self.fragments.is_some() {
                    return Err(TransportError::InterleavedData);
                }
                if fin {
                    out.push(deliver_text(&payload)?);
                } else {
                    let mut fragments = Vec::new();
                    append_fragment(&mut fragments, &payload)?;
                    self.fragments = Some(fragments);
                }
            }
            0x2 => return Err(TransportError::BinaryFrame),
            0x8 => {
                if payload.len() == 1 {
                    return Err(TransportError::BadClosePayload);
                }
                out.push(Decoded::Close(payload));
            }
            0x9 => out.push(Decoded::Ping(payload)),
            0xa => {}
            other => return Err(TransportError::UnknownOpcode(other)),
        }
        Ok(())
    }
}

fn append_fragment(fragments: &mut Vec<u8>, payload: &[u8]) -> Result<(), TransportError> {
    if fragments.len() + payload.len() > MAX_MESSAGE_BYTES {
        return Err(TransportError::MessageTooLarge);
    }
    fragments.extend_from_slice(payload);
    Ok(())
}

/// Strict UTF-8 (a leading BOM is dropped, as `TextDecoder` does), then `JSON.parse`.
fn deliver_text(payload: &[u8]) -> Result<Decoded, TransportError> {
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(TransportError::MessageTooLarge);
    }
    let text = std::str::from_utf8(payload).map_err(|_| TransportError::InvalidUtf8)?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut scratch = None;
    from_json_text::<Value>(text, &mut scratch)
        .map(Decoded::Message)
        .ok_or(TransportError::InvalidJson)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// `base64(sha1(key + GUID))` (RFC 6455).
pub fn websocket_accept(key_b64: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key_b64.as_bytes());
    hasher.update(WEBSOCKET_GUID.as_bytes());
    b64::encode_std(&hasher.finalize())
}

/// Validate the 101 response (`parseUpgradeResponse`): status line `HTTP/1.[01] 101`, an `upgrade` header
/// with a `websocket` token, a `connection` header with an `upgrade` token (comma tokens, case-insensitive)
/// and the exact accept value.
///
/// # Errors
///
/// The exact TypeScript failure.
pub fn parse_upgrade_response(raw: &[u8], accept: &str) -> Result<(), TransportError> {
    // latin1, as `Buffer#toString("latin1")`: every byte is one character.
    let text: String = raw.iter().map(|&b| char::from(b)).collect();
    let mut lines = text.split("\r\n");
    let status = lines.next().unwrap_or("");
    if !status_line_ok(status) {
        let shown = if status.is_empty() {
            "empty response"
        } else {
            status
        };
        return Err(TransportError::UpgradeStatus(shown.to_owned()));
    }
    let mut upgrade_ok = false;
    let mut connection_ok = false;
    let mut accept_value: Option<&str> = None;
    for line in lines {
        let Some(colon) = line.find(':').filter(|c| *c > 0) else {
            continue;
        };
        let name = js_trim(line.get(..colon).unwrap_or("")).to_lowercase();
        let value = js_trim(line.get(colon + 1..).unwrap_or(""));
        let has_token = |token: &str| value.split(',').any(|v| js_trim(v).to_lowercase() == token);
        match name.as_str() {
            "upgrade" => upgrade_ok |= has_token("websocket"),
            "connection" => connection_ok |= has_token("upgrade"),
            "sec-websocket-accept" if accept_value.is_none() => accept_value = Some(value),
            _ => {}
        }
    }
    if !upgrade_ok || !connection_ok {
        return Err(TransportError::UpgradeHeaders);
    }
    if accept_value != Some(accept) {
        return Err(TransportError::UpgradeAccept);
    }
    Ok(())
}

/// `/^HTTP\/1\.[01] 101(?:\s|$)/i`.
fn status_line_ok(line: &str) -> bool {
    let Some(prefix) = line.get(..12) else {
        return false;
    };
    let lower = prefix.to_ascii_lowercase();
    if !(lower == "http/1.0 101" || lower == "http/1.1 101") {
        return false;
    }
    line.get(12..)
        .is_some_and(|rest| rest.chars().next().is_none_or(is_js_whitespace))
}

/// One masked client frame: FIN + opcode, 7/16/64-bit length, the mask, the masked payload.
pub fn encode_client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let len = payload.len();
    let mut frame = Vec::with_capacity(len + 14);
    frame.push(0x80 | opcode);
    if len < 126 {
        // `len < 126` fits a byte.
        frame.push(0x80 | u8::try_from(len).unwrap_or(0));
    } else if let Ok(short) = u16::try_from(len) {
        frame.push(0x80 | 0x7e);
        frame.extend_from_slice(&short.to_be_bytes());
    } else {
        frame.push(0x80 | 0x7f);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().zip(mask.iter().cycle()).map(|(b, m)| b ^ m));
    frame
}

/// The exact upgrade request.
pub fn upgrade_request(key_b64: &str) -> String {
    format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key_b64}\r\n\r\n"
    )
}

// ---- one connection ----------------------------------------------------------------------------------

/// What the client asks of an open connection.
#[derive(Debug)]
pub enum Outbound {
    /// One JSON-RPC message (already `JSON.stringify`'d); `done` gets the write's outcome.
    Text {
        json: String,
        done: oneshot::Sender<Result<(), TransportError>>,
    },
    /// `close()`: a close frame, then finish.
    Close,
}

/// What an open connection delivers.
#[derive(Debug)]
pub enum LinkEvent {
    Message(Value),
    /// The connection is over (`onClose(error?)`); `None` = a normal close.
    Closed(Option<TransportError>),
}

/// Inbound messages waiting for the client: a slow client stops the reader instead of growing memory.
const INBOUND_QUEUE: usize = 64;

/// An open connection, as the client holds it. Dropping it closes the connection.
#[derive(Debug)]
pub struct Link {
    pub tx: mpsc::UnboundedSender<Outbound>,
    pub rx: mpsc::Receiver<LinkEvent>,
}

/// How the process behind a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitInfo {
    Code(i32),
    Signal(i32),
    Unknown,
}

impl ExitInfo {
    fn describe(self) -> String {
        match self {
            ExitInfo::Code(code) => format!("code {code}"),
            ExitInfo::Signal(signal) => format!("signal {}", signal_name(signal)),
            ExitInfo::Unknown => "code unknown".to_owned(),
        }
    }
}

/// A write for the writer task.
struct WriteJob {
    bytes: Vec<u8>,
    done: Option<oneshot::Sender<Result<(), TransportError>>>,
}

/// The stdin writer: one task, so a large write never stops the reader (the proxy may be blocked writing
/// to us while we write to it). Ends stdin when every sender is gone (`child.stdin.end()`).
fn spawn_writer<W: AsyncWrite + Unpin + Send + 'static>(
    mut stdin: W,
) -> (
    mpsc::UnboundedSender<WriteJob>,
    oneshot::Receiver<TransportError>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<WriteJob>();
    let (fail_tx, fail_rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut fail_tx = Some(fail_tx);
        while let Some(job) = rx.recv().await {
            if fail_tx.is_none() {
                if let Some(done) = job.done {
                    let _ = done.send(Err(TransportError::Closed));
                }
                continue;
            }
            let result = match stdin.write_all(&job.bytes).await {
                Ok(()) => stdin.flush().await,
                Err(e) => Err(e),
            }
            .map_err(|e| TransportError::Stream(format!("write {}", errno_code(&e))));
            if let Err(e) = &result
                && let Some(fail) = fail_tx.take()
            {
                let _ = fail.send(e.clone());
            }
            if let Some(done) = job.done {
                let _ = done.send(result);
            }
        }
        // Every sender is gone: end stdin (a proxy then sees EOF and exits on its own).
        let _ = stdin.shutdown().await;
    });
    (tx, fail_rx)
}

fn random_mask() -> Option<[u8; 4]> {
    random_bytes::<4>().ok()
}

/// Open one connection over the given stdio: write the upgrade request, wait for a valid 101, and hand
/// back the [`Link`]. A task keeps the connection until either side ends it; `terminate` stops the process
/// behind it at the end (not called once `exit` has resolved: that pid may already be reused).
///
/// # Errors
///
/// Whatever ended the connection before the upgrade was accepted.
pub async fn connect<R, W, E, X>(
    stdout: R,
    stdin: W,
    stderr: Option<E>,
    exit: X,
    terminate: Box<dyn FnOnce() + Send>,
) -> Result<Link, TransportError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
    X: Future<Output = ExitInfo> + Send + 'static,
{
    let Ok(key) = random_bytes::<16>() else {
        terminate();
        return Err(TransportError::Random);
    };
    let key_b64 = b64::encode_std(&key);
    let (writer, writer_failed) = spawn_writer(stdin);
    let _ = writer.send(WriteJob {
        bytes: upgrade_request(&key_b64).into_bytes(),
        done: None,
    });
    let (open_tx, open_rx) = oneshot::channel();
    tokio::spawn(drive(Drive {
        stdout,
        stderr,
        exit,
        terminate,
        writer,
        writer_failed,
        decoder: Decoder::new(&key_b64),
        open_tx: Some(open_tx),
    }));
    open_rx.await.unwrap_or(Err(TransportError::Closed))
}

struct Drive<R, E, X> {
    stdout: R,
    stderr: Option<E>,
    exit: X,
    terminate: Box<dyn FnOnce() + Send>,
    writer: mpsc::UnboundedSender<WriteJob>,
    writer_failed: oneshot::Receiver<TransportError>,
    decoder: Decoder,
    open_tx: Option<oneshot::Sender<Result<Link, TransportError>>>,
}

/// The connection's one task: read stdout and stderr, watch the exit, carry the client's writes. Ends with
/// `finish` exactly once (TypeScript's `ended` latch is the end of this function).
#[expect(
    clippy::too_many_lines,
    reason = "one select over every source of the connection; split up, the single `finish` would be spread over helpers"
)]
async fn drive<R, E, X>(d: Drive<R, E, X>)
where
    R: AsyncRead + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
    X: Future<Output = ExitInfo> + Send + 'static,
{
    let Drive {
        mut stdout,
        mut stderr,
        exit,
        terminate,
        writer,
        mut writer_failed,
        mut decoder,
        mut open_tx,
    } = d;
    let mut exit = pin!(exit);
    let mut exited = false;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Outbound>();
    let (in_tx, in_rx) = mpsc::channel::<LinkEvent>(INBOUND_QUEUE);
    // Handed to the client at the upgrade.
    let mut link = Some(Link {
        tx: out_tx,
        rx: in_rx,
    });
    let mut closing = false;
    let mut close_echo: Option<oneshot::Receiver<Result<(), TransportError>>> = None;
    let mut stderr_tail = String::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut ebuf = vec![0u8; 4096];
    let mut events = Vec::new();
    let mut client_gone = false;

    let ended: Option<TransportError> = 'conn: loop {
        tokio::select! {
            biased;
            read = async { stderr.as_mut()?.read(&mut ebuf).await.ok() }, if stderr.is_some() => {
                match read {
                    Some(n) if n > 0 => push_stderr(&mut stderr_tail, ebuf.get(..n).unwrap_or_default()),
                    // stderr is diagnostic-only: its end or failure is not the connection's.
                    _ => stderr = None,
                }
            }
            read = stdout.read(&mut buf) => match read {
                // stdout's end wins over an exit that arrives with it, as in Node, whose stdout `end` reaches
                // the transport before the child's `exit` when a proxy dies with its stdout (BS-HD-54: the
                // daemon-down signal must be named even when the proxy crashes right after). A proxy that
                // exits while something else holds its stdout open is named by its exit (BS-HD-136); the
                // stdout read is polled before the exit in this biased select.
                Ok(0) => break Some(TransportError::StdoutEnded),
                Err(e) => break Some(TransportError::Stream(format!("read {}", errno_code(&e)))),
                Ok(n) => {
                    if closing {
                        continue;
                    }
                    events.clear();
                    let pushed = decoder.push(buf.get(..n).unwrap_or_default(), &mut events);
                    for event in events.drain(..) {
                        match event {
                            Decoded::Upgraded => {
                                let (Some(open), Some(l)) = (open_tx.take(), link.take()) else { continue };
                                if open.send(Ok(l)).is_err() {
                                    client_gone = true; // the opener gave up: nobody holds the link
                                    break 'conn None;
                                }
                            }
                            Decoded::Message(value) => {
                                if in_tx.send(LinkEvent::Message(value)).await.is_err() {
                                    client_gone = true;
                                    break 'conn None;
                                }
                            }
                            Decoded::Ping(payload) => {
                                // A failed pong write ends the connection through `writer_failed`.
                                if let Some(mask) = random_mask() {
                                    let _ = writer.send(WriteJob { bytes: encode_client_frame(0xa, &payload, mask), done: None });
                                }
                            }
                            Decoded::Close(payload) => {
                                if !closing {
                                    closing = true;
                                    close_echo = Some(write_frame(&writer, 0x8, &payload));
                                }
                            }
                        }
                    }
                    if let Err(e) = pushed {
                        break Some(e);
                    }
                }
            },
            info = &mut exit, if !exited => {
                exited = true;
                break Some(exit_error(info, &stderr_tail));
            }
            // Disabled once the client dropped its link: a closed channel answers `None` at once on
            // every poll, and in this biased select that arm would spin ahead of the close-echo arm
            // forever (the proxy child was never stopped; BS-WDB-51/-64).
            cmd = out_rx.recv(), if link.is_none() && !client_gone => match cmd {
                Some(Outbound::Text { json, done }) => {
                    if closing {
                        let _ = done.send(Err(TransportError::NotOpen));
                    } else if json.len() > MAX_MESSAGE_BYTES {
                        let _ = done.send(Err(TransportError::OutboundTooLarge));
                    } else if let Some(mask) = random_mask() {
                        let _ = writer.send(WriteJob { bytes: encode_client_frame(0x1, json.as_bytes(), mask), done: Some(done) });
                    } else {
                        let _ = done.send(Err(TransportError::Random));
                    }
                }
                // close(), or the client dropped the link.
                Some(Outbound::Close) | None => {
                    if cmd.is_none() {
                        client_gone = true;
                    }
                    if !closing {
                        closing = true;
                        close_echo = Some(write_frame(&writer, 0x8, &[]));
                    }
                }
            },
            () = async { if let Some(rx) = close_echo.as_mut() { let _ = rx.await; } }, if close_echo.is_some() => break None,
            failed = &mut writer_failed => match failed {
                Ok(e) => break Some(e),
                Err(_) => break Some(TransportError::Closed),
            },
            () = async { if let Some(open) = open_tx.as_mut() { open.closed().await } }, if open_tx.is_some() => {
                client_gone = true; // abandoned during the upgrade
                break None;
            }
        }
    };
    // finish(): end stdin (dropping the writer's sender), stop the process, report once.
    drop(writer);
    if !exited {
        terminate();
    }
    if let Some(open) = open_tx {
        let _ = open.send(Err(ended.unwrap_or(TransportError::ClosedDuringUpgrade)));
    } else if !client_gone {
        // Never blocks for long: the queue drains as the client reads, and a dropped client errors out.
        let _ = in_tx.send(LinkEvent::Closed(ended)).await;
    }
}

fn write_frame(
    writer: &mpsc::UnboundedSender<WriteJob>,
    opcode: u8,
    payload: &[u8],
) -> oneshot::Receiver<Result<(), TransportError>> {
    let (done, rx) = oneshot::channel();
    if let Some(mask) = random_mask() {
        let _ = writer.send(WriteJob {
            bytes: encode_client_frame(opcode, payload, mask),
            done: Some(done),
        });
    } else {
        let _ = done.send(Err(TransportError::Random));
    }
    rx
}

fn exit_error(info: ExitInfo, stderr_tail: &str) -> TransportError {
    let suffix = js_trim(stderr_tail);
    let detail = info.describe();
    TransportError::Exited(if suffix.is_empty() {
        detail
    } else {
        format!("{detail}: {suffix}")
    })
}

/// `(tail + chunk.toString("utf8")).slice(-4096)`: the LAST 4096 UTF-16 units. A surrogate pair cut by
/// the slice keeps a U+FFFD for its missing half (plan D1).
fn push_stderr(tail: &mut String, chunk: &[u8]) {
    tail.push_str(&String::from_utf8_lossy(chunk));
    let mut units = 0;
    let mut start = tail.len();
    let mut split_pair = false;
    for (index, c) in tail.char_indices().rev() {
        let width = c.len_utf16();
        if units + width > STDERR_TAIL_UNITS {
            split_pair = units < STDERR_TAIL_UNITS;
            break;
        }
        units += width;
        start = index;
    }
    if start == 0 {
        return;
    }
    let kept = tail.split_off(start);
    *tail = if split_pair {
        format!("\u{FFFD}{kept}")
    } else {
        kept
    };
}

/// libuv's error name for an I/O error (`ENOENT`), as Node puts it in `spawn codex ENOENT`.
#[cfg(unix)]
fn errno_code(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(libc::ENOENT) => "ENOENT",
        Some(libc::EACCES) => "EACCES",
        Some(libc::EPERM) => "EPERM",
        Some(libc::ENOEXEC) => "ENOEXEC",
        Some(libc::ENOTDIR) => "ENOTDIR",
        Some(libc::EISDIR) => "EISDIR",
        Some(libc::E2BIG) => "E2BIG",
        Some(libc::ENOMEM) => "ENOMEM",
        Some(libc::EAGAIN) => "EAGAIN",
        Some(libc::EMFILE) => "EMFILE",
        Some(libc::ENFILE) => "ENFILE",
        Some(libc::ELOOP) => "ELOOP",
        Some(libc::ENAMETOOLONG) => "ENAMETOOLONG",
        Some(libc::ETXTBSY) => "ETXTBSY",
        Some(libc::EPIPE) => "EPIPE",
        Some(libc::ECONNRESET) => "ECONNRESET",
        Some(libc::EBADF) => "EBADF",
        Some(libc::EIO) => "EIO",
        _ if e.kind() == std::io::ErrorKind::BrokenPipe => "EPIPE",
        _ => "UNKNOWN",
    }
}

/// [`errno_code`] on Windows, where `raw_os_error` is a Win32 code (not an errno): named from the error kind.
#[cfg(windows)]
fn errno_code(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::BrokenPipe => "EPIPE",
        std::io::ErrorKind::ConnectionReset => "ECONNRESET",
        _ => "UNKNOWN",
    }
}

/// Windows has no signals (and never makes an [`ExitInfo::Signal`]): the number as is.
#[cfg(windows)]
fn signal_name(signal: i32) -> String {
    signal.to_string()
}

/// The signal's name as Node reports it (`SIGTERM`).
#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    let name = match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        _ => return signal.to_string(),
    };
    name.to_owned()
}

// ---- the child ---------------------------------------------------------------------------------------

/// Spawn `codex app-server proxy` (PATH-resolved, stdio all pipes; the bridge never passes `--sock`) and
/// open one connection over it. One child per connect.
///
/// # Errors
///
/// The spawn failure (`spawn codex ENOENT`) or whatever ended the connection before the upgrade.
#[cfg(unix)]
pub async fn open_codex_proxy() -> Result<Link, TransportError> {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::Stdio;

    // stdin and stdout are SOCKET PAIRS, as Node's `spawn` makes them (libuv's `UV_CREATE_PIPE` is a
    // `socketpair`), not pipes. It matters for the daemon-down signal: a proxy whose runtime "ends" its
    // stdout shuts the socket's write side down, which the reader sees as EOF; on a pipe the same call can
    // leave fd 1 open, and the stdout-ended error the supervisor matches never comes (BS-HD-54).
    let socket_pair =
        || -> Result<(std::os::unix::net::UnixStream, tokio::net::UnixStream), TransportError> {
            let (child_end, ours) = std::os::unix::net::UnixStream::pair()
                .map_err(|e| TransportError::Spawn(format!("spawn codex {}", errno_code(&e))))?;
            ours.set_nonblocking(true)
                .map_err(|e| TransportError::Spawn(format!("spawn codex {}", errno_code(&e))))?;
            let ours = tokio::net::UnixStream::from_std(ours)
                .map_err(|e| TransportError::Spawn(format!("spawn codex {}", errno_code(&e))))?;
            Ok((child_end, ours))
        };
    let (child_stdin, our_stdin) = socket_pair()?;
    let (child_stdout, our_stdout) = socket_pair()?;
    // Resolved on an absolute PATH entry (plan D86); a missing binary reads as `spawn codex ENOENT`.
    let codex = crate::base::program::find_program("codex", &crate::base::paths::process_env)
        .map_err(|e| TransportError::Spawn(format!("spawn codex {}", errno_code(&e))))?;
    let mut child = tokio::process::Command::new(codex)
        .args(["app-server", "proxy"])
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(child_stdin)))
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(child_stdout)))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| TransportError::Spawn(format!("spawn codex {}", errno_code(&e))))?;
    // Only our write half of stdin is kept: dropping it is `stdin.end()` (a write shutdown, so the proxy
    // reads EOF). Only the read half of stdout is used.
    let (_, stdin) = our_stdin.into_split();
    let (stdout, _) = our_stdout.into_split();
    let stderr = child.stderr.take();
    let pid = child.id();
    // The exit future owns the child; `terminate` runs before it is dropped, so the pid is still ours
    // (unreaped) when it is signalled. A dropped child that is still running is reaped by tokio.
    let exit = async move {
        match child.wait().await {
            Ok(status) => match (status.code(), status.signal()) {
                (_, Some(signal)) => ExitInfo::Signal(signal),
                (Some(code), None) => ExitInfo::Code(code),
                (None, None) => ExitInfo::Unknown,
            },
            Err(_) => ExitInfo::Unknown,
        }
    };
    let terminate: Box<dyn FnOnce() + Send> = Box::new(move || {
        if let Some(pid) = pid {
            crate::base::procs::terminate(crate::base::procs::Pid(pid));
        }
    });
    connect(stdout, stdin, stderr, exit, terminate).await
}

/// [`open_codex_proxy`] on Windows: the Codex bridge is not built there (Codex on Windows comes after 2.5.8),
/// so the connect fails like a missing program, said plainly.
///
/// # Errors
///
/// Always [`TransportError::Spawn`].
#[cfg(windows)]
pub async fn open_codex_proxy() -> Result<Link, TransportError> {
    Err(TransportError::Spawn(
        "spawn codex: not supported on Windows yet".to_owned(),
    ))
}

#[cfg(test)]
#[allow(
    clippy::cast_possible_truncation,
    reason = "test frames are built from small known lengths"
)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

    fn server_frame(opcode: u8, payload: &[u8], fin: bool) -> Vec<u8> {
        let b0 = if fin { 0x80 } else { 0 } | opcode;
        let n = payload.len();
        let mut f = vec![b0];
        if n < 126 {
            f.push(n as u8);
        } else if n <= 0xffff {
            f.push(126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            f.push(127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
        f.extend_from_slice(payload);
        f
    }

    fn response(key: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            websocket_accept(key)
        )
        .into_bytes()
    }

    fn decoder_upgraded() -> Decoder {
        let mut d = Decoder::new("k");
        let mut out = Vec::new();
        d.push(&response("k"), &mut out).unwrap();
        assert_eq!(out, vec![Decoded::Upgraded]);
        d
    }

    #[test]
    fn accept_key_is_rfc6455() {
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn split_handshake_then_split_and_coalesced_frames() {
        let mut d = Decoder::new("k");
        let mut out = Vec::new();
        let mut bytes = response("k");
        bytes.extend(server_frame(1, br#"{"a":1}"#, true));
        bytes.extend(server_frame(1, br#"{"b":2}"#, true));
        let (one, two) = bytes.split_at(20);
        d.push(one, &mut out).unwrap();
        assert_eq!(out, Vec::new());
        let (two, three) = two.split_at(two.len() - 3);
        d.push(two, &mut out).unwrap();
        d.push(three, &mut out).unwrap();
        assert_eq!(
            out,
            vec![
                Decoded::Upgraded,
                Decoded::Message(serde_json::json!({"a":1})),
                Decoded::Message(serde_json::json!({"b":2})),
            ]
        );
    }

    #[test]
    fn bad_handshakes_have_exact_texts() {
        let cases: [(&[u8], &str); 4] = [
            (b"\r\n\r\n", "Codex app-server websocket upgrade failed: empty response"),
            (b"HTTP/1.1 200 OK\r\n\r\n", "Codex app-server websocket upgrade failed: HTTP/1.1 200 OK"),
            (b"HTTP/1.1 101 x\r\nUpgrade: websocket\r\n\r\n", "Codex app-server returned an invalid websocket upgrade response"),
            (b"http/1.0 101\r\nupgrade: x, WebSocket\r\nConnection: keep-alive, upgrade\r\nSec-WebSocket-Accept: nope\r\n\r\n", "Codex app-server returned an invalid Sec-WebSocket-Accept header"),
        ];
        for (bytes, text) in cases {
            let mut d = Decoder::new("k");
            let err = d.push(bytes, &mut Vec::new()).unwrap_err();
            assert_eq!(err.to_string(), text);
        }
        assert!(!status_line_ok("HTTP/1.1 1010"));
        assert!(status_line_ok("HTTP/1.1 101\u{a0}"));
        let mut d = Decoder::new("k");
        let err = d
            .push(&vec![b'x'; MAX_HANDSHAKE_BYTES + 1], &mut Vec::new())
            .unwrap_err();
        assert_eq!(err, TransportError::HandshakeTooLarge);
    }

    #[test]
    fn fragments_reassemble_around_a_ping_and_violations_fail() {
        let mut d = decoder_upgraded();
        let mut out = Vec::new();
        let text = br#"{"x":"fragmented"}"#;
        let mut bytes = server_frame(1, &text[..5], false);
        bytes.extend(server_frame(9, b"hi", true));
        bytes.extend(server_frame(0, &text[5..], true));
        d.push(&bytes, &mut out).unwrap();
        assert_eq!(
            out,
            vec![
                Decoded::Ping(b"hi".to_vec()),
                Decoded::Message(serde_json::json!({"x":"fragmented"})),
            ]
        );
        let violations: [(Vec<u8>, TransportError); 9] = [
            (vec![0xC1, 0], TransportError::ExtensionBits),
            (vec![0x81, 0x80, 1, 2, 3, 4], TransportError::MaskedFrame),
            (server_frame(2, b"{}", true), TransportError::BinaryFrame),
            (server_frame(3, b"", true), TransportError::UnknownOpcode(3)),
            (server_frame(9, b"", false), TransportError::BadControlFrame),
            (server_frame(8, b"x", true), TransportError::BadClosePayload),
            (
                server_frame(0, b"x", true),
                TransportError::UnexpectedContinuation,
            ),
            (server_frame(1, &[0xff], true), TransportError::InvalidUtf8),
            (server_frame(1, b"{", true), TransportError::InvalidJson),
        ];
        for (bytes, err) in violations {
            assert_eq!(decoder_upgraded().push(&bytes, &mut Vec::new()), Err(err));
        }
        let mut long = vec![0x81, 127];
        long.extend_from_slice(&((MAX_MESSAGE_BYTES as u64) + 1).to_be_bytes());
        assert_eq!(
            decoder_upgraded().push(&long, &mut Vec::new()),
            Err(TransportError::FrameTooLarge)
        );
        let mut d = decoder_upgraded();
        let mut first = server_frame(1, b"{", false);
        first.extend(server_frame(1, b"}", true));
        assert_eq!(
            d.push(&first, &mut Vec::new()),
            Err(TransportError::InterleavedData)
        );
    }

    #[test]
    fn a_message_of_exactly_the_limit_is_accepted_and_one_more_byte_is_not() {
        let mut body = br#"{"k":1}"#.to_vec();
        body.resize(MAX_MESSAGE_BYTES, b' ');
        let mut out = Vec::new();
        decoder_upgraded()
            .push(&server_frame(1, &body, true), &mut out)
            .unwrap();
        assert_eq!(out, vec![Decoded::Message(serde_json::json!({"k":1}))]);
        body.push(b' ');
        let err = decoder_upgraded()
            .push(&server_frame(1, &body, true), &mut Vec::new())
            .unwrap_err();
        assert_eq!(err, TransportError::ReceiveBufferFull);
        // Fragments summing past the cap.
        let half = vec![b' '; MAX_MESSAGE_BYTES / 2 + 1];
        let mut d = decoder_upgraded();
        d.push(&server_frame(1, &half, false), &mut Vec::new())
            .unwrap();
        assert_eq!(
            d.push(&server_frame(0, &half, true), &mut Vec::new()),
            Err(TransportError::MessageTooLarge)
        );
    }

    #[test]
    fn client_frames_are_masked_with_every_length_form() {
        for len in [5usize, 126, 70_000] {
            let payload = vec![b'a'; len];
            let frame = encode_client_frame(1, &payload, [1, 2, 3, 4]);
            assert_eq!(frame[0], 0x81);
            assert!(frame[1] & 0x80 != 0);
            let (head, mask_at) = match frame[1] & 0x7f {
                126 => (u16::from_be_bytes([frame[2], frame[3]]) as usize, 4),
                127 => (
                    u64::from_be_bytes(frame[2..10].try_into().unwrap()) as usize,
                    10,
                ),
                n => (n as usize, 2),
            };
            assert_eq!(head, len);
            let unmasked: Vec<u8> = frame[mask_at + 4..]
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ [1, 2, 3, 4][i % 4])
                .collect();
            assert_eq!(unmasked, payload);
        }
    }

    #[test]
    fn the_stderr_tail_keeps_the_last_4096_units() {
        let mut tail = String::new();
        push_stderr(&mut tail, b"HEADMARK");
        push_stderr(&mut tail, &vec![b'a'; 5000]);
        assert_eq!(tail.len(), 4096);
        assert!(!tail.contains("HEAD"));
        let mut emoji = String::new();
        push_stderr(&mut emoji, format!("{}a", "😀".repeat(2049)).as_bytes());
        assert!(emoji.starts_with('\u{FFFD}'));
        assert_eq!(emoji.encode_utf16().count(), 4096);
    }

    /// A stand-in proxy on in-memory pipes.
    struct Peer {
        from_client: DuplexStream,
        to_client: DuplexStream,
    }

    fn open_with_peer() -> (
        tokio::task::JoinHandle<Result<Link, TransportError>>,
        Peer,
        oneshot::Sender<ExitInfo>,
    ) {
        let (client_stdout, to_client) = duplex(4 << 20);
        let (from_client, client_stdin) = duplex(4 << 20);
        let (exit_tx, exit_rx) = oneshot::channel::<ExitInfo>();
        let exit = async move { exit_rx.await.unwrap_or(ExitInfo::Unknown) };
        let task = tokio::spawn(connect(
            client_stdout,
            client_stdin,
            None::<DuplexStream>,
            exit,
            Box::new(|| {}),
        ));
        (
            task,
            Peer {
                from_client,
                to_client,
            },
            exit_tx,
        )
    }

    async fn read_request(peer: &mut Peer) -> String {
        let mut got = Vec::new();
        let mut b = [0u8; 1];
        while !got.ends_with(b"\r\n\r\n") {
            peer.from_client.read_exact(&mut b).await.unwrap();
            got.push(b[0]);
        }
        String::from_utf8(got).unwrap()
    }

    async fn read_client_frame(peer: &mut Peer) -> (u8, Vec<u8>) {
        let mut h = [0u8; 2];
        peer.from_client.read_exact(&mut h).await.unwrap();
        assert!(h[1] & 0x80 != 0, "client frames are masked");
        let len = match h[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                peer.from_client.read_exact(&mut b).await.unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                peer.from_client.read_exact(&mut b).await.unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut mask = [0u8; 4];
        peer.from_client.read_exact(&mut mask).await.unwrap();
        let mut p = vec![0u8; len];
        peer.from_client.read_exact(&mut p).await.unwrap();
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
        (h[0], p)
    }

    async fn upgrade(peer: &mut Peer) {
        let req = read_request(peer).await;
        let key = req
            .lines()
            .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap()
            .to_owned();
        assert!(req.starts_with("GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: "));
        assert_eq!(b64::decode_forgiving(&key).map(|k| k.len()).ok(), Some(16));
        peer.to_client.write_all(&response(&key)).await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_connection_carries_messages_pongs_and_echoes_close_once() {
        let (task, mut peer, _exit) = open_with_peer();
        upgrade(&mut peer).await;
        let mut link = task.await.unwrap().unwrap();
        // send(): a masked text frame.
        let (done, rx) = oneshot::channel();
        link.tx
            .send(Outbound::Text {
                json: r#"{"method":"initialized"}"#.to_owned(),
                done,
            })
            .unwrap();
        assert_eq!(rx.await.unwrap(), Ok(()));
        assert_eq!(
            read_client_frame(&mut peer).await,
            (0x81, br#"{"method":"initialized"}"#.to_vec())
        );
        // A ping is ponged; a message is delivered.
        peer.to_client
            .write_all(&server_frame(9, b"hi", true))
            .await
            .unwrap();
        assert_eq!(read_client_frame(&mut peer).await, (0x8a, b"hi".to_vec()));
        peer.to_client
            .write_all(&server_frame(1, br#"{"id":1}"#, true))
            .await
            .unwrap();
        assert!(
            matches!(link.rx.recv().await, Some(LinkEvent::Message(v)) if v == serde_json::json!({"id":1}))
        );
        // Close: echoed once, then a normal close.
        let mut two = server_frame(8, &[3, 232], true);
        two.extend(server_frame(8, &[3, 232], true));
        peer.to_client.write_all(&two).await.unwrap();
        assert_eq!(read_client_frame(&mut peer).await, (0x88, vec![3, 232]));
        assert!(matches!(
            link.rx.recv().await,
            Some(LinkEvent::Closed(None))
        ));
        // stdin was ended: nothing more arrives.
        let mut rest = Vec::new();
        peer.from_client.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, Vec::<u8>::new());
        // send() after the end.
        let (done, rx) = oneshot::channel();
        assert!(
            link.tx
                .send(Outbound::Text {
                    json: "{}".to_owned(),
                    done
                })
                .is_err()
                || rx.await.is_err()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_bad_accept_rejects_the_open_and_an_exit_names_its_code() {
        let (task, mut peer, _exit) = open_with_peer();
        let _ = read_request(&mut peer).await;
        peer.to_client.write_all(b"HTTP/1.1 101 OK\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: d3Jvbmc=\r\n\r\n").await.unwrap();
        assert_eq!(
            task.await.unwrap().unwrap_err(),
            TransportError::UpgradeAccept
        );

        let (task, mut peer, exit) = open_with_peer();
        upgrade(&mut peer).await;
        let mut link = task.await.unwrap().unwrap();
        exit.send(ExitInfo::Code(3)).unwrap();
        assert!(
            matches!(link.rx.recv().await, Some(LinkEvent::Closed(Some(TransportError::Exited(d)))) if d == "code 3")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stdout_ending_unbidden_reports_the_exact_text() {
        let (task, mut peer, _exit) = open_with_peer();
        upgrade(&mut peer).await;
        let mut link = task.await.unwrap().unwrap();
        drop(peer.to_client);
        match link.rx.recv().await {
            Some(LinkEvent::Closed(Some(e))) => assert_eq!(e.to_string(), CODEX_PROXY_STDOUT_ENDED),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            TransportError::Exited("code 3: socket not found".to_owned()).to_string(),
            "Codex app-server proxy exited with code 3: socket not found"
        );
        #[cfg(unix)]
        assert_eq!(ExitInfo::Signal(libc::SIGTERM).describe(), "signal SIGTERM");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_malformed_frame_closes_with_its_error_and_a_closed_link_refuses_sends() {
        let (task, mut peer, _exit) = open_with_peer();
        upgrade(&mut peer).await;
        let mut link = task.await.unwrap().unwrap();
        peer.to_client
            .write_all(&server_frame(2, b"{}", true))
            .await
            .unwrap();
        assert!(matches!(
            link.rx.recv().await,
            Some(LinkEvent::Closed(Some(TransportError::BinaryFrame)))
        ));
        // An over-limit outbound message is refused before any write.
        let (task, mut peer, _exit) = open_with_peer();
        upgrade(&mut peer).await;
        let link = task.await.unwrap().unwrap();
        let (done, rx) = oneshot::channel();
        link.tx
            .send(Outbound::Text {
                json: " ".repeat(MAX_MESSAGE_BYTES + 1),
                done,
            })
            .unwrap();
        assert_eq!(rx.await.unwrap(), Err(TransportError::OutboundTooLarge));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_client_that_drops_its_link_gets_one_close_frame_and_the_process_stopped() {
        // BS-WDB-51/-64: the bridge's teardown drops the link. The closed command channel must not keep
        // winning the biased select ahead of the close write's completion, or the child is never stopped.
        let (client_stdout, to_client) = duplex(4 << 20);
        let (from_client, client_stdin) = duplex(4 << 20);
        let (killed_tx, killed_rx) = oneshot::channel();
        let task = tokio::spawn(connect(
            client_stdout,
            client_stdin,
            None::<DuplexStream>,
            std::future::pending(),
            Box::new(move || {
                let _ = killed_tx.send(());
            }),
        ));
        let mut peer = Peer {
            from_client,
            to_client,
        };
        upgrade(&mut peer).await;
        let link = task.await.unwrap().unwrap();
        drop(link);
        assert_eq!(read_client_frame(&mut peer).await.0 & 0x0f, 0x8);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), killed_rx)
                .await
                .is_ok(),
            "the proxy child was never stopped"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_opener_that_gives_up_stops_the_process() {
        let (client_stdout, _to_client) = duplex(1024);
        let (_from_client, client_stdin) = duplex(1024);
        let (killed_tx, killed_rx) = oneshot::channel();
        let open = connect(
            client_stdout,
            client_stdin,
            None::<DuplexStream>,
            std::future::pending(),
            Box::new(move || {
                let _ = killed_tx.send(());
            }),
        );
        // Dropped before any upgrade.
        let _ = tokio::time::timeout(Duration::from_millis(20), open).await;
        assert!(
            tokio::time::timeout(Duration::from_secs(2), killed_rx)
                .await
                .is_ok()
        );
    }
}
