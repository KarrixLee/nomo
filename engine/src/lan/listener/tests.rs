//! The listener over a real socket on 127.0.0.1:0 (`lan-listener.test.ts` "POST /v1/lan —", "port
//! persistence", "op:answer", "op:answer-poll", "op:frames", "op:state", "read"), the answer echo against
//! a stand-in relay, and the hold's loopback poller reading an answer from this server.

use super::*;
use crate::base::config::parse_config;
use crate::base::fsx::testdir::TestDir;
use crate::lan::wire::LAN_COMMAND_BLOB_MAX_CHARS;
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PAIRING: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn config_with(pairing: &str, key: u8, url: &str) -> Config {
    parse_config(&format!(
        r#"{{"url":"{url}","pairingId":"{pairing}","pcSecret":"secret","e2eKeyB64":"{}"}}"#,
        b64::encode_url(&[key; 32])
    ))
    .unwrap()
}

fn config() -> Config {
    config_with(PAIRING, 7, "http://127.0.0.1:9")
}

struct Rig {
    dir: TestDir,
    listener: LanListener,
    port: u16,
    lid: String,
    commands: mpsc::Receiver<LanCommand>,
    answers: AnswerStore,
}

impl Rig {
    fn sessions(&self) -> PathBuf {
        self.dir.path().join("sessions")
    }
    fn trace(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("session-trace.log")).unwrap_or_default()
    }
}

fn options(dir: &TestDir) -> ListenerOptions {
    let paths = StatePaths::at(dir.path());
    let _ = std::fs::create_dir_all(paths.sessions_dir());
    let clock = Clock::real();
    let mut frames = FrameStoreOptions::new(paths.sessions_dir(), None, 1.0, clock);
    frames.watch = false;
    ListenerOptions {
        host: Ipv4Addr::LOCALHOST,
        bind_when_keyed: false,
        refuse_bind: None,
        state_path: paths.lan_json(),
        trace: LanTrace::new(paths.session_trace(), clock),
        clock,
        echo_delay: Duration::from_millis(20),
        keepalive: LAN_KEEPALIVE,
        request_timeout: LAN_REQUEST_TIMEOUT,
        frames,
        limits: Limits::PRODUCTION,
    }
}

async fn start_in(dir: TestDir, options: ListenerOptions, cfg: Option<&Config>) -> Rig {
    let (tx, commands) = mpsc::channel(32);
    let answers = AnswerStore::default();
    let mut listener = LanListener::start(
        options,
        ListenerDeps {
            answers: answers.share(),
            commands: tx,
            relay: RelayClient::new().unwrap(),
        },
    );
    let addr = listener.ready().await.expect("bound");
    listener.sync(cfg);
    Rig {
        dir,
        listener,
        port: addr.port,
        lid: addr.lid,
        commands,
        answers,
    }
}

async fn start(cfg: Option<&Config>) -> Rig {
    let dir = TestDir::new("lan-listener");
    let opts = options(&dir);
    start_in(dir, opts, cfg).await
}

/// A minimal HTTP/1.1 exchange over a fresh connection (`connection: close`).
async fn raw(port: u16, method: &str, path: &str, body: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    let _ = s.write_all(body.as_bytes()).await;
    read_response(&mut s).await
}

async fn read_response(s: &mut TcpStream) -> (u16, String, String) {
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, head.to_ascii_lowercase(), body.to_owned())
}

fn lan_key(cfg: &Config) -> SymmetricKey {
    kdf::derive_lan_key(&cfg.e2e_key, cfg.pairing_id.as_str()).unwrap()
}

fn now_ms() -> i64 {
    Clock::real().now().0
}

fn envelope(op: &str, nonce: &str, ts: i64, payload: &str) -> String {
    format!(r#"{{"v":1,"op":"{op}","ts":{ts},"nonce":"{nonce}","payload":{payload}}}"#)
}

fn sealed(cfg: &Config, op: &str, nonce: &str, payload: &str) -> String {
    seal_request_for_tests(&lan_key(cfg), &envelope(op, nonce, now_ms(), payload)).unwrap()
}

/// POST one sealed op; `(status, opened response, nonce)` (`None` for a 400).
async fn call(
    rig: &Rig,
    cfg: &Config,
    op: &str,
    payload: &str,
) -> (u16, Option<serde_json::Value>, String) {
    let nonce = nonce_for_tests();
    let (status, _, body) = raw(
        rig.port,
        "POST",
        LAN_PATH,
        &sealed(cfg, op, &nonce, payload),
    )
    .await;
    (status, open_reply(cfg, &body), nonce)
}

fn open_reply(cfg: &Config, body: &str) -> Option<serde_json::Value> {
    let outer: serde_json::Value = serde_json::from_str(body).ok()?;
    let plain = blob::open(&lan_key(cfg), outer["p"].as_str()?).ok()?;
    serde_json::from_slice(&plain).ok()
}

async fn expect_opaque(rig: &Rig, method: &str, path: &str, body: &str) {
    let (status, head, text) = raw(rig.port, method, path, body).await;
    assert_eq!(
        (status, text.as_str()),
        (400, "{}"),
        "{method} {path} {body:.60}"
    );
    assert!(head.contains("content-type: application/json"), "{head}");
    assert!(head.contains("cache-control: no-store"), "{head}");
}

// --- the happy paths ---------------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn command_hands_the_still_sealed_blob_to_the_loop_and_answers_a_sealed_ok() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let blob = blob::seal(
        &cfg.e2e_key,
        br#"{"kind":"focus-terminal","sessionId":"s1"}"#,
    )
    .unwrap();
    let (status, opened, nonce) =
        call(&rig, &cfg, "command", &format!(r#"{{"blob":"{blob}"}}"#)).await;
    assert_eq!(status, 200);
    let opened = opened.unwrap();
    assert_eq!(opened["v"], 1);
    assert_eq!(opened["reqNonce"], nonce.as_str());
    assert!(opened["ts"].is_i64());
    assert_eq!(opened["payload"], serde_json::json!({"ok": true}));
    let got = rig.commands.try_recv().unwrap();
    assert_eq!(
        (got.nonce.as_str(), got.blob.as_str()),
        (nonce.as_str(), blob.as_str())
    );
    assert!(
        rig.trace()
            .contains(r#""event":"lan","result":"ok","op":"command"}"#)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn ping_echoes_the_nonce_and_an_unknown_op_is_a_sealed_bad_op() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let (status, opened, nonce) = call(&rig, &cfg, "ping", "{}").await;
    assert_eq!(status, 200);
    let opened = opened.unwrap();
    assert_eq!(opened["reqNonce"], nonce.as_str());
    assert_eq!(opened["payload"], serde_json::json!({"ok": true}));
    let (status, opened, _) = call(&rig, &cfg, "transcript", "{}").await;
    assert_eq!(status, 200);
    assert_eq!(
        opened.unwrap()["payload"],
        serde_json::json!({"ok": false, "err": "bad-op"})
    );
}

#[tokio::test(flavor = "current_thread")]
async fn re_keying_via_sync_switches_to_the_new_pairings_k_lan() {
    let old = config();
    let new = config_with(OTHER, 3, "http://127.0.0.1:9");
    let mut rig = start(Some(&old)).await;
    rig.listener.sync(Some(&new));
    assert_eq!(call(&rig, &old, "ping", "{}").await.0, 400);
    assert_eq!(call(&rig, &new, "ping", "{}").await.0, 200);
}

// --- every rejection is an opaque 400 ----------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn a_replayed_outer_nonce_is_refused_and_never_reaches_the_sink() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let body = sealed(&cfg, "command", "n1", r#"{"blob":"B"}"#);
    assert_eq!(raw(rig.port, "POST", LAN_PATH, &body).await.0, 200);
    expect_opaque(&rig, "POST", LAN_PATH, &body).await;
    assert!(rig.commands.try_recv().is_ok());
    assert!(rig.commands.try_recv().is_err());
    // A later payload rejection still consumes the nonce.
    expect_opaque(&rig, "POST", LAN_PATH, &sealed(&cfg, "command", "n2", "{}")).await;
    expect_opaque(&rig, "POST", LAN_PATH, &sealed(&cfg, "ping", "n2", "{}")).await;
    assert!(rig.trace().contains(r#""result":"reject","why":"replay"}"#));
}

/// TR-2656 (NOM-265): the key going away and coming back (a free-mode marker, an unreadable config for
/// one sweep) rebuilt the epoch with an EMPTY replay set under the same key, so a captured request was
/// accepted again inside its freshness window. The set belongs to the key, not to the epoch object.
#[tokio::test(flavor = "current_thread")]
async fn a_replay_is_refused_after_the_same_key_goes_away_and_comes_back() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let body = sealed(&cfg, "command", "n1", r#"{"blob":"B"}"#);
    assert_eq!(raw(rig.port, "POST", LAN_PATH, &body).await.0, 200);
    assert!(rig.commands.try_recv().is_ok());
    rig.listener.sync(None);
    expect_opaque(&rig, "POST", LAN_PATH, &body).await; // unpaired: every request is the opaque 400
    rig.listener.sync(Some(&cfg));
    expect_opaque(&rig, "POST", LAN_PATH, &body).await;
    assert!(
        rig.commands.try_recv().is_err(),
        "the replay reached the sink"
    );
    assert!(rig.trace().contains(r#""result":"reject","why":"replay"}"#));
    // A new key starts its own set: the same nonce sealed under it is a new request.
    let next = config_with(OTHER, 9, "http://127.0.0.1:9");
    rig.listener.sync(Some(&next));
    assert_eq!(
        raw(
            rig.port,
            "POST",
            LAN_PATH,
            &sealed(&next, "command", "n1", r#"{"blob":"B"}"#)
        )
        .await
        .0,
        200
    );
    assert!(rig.commands.try_recv().is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn stale_future_path_method_size_and_shape_are_all_the_same_400() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let key = lan_key(&cfg);
    let at = |ts: i64| {
        seal_request_for_tests(&key, &envelope("ping", &nonce_for_tests(), ts, "{}")).unwrap()
    };
    expect_opaque(&rig, "POST", LAN_PATH, &at(now_ms() - 125_000)).await;
    expect_opaque(&rig, "POST", LAN_PATH, &at(now_ms() + 35_000)).await;
    let ok = at(now_ms());
    for path in [
        "/",
        "/v1/lan/extra",
        "/v1/cc/event",
        "http://127.0.0.1/v1/lan",
    ] {
        expect_opaque(&rig, "POST", path, &ok).await;
    }
    expect_opaque(&rig, "GET", LAN_PATH, "").await;
    expect_opaque(&rig, "PUT", LAN_PATH, &ok).await;
    for body in [
        "definitely not json",
        r#"{"nope":1}"#,
        r#"{"p":""}"#,
        r#"{"p":12}"#,
        "[1]",
    ] {
        expect_opaque(&rig, "POST", LAN_PATH, body).await;
    }
    // Sealed under the WRONG key, or under the raw e2eKey (the cross-channel replay case).
    let inner = envelope("ping", "nx", now_ms(), "{}");
    let wrong =
        seal_request_for_tests(&SymmetricKey::from_slice(&[1; 32]).unwrap(), &inner).unwrap();
    expect_opaque(&rig, "POST", LAN_PATH, &wrong).await;
    let e2e = seal_request_for_tests(&cfg.e2e_key, &inner).unwrap();
    expect_opaque(&rig, "POST", LAN_PATH, &e2e).await;
    // Authentic, but the wrong inner shape; and authentic non-JSON.
    let hello = seal_request_for_tests(&key, r#"{"hello":"world"}"#).unwrap();
    expect_opaque(&rig, "POST", LAN_PATH, &hello).await;
    let v2 = format!(
        r#"{{"v":2,"op":"ping","ts":{},"nonce":"nv","payload":{{}}}}"#,
        now_ms()
    );
    let v2 = seal_request_for_tests(&key, &v2).unwrap();
    expect_opaque(&rig, "POST", LAN_PATH, &v2).await;
    let not_json = seal_request_for_tests(&key, "not json").unwrap();
    expect_opaque(&rig, "POST", LAN_PATH, &not_json).await;
    let trace = rig.trace();
    for why in [
        "stale", "path", "method", "json", "shape", "decrypt", "envelope",
    ] {
        assert!(
            trace.contains(&format!(r#""why":"{why}"}}"#)),
            "{why}: {trace}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_oversized_body_is_refused_before_it_is_buffered() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    // Declared too large: answered without reading a byte of it.
    let mut s = TcpStream::connect(("127.0.0.1", rig.port)).await.unwrap();
    s.write_all(b"POST /v1/lan HTTP/1.1\r\nhost: x\r\ncontent-length: 70000\r\n\r\n")
        .await
        .unwrap();
    let (status, _, body) = read_response(&mut s).await;
    assert_eq!((status, body.as_str()), (400, "{}"));
    // Chunked (no honest Content-Length): cut off at the streamed cap.
    let mut s = TcpStream::connect(("127.0.0.1", rig.port)).await.unwrap();
    s.write_all(b"POST /v1/lan HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n")
        .await
        .unwrap();
    let chunk = format!("{:x}\r\n{}\r\n", 70_000, "A".repeat(70_000));
    let (mut reader, mut writer) = s.into_split();
    let writing = tokio::spawn(async move {
        let _ = writer.write_all(chunk.as_bytes()).await;
        writer
    });
    let mut out = Vec::new();
    let _ = reader.read_to_end(&mut out).await;
    let _ = writing.await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 400"), "{text:.80}");
    assert!(text.ends_with("{}"));
    assert!(rig.trace().contains(r#""why":"body-size"}"#));
}

/// NOM-266: the request head is buffered up to `max_buf_size` before any key check, so a stranger's header
/// block is cut off at 16 KiB (hyper's default lets each connection hold about 417 KB).
#[tokio::test(flavor = "current_thread")]
async fn a_huge_header_block_is_cut_off_at_the_read_buffer_cap() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let s = TcpStream::connect(("127.0.0.1", rig.port)).await.unwrap();
    let head = format!(
        "POST /v1/lan HTTP/1.1\r\nhost: x\r\nx-pad: {}\r\ncontent-length: 2\r\n\r\n{{}}",
        "A".repeat(32 * 1024)
    );
    let (mut reader, mut writer) = s.into_split();
    let writing = tokio::spawn(async move {
        let _ = writer.write_all(head.as_bytes()).await;
        writer
    });
    let mut out = Vec::new();
    let _ = reader.read_to_end(&mut out).await;
    let _ = writing.await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 431"), "{text:.80}");
}

#[tokio::test(flavor = "current_thread")]
async fn command_payload_limits() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    assert_eq!(call(&rig, &cfg, "command", "{}").await.0, 400);
    let over = format!(
        r#"{{"blob":"{}"}}"#,
        "A".repeat(LAN_COMMAND_BLOB_MAX_CHARS + 1)
    );
    assert_eq!(call(&rig, &cfg, "command", &over).await.0, 400);
    assert!(rig.commands.try_recv().is_err());
    let at_cap = format!(r#"{{"blob":"{}"}}"#, "A".repeat(LAN_COMMAND_BLOB_MAX_CHARS));
    assert_eq!(call(&rig, &cfg, "command", &at_cap).await.0, 200);
    assert!(rig.commands.try_recv().is_ok());
}

#[tokio::test(flavor = "current_thread")]
async fn a_full_command_queue_drops_but_still_answers_ok() {
    let cfg = config();
    let dir = TestDir::new("lan-full");
    let opts = options(&dir);
    let (tx, _rx) = mpsc::channel(1);
    let mut listener = LanListener::start(
        opts,
        ListenerDeps {
            answers: AnswerStore::default(),
            commands: tx,
            relay: RelayClient::new().unwrap(),
        },
    );
    let port = listener.ready().await.unwrap().port;
    listener.sync(Some(&cfg));
    for n in ["a", "b"] {
        let body = sealed(&cfg, "command", n, r#"{"blob":"B"}"#);
        assert_eq!(raw(port, "POST", LAN_PATH, &body).await.0, 200);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_unpaired_listener_refuses_everything() {
    let cfg = config();
    let mut rig = start(None).await;
    expect_opaque(&rig, "POST", LAN_PATH, &sealed(&cfg, "ping", "u1", "{}")).await;
    rig.listener.sync(Some(&cfg));
    rig.listener.sync(None);
    expect_opaque(&rig, "POST", LAN_PATH, &sealed(&cfg, "ping", "u2", "{}")).await;
    assert!(rig.trace().contains(r#""why":"unpaired"}"#));
}

// --- port persistence + listener-instance id ----------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn the_port_is_reused_and_the_lid_never_is() {
    let dir = TestDir::new("lan-bind");
    let state_path = dir.path().join("lan.json");
    let mut first = start_in(TestDir::new("lan-bind-a"), options(&dir), None).await;
    let persisted = parse_lan_state(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(
        (persisted.port, persisted.lid.as_str()),
        (first.port, first.lid.as_str())
    );
    assert!(persisted.created_at > 0.0);
    assert_eq!(
        std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // A second listener cannot take the occupied port: fresh port AND fresh lid.
    let mut second = start_in(TestDir::new("lan-bind-b"), options(&dir), None).await;
    assert_ne!(second.port, first.port);
    assert_ne!(second.lid, first.lid);
    first.listener.stop();
    second.listener.stop();
    // The aborted accept tasks drop their sockets once the runtime gets to them.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut third = start_in(TestDir::new("lan-bind-c"), options(&dir), None).await;
    assert_eq!(third.port, second.port);
    assert_ne!(third.lid, second.lid);
    let persisted = parse_lan_state(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(persisted.lid, third.lid);
    third.listener.stop();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let fourth = start_in(TestDir::new("lan-bind-d"), options(&dir), None).await;
    assert_eq!(fourth.port, third.port);
    assert_ne!(fourth.lid, third.lid);
    let trace = std::fs::read_to_string(dir.path().join("session-trace.log")).unwrap();
    assert!(trace.contains(r#""result":"bound","port":"#));
    assert!(trace.contains(r#""reused":true}"#) && trace.contains(r#""reused":false}"#));
}

#[tokio::test(flavor = "current_thread")]
async fn a_corrupt_lan_json_is_ignored_and_stop_closes_the_socket() {
    let dir = TestDir::new("lan-corrupt");
    std::fs::write(dir.path().join("lan.json"), "{{{ not json").unwrap();
    let opts = options(&dir);
    let mut rig = start_in(dir, opts, None).await;
    assert!(rig.port > 0);
    assert_eq!(rig.lid.len(), 36, "a UUID");
    assert!(rig.listener.address().is_some());
    rig.listener.stop();
    assert!(rig.listener.address().is_none());
    rig.listener.stop(); // idempotent
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(TcpStream::connect(("127.0.0.1", rig.port)).await.is_err());
}

// --- answers --------------------------------------------------------------------------------------------

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length: ")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// A stand-in relay: records every request it receives, answers 200 `{}`.
async fn fake_relay() -> (u16, mpsc::Receiver<String>) {
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = socket.accept().await else {
                return;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(n) = s.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n")
                        && body.len() >= content_length(head)
                    {
                        let _ = tx.send(text.clone()).await;
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                            )
                            .await;
                        return;
                    }
                }
            });
        }
    });
    (port, rx)
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_is_stored_answered_ok_and_echoed_exactly_once() {
    let (relay_port, mut echoes) = fake_relay().await;
    let cfg = config_with(PAIRING, 7, &format!("http://127.0.0.1:{relay_port}"));
    let rig = start(Some(&cfg)).await;
    let answer = blob::seal(&cfg.e2e_key, br#"{"requestId":"req-1","decision":"allow"}"#).unwrap();
    let payload = format!(r#"{{"requestId":"req-1","answerBlob":"{answer}"}}"#);
    let (status, opened, _) = call(&rig, &cfg, "answer", &payload).await;
    assert_eq!(status, 200);
    assert_eq!(opened.unwrap()["payload"], serde_json::json!({"ok": true}));
    assert_eq!(
        rig.answers
            .peek("req-1", Clock::real().now())
            .map(|a| a.answer_blob),
        Some(answer.clone())
    );
    let echo = tokio::time::timeout(Duration::from_secs(5), echoes.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        echo.starts_with("POST /v1/cc/decision/resolve HTTP/1.1"),
        "{echo}"
    );
    assert!(
        echo.to_ascii_lowercase()
            .contains(&format!("x-cc-pairing: {PAIRING}"))
    );
    assert!(
        echo.ends_with(r#"{"requestId":"req-1"}"#),
        "blob-free: {echo}"
    );

    // A duplicate keeps the FIRST blob, still answers ok, and does NOT re-echo.
    let second = blob::seal(&cfg.e2e_key, br#"{"requestId":"req-1","decision":"deny"}"#).unwrap();
    let payload = format!(r#"{{"requestId":"req-1","answerBlob":"{second}"}}"#);
    assert_eq!(call(&rig, &cfg, "answer", &payload).await.0, 200);
    assert_eq!(
        rig.answers
            .peek("req-1", Clock::real().now())
            .map(|a| a.answer_blob),
        Some(answer)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), echoes.recv())
            .await
            .is_err()
    );
    // An echo the relay answered is no failure (D40).
    assert!(!rig.trace().contains("echo-failed"), "{}", rig.trace());
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_echo_is_traced_once_and_never_fails_the_response() {
    // Nothing listens on the discard port: the echo gets no response. D40: one `echo-failed` line naming
    // the request (TypeScript's `resolveOnRelay` swallowed the error, so its line could never fire).
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let payload = r#"{"requestId":"req-9","answerBlob":"B"}"#;
    assert_eq!(call(&rig, &cfg, "answer", payload).await.0, 200);
    let line = r#""event":"lan","result":"echo-failed","requestId":"req-9""#;
    for _ in 0..60 {
        if rig.trace().contains(line) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rig.trace().matches(line).count(), 1, "{}", rig.trace());
}

#[tokio::test(flavor = "current_thread")]
async fn bad_answer_payloads_never_reach_the_store() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let long_id = "x".repeat(129);
    let over = "A".repeat(3073);
    for payload in [
        r#"{"requestId":"not a request id","answerBlob":"B"}"#.to_owned(),
        r#"{"requestId":"","answerBlob":"B"}"#.to_owned(),
        format!(r#"{{"requestId":"{long_id}","answerBlob":"B"}}"#),
        r#"{"requestId":7,"answerBlob":"B"}"#.to_owned(),
        r#"{"requestId":"req-1"}"#.to_owned(),
        r#"{"requestId":"req-1","answerBlob":""}"#.to_owned(),
        format!(r#"{{"requestId":"req-1","answerBlob":"{over}"}}"#),
    ] {
        assert_eq!(
            call(&rig, &cfg, "answer", &payload).await.0,
            400,
            "{payload:.60}"
        );
    }
    assert!(rig.answers.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn answer_poll_on_loopback_reads_pending_then_the_stored_answer() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let (_, opened, _) = call(&rig, &cfg, "answer-poll", r#"{"requestId":"req-1"}"#).await;
    assert_eq!(
        opened.unwrap()["payload"],
        serde_json::json!({"status": "pending"})
    );
    rig.answers
        .put("req-1", "sealed-answer", Clock::real().now());
    let (_, opened, _) = call(&rig, &cfg, "answer-poll", r#"{"requestId":"req-1"}"#).await;
    assert_eq!(
        opened.unwrap()["payload"],
        serde_json::json!({"status": "answered", "answerBlob": "sealed-answer"})
    );
    for payload in ["{}", r#"{"requestId":""}"#, r#"{"requestId":"bad id"}"#] {
        assert_eq!(call(&rig, &cfg, "answer-poll", payload).await.0, 400);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn answer_poll_off_loopback_is_byte_identical_to_an_unknown_op() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    rig.answers.put("req-1", "secret-blob", Clock::real().now());
    let (tx, _rx) = mpsc::channel(1);
    let (_auth_tx, auth) = watch::channel(None);
    let frames = FrameStore::spawn(options(&rig.dir).frames);
    let ctx = OpsContext {
        answers: rig.answers.share(),
        commands: tx,
        frames: frames.client(),
        address: rig.listener.address_watch(),
        auth,
        relay: RelayClient::new().unwrap(),
        version: PluginVersion::current(),
        echo_delay: Duration::ZERO,
        clock: Clock::real(),
        trace: LanTrace::new(rig.dir.path().join("t.log"), Clock::real()),
    };
    let text = envelope("answer-poll", "n", now_ms(), r#"{"requestId":"req-1"}"#);
    let mut scratch = None;
    let env = parse_envelope(&text, &mut scratch).unwrap();
    let scope = ops::RequestScope {
        generation: crate::lan::frames::PairingGen(1),
        pairing_id: cfg.pairing_id.clone(),
    };
    assert_eq!(
        ops::dispatch(&ctx, &env, false, &scope).await.unwrap(),
        r#"{"ok":false,"err":"bad-op"}"#
    );
    assert_eq!(
        ops::dispatch(&ctx, &env, true, &scope).await.unwrap(),
        r#"{"status":"answered","answerBlob":"secret-blob"}"#
    );
}

fn poller(cfg: &Config, rig: &Rig) -> crate::hold::loopback::LoopbackPoller {
    crate::hold::loopback::LoopbackPoller::new(
        cfg,
        "req-7",
        RelayClient::new().unwrap(),
        Clock::real(),
        rig.dir.path().join("lan.json"),
        Duration::from_millis(100),
        rig.dir.path().join("permission-trace.log"),
    )
    .unwrap()
}

/// The hold's loopback client (M4) reads an answer from THIS server, byte-compatibly.
#[tokio::test(flavor = "current_thread")]
async fn the_holds_loopback_poller_reads_an_answer_from_the_real_listener() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let mut first = poller(&cfg, &rig);
    rig.answers
        .put("req-7", "the-sealed-answer", Clock::real().now());
    let started = std::time::Instant::now();
    let got = first.wait(tokio::time::sleep(Duration::from_secs(5))).await;
    assert_eq!(got.as_deref(), Some("the-sealed-answer"));
    assert!(started.elapsed() < Duration::from_secs(3));
    first.stop();
    // And the final settle attempt reads it too.
    let mut late = poller(&cfg, &rig);
    assert_eq!(late.settle().await.as_deref(), Some("the-sealed-answer"));
}

// --- frames, state, read over the socket ---------------------------------------------------------------

fn record(dir: &std::path::Path, id: &str, blob: &str, extra: &str) {
    std::fs::write(
        dir.join(format!("{id}.json")),
        format!(
            r#"{{"pid":{},"ts":{},"op":"update","prio":0,"blob":"{blob}","pairingId":"{PAIRING}"{extra}}}"#,
            std::process::id(),
            now_ms()
        ),
    )
    .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn frames_answers_a_sealed_slice_with_the_blob_untouched_and_a_stable_lid() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    record(&rig.sessions(), "s1", "sealed-by-the-hook", "");
    rig.listener.sync(Some(&cfg));
    let (status, opened, _) = call(&rig, &cfg, "frames", r#"{"sinceSeq":0,"waitMs":2000}"#).await;
    assert_eq!(status, 200);
    let opened = opened.unwrap();
    let p = &opened["payload"];
    assert_eq!(p["ok"], true);
    assert_eq!(p["lid"], rig.lid.as_str());
    assert_eq!(p["frames"][0]["blob"], "sealed-by-the-hook");
    assert_eq!(p["frames"][0]["sessionId"], "s1");
    let seq = p["seq"].as_u64().unwrap();
    // Nothing new: an expired hold answers an empty list, never an error.
    let (_, opened, _) = call(
        &rig,
        &cfg,
        "frames",
        &format!(r#"{{"sinceSeq":{seq},"waitMs":50}}"#),
    )
    .await;
    let opened = opened.unwrap();
    assert_eq!(opened["payload"]["frames"], serde_json::json!([]));
    assert_eq!(opened["payload"]["lid"], rig.lid.as_str());
    for bad in [
        r#"{"sinceSeq":0}"#,
        r#"{"sinceSeq":-1,"waitMs":0}"#,
        r#"{"sinceSeq":0,"waitMs":25001}"#,
    ] {
        assert_eq!(call(&rig, &cfg, "frames", bad).await.0, 400);
        assert_eq!(call(&rig, &cfg, "state", bad).await.0, 400);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_held_request_is_answered_the_moment_a_record_lands() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let body = sealed(
        &cfg,
        "state",
        &nonce_for_tests(),
        r#"{"sinceSeq":0,"waitMs":10000}"#,
    );
    let port = rig.port;
    let held = tokio::spawn(async move { raw(port, "POST", LAN_PATH, &body).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    record(&rig.sessions(), "s1", "sealed-blob", "");
    rig.listener.sync(Some(&cfg));
    let (status, _, text) = held.await.unwrap();
    assert_eq!(status, 200);
    assert!(started.elapsed() < Duration::from_millis(2_000));
    let opened = open_reply(&cfg, &text).unwrap();
    let p = &opened["payload"];
    assert_eq!(p["ok"], true);
    assert_eq!(p["complete"], true);
    assert!(p["at"].is_i64());
    assert_eq!(p["sessions"][0]["blob"], "sealed-blob");
    assert_eq!(p["sessions"][0]["why"], "work");
}

#[tokio::test(flavor = "current_thread")]
async fn stopping_the_listener_releases_a_held_request() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let body = sealed(&cfg, "frames", "held", r#"{"sinceSeq":0,"waitMs":25000}"#);
    let port = rig.port;
    let held = tokio::spawn(async move { raw(port, "POST", LAN_PATH, &body).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    rig.listener.stop();
    let _ = tokio::time::timeout(Duration::from_secs(3), held)
        .await
        .expect("released");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "current_thread")]
async fn read_serves_the_whole_text_and_one_not_found_for_every_miss() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    record(
        &rig.sessions(),
        "s1",
        "b",
        r#","planFull":"the whole plan","permissionQuestionsFull":"[1]","permissionFullRequestId":"req-1""#,
    );
    let (_, opened, _) = call(&rig, &cfg, "read", r#"{"what":"plan","sessionId":"s1"}"#).await;
    assert_eq!(
        opened.unwrap()["payload"],
        serde_json::json!({"ok": true, "content": "the whole plan", "complete": true})
    );
    let (_, opened, _) = call(
        &rig,
        &cfg,
        "read",
        r#"{"what":"permission-questions","sessionId":"s1"}"#,
    )
    .await;
    assert_eq!(
        opened.unwrap()["payload"],
        serde_json::json!({"ok": true, "content": "[1]", "complete": true, "requestId": "req-1"})
    );
    for miss in [
        r#"{"what":"permission-detail","sessionId":"s1"}"#,
        r#"{"what":"plan","sessionId":"absent"}"#,
    ] {
        let (status, opened, _) = call(&rig, &cfg, "read", miss).await;
        assert_eq!(status, 200);
        assert_eq!(
            opened.unwrap()["payload"],
            serde_json::json!({"ok": false, "err": "not-found"})
        );
    }
    let bad_what = r#"{"what":"plans","sessionId":"s1"}"#;
    assert_eq!(call(&rig, &cfg, "read", bad_what).await.0, 400);
    let traversal = r#"{"what":"plan","sessionId":"../x"}"#;
    assert_eq!(call(&rig, &cfg, "read", traversal).await.0, 400);
}

// --- timeouts --------------------------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn an_idle_connection_is_closed_but_a_long_poll_outlives_the_keepalive() {
    let cfg = config();
    let dir = TestDir::new("lan-timeouts");
    let mut opts = options(&dir);
    opts.keepalive = Duration::from_millis(200);
    let rig = start_in(dir, opts, Some(&cfg)).await;
    let mut idle = TcpStream::connect(("127.0.0.1", rig.port)).await.unwrap();
    let started = std::time::Instant::now();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), idle.read_to_end(&mut buf))
        .await
        .expect("closed");
    assert!(started.elapsed() < Duration::from_secs(2));
    let started = std::time::Instant::now();
    let (status, opened, _) = call(&rig, &cfg, "frames", r#"{"sinceSeq":0,"waitMs":600}"#).await;
    assert_eq!(status, 200);
    assert!(opened.is_some());
    assert!(started.elapsed() >= Duration::from_millis(550));
}

// --- the stranger on the network (security review F1, F5; plan D81, D82) ----------------------------------

/// The reviewer's flood (F1): 400 unauthenticated keep-alive connections from one peer, each re-sending
/// junk. Before the fix all 400 stayed open and every rejection wrote a trace line (~650 KB/s).
#[tokio::test(flavor = "current_thread")]
async fn a_junk_flood_is_capped_closed_and_never_grows_the_trace() {
    let cfg = config();
    let dir = TestDir::new("lan-flood");
    let mut opts = options(&dir);
    opts.limits = Limits {
        loopback: 16,
        network: 16,
        per_peer: 4,
    };
    let rig = start_in(dir, opts, Some(&cfg)).await;
    let body = r#"{"p":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#;
    let junk = format!(
        "POST /v1/lan HTTP/1.1\r\nhost: x\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut conns = Vec::new();
    for _ in 0..400 {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", rig.port)).await {
            conns.push(s);
        }
    }
    // Over the cap: closed unread. Under it: answered once, then closed.
    let mut answered = 0;
    for s in &mut conns {
        let _ = s.write_all(junk.as_bytes()).await;
    }
    for s in &mut conns {
        let mut out = Vec::new();
        let read = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut out)).await;
        assert!(read.is_ok(), "every connection is closed, none held open");
        if String::from_utf8_lossy(&out).starts_with("HTTP/1.1 400") {
            answered += 1;
        }
    }
    assert!(
        answered <= 16,
        "at most the loopback budget was served: {answered}"
    );
    assert!(answered > 0);
    // Twenty more rounds of reconnect-and-junk: the trace stays a few lines plus one summary.
    let before = rig.trace().len();
    for _ in 0..20 {
        for _ in 0..20 {
            if let Ok(mut s) = TcpStream::connect(("127.0.0.1", rig.port)).await {
                let _ = s.write_all(junk.as_bytes()).await;
                let mut out = Vec::new();
                let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut out)).await;
            }
        }
    }
    let trace = rig.trace();
    let lines = trace
        .lines()
        .filter(|l| l.contains(r#""event":"lan""#))
        .count();
    assert!(
        lines <= usize::try_from(crate::lan::guard::TRACE_BUDGET).unwrap() + 2,
        "{lines} lines"
    );
    assert!(
        trace.len() - before < 4096,
        "trace grew {} bytes",
        trace.len() - before
    );
}

/// Every rejection closes its connection: a keep-alive connection cannot carry a second request after one.
#[tokio::test(flavor = "current_thread")]
async fn a_rejected_keepalive_connection_is_closed_after_its_400() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let mut s = TcpStream::connect(("127.0.0.1", rig.port)).await.unwrap();
    let junk = "POST /v1/lan HTTP/1.1\r\nhost: x\r\ncontent-length: 2\r\n\r\n{}";
    s.write_all(junk.as_bytes()).await.unwrap();
    let (status, head, body) = tokio::time::timeout(Duration::from_secs(2), read_response(&mut s))
        .await
        .expect("closed by the server, not held");
    assert_eq!((status, body.as_str()), (400, "{}"));
    assert!(head.contains("connection: close"), "{head}");
    // A good request on a fresh connection is still served (and keeps its keep-alive).
    let (status, _, _) = call(&rig, &cfg, "ping", "{}").await;
    assert_eq!(status, 200);
}

/// F5: a replay inside the freshness window is refused even after more hold polls than the old 512-entry
/// FIFO held (the loopback `answer-poll` churned it in ~150 s per hold).
#[tokio::test(flavor = "current_thread")]
async fn a_replay_is_refused_after_heavy_answer_poll_churn() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let first = sealed(&cfg, "ping", "replay-me", "{}");
    assert_eq!(raw(rig.port, "POST", LAN_PATH, &first).await.0, 200);
    for i in 0..700 {
        let poll = sealed(
            &cfg,
            "answer-poll",
            &format!("poll-{i}"),
            r#"{"requestId":"r1"}"#,
        );
        assert_eq!(raw(rig.port, "POST", LAN_PATH, &poll).await.0, 200);
    }
    assert_eq!(raw(rig.port, "POST", LAN_PATH, &first).await.0, 400);
    assert!(rig.trace().contains(r#""why":"replay""#));
}

/// NOM-253 (plan D82): a hold's `answer-poll` is fresh for 10 s, which is what keeps every hold's nonces
/// inside the loopback replay window; a phone op of the same age is still fresh for its 120 s.
#[tokio::test(flavor = "current_thread")]
async fn an_answer_poll_is_fresh_for_ten_seconds_and_a_phone_op_for_two_minutes() {
    let cfg = config();
    let rig = start(Some(&cfg)).await;
    let aged = |op: &str, age: i64, payload: &str| {
        let inner = envelope(op, &nonce_for_tests(), now_ms() - age, payload);
        seal_request_for_tests(&lan_key(&cfg), &inner).unwrap()
    };
    let poll = r#"{"requestId":"r1"}"#;
    for (op, age, payload, want) in [
        ("answer-poll", 9_000, poll, 200),
        ("answer-poll", 11_000, poll, 400),
        ("ping", 11_000, "{}", 200),
        ("ping", 100_000, "{}", 200),
    ] {
        let body = aged(op, age, payload);
        assert_eq!(
            raw(rig.port, "POST", LAN_PATH, &body).await.0,
            want,
            "{op} {age} ms old"
        );
    }
    assert!(rig.trace().contains(r#""result":"reject","why":"stale"}"#));
}

/// I4: an unpaired listener still opens the body (under a throwaway key) before refusing, so `unpaired`
/// costs what `decrypt` costs. Observable here only as the same opaque 400 and its trace reason.
#[tokio::test(flavor = "current_thread")]
async fn unpaired_and_wrong_key_rejections_are_the_same_400() {
    let cfg = config();
    let unpaired = start(None).await;
    let paired = start(Some(&config_with(OTHER, 9, "http://127.0.0.1:9"))).await;
    let body = sealed(&cfg, "ping", "n", "{}");
    for rig in [&unpaired, &paired] {
        let (status, head, text) = raw(rig.port, "POST", LAN_PATH, &body).await;
        assert_eq!((status, text.as_str()), (400, "{}"));
        assert!(head.contains("connection: close"));
    }
    assert!(unpaired.trace().contains(r#""why":"unpaired""#));
    assert!(paired.trace().contains(r#""why":"decrypt""#));
}

/// I2: the echo credentials are republished exactly when a field changes (the PC secret included), compared
/// in place instead of through a formatted `url|pairing|secret` scratch string.
#[tokio::test(flavor = "current_thread")]
async fn echo_credentials_follow_every_field_and_nothing_else() {
    let cfg = config();
    let mut rig = start(Some(&cfg)).await;
    let first = rig.listener.auth.borrow().clone().unwrap();
    rig.listener.sync(Some(&config()));
    assert!(
        Arc::ptr_eq(&first, rig.listener.auth.borrow().as_ref().unwrap()),
        "unchanged"
    );
    let rotated = parse_config(&format!(
        r#"{{"url":"http://127.0.0.1:9","pairingId":"{PAIRING}","pcSecret":"secret2","e2eKeyB64":"{}"}}"#,
        b64::encode_url(&[7; 32])
    ))
    .unwrap();
    rig.listener.sync(Some(&rotated));
    assert_eq!(
        rig.listener
            .auth
            .borrow()
            .as_ref()
            .unwrap()
            .pc_secret
            .expose(),
        "secret2"
    );
    rig.listener.sync(None);
    assert!(rig.listener.auth.borrow().is_none());
}

/// TR-76: the LAN service never writes to the console. Its only output is `session-trace.log` lines
/// `{ts,pid,event:"lan",…}`. Structurally: no file of the `lan` module names a print macro, `dbg!` or the
/// process's stdout/stderr, and none opts out of the crate's `print_stdout`/`print_stderr` lints.
/// Behaviourally: a rejected request leaves only such trace lines. (TypeScript's argv `test` sniff that
/// silenced the trace under a test runner is not ported: planned difference D3.)
#[tokio::test(flavor = "current_thread")]
async fn the_lan_service_writes_only_trace_lines_never_the_console() {
    fn sources(dir: &std::path::Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with(file!()) {
                let text = std::fs::read_to_string(&path).unwrap();
                out.push((path, text));
            }
        }
    }
    let mut files = Vec::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lan"),
        &mut files,
    );
    assert!(files.iter().any(|(p, _)| p.ends_with("lan/listener.rs")));
    for (path, text) in &files {
        for banned in [
            "println!",
            "eprintln!",
            "print!(",
            "eprint!(",
            "dbg!(",
            "io::stdout",
            "io::stderr",
            "clippy::print_",
        ] {
            assert!(
                !text.contains(banned),
                "{} names `{banned}`",
                path.display()
            );
        }
    }

    let cfg = config();
    let rig = start(None).await;
    expect_opaque(&rig, "POST", LAN_PATH, &sealed(&cfg, "ping", "u1", "{}")).await;
    let trace = rig.trace();
    assert_ne!(trace.lines().count(), 0);
    for line in trace.lines() {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys[..3], ["ts", "pid", "event"], "{line}");
        assert_eq!(v["event"], "lan", "{line}");
    }
}
