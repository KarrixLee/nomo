//! A Claude hold on Windows whose Claude Code dies (its window closed) withdraws its card (device pass
//! 2026-12-12). Windows has no signal for the hold (NOM-328), so the parent's death is the hold's `abandoned`,
//! as SIGTERM is on Unix (`tests/hold_signal.rs`). Here `cmd.exe` stands in for Claude Code: the hold runs
//! under it, the test kills it, and the hold must exit `abandoned`, withdraw the card and print nothing.

#![cfg(windows)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod support;

/// A relay that holds every card (`{"hold":true}`), keeps it pending, and reports each request path.
fn relay(seen: mpsc::Sender<String>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let (method, path) = (
                    parts.next().unwrap_or("").to_owned(),
                    parts.next().unwrap_or("").to_owned(),
                );
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let reply = match (method.as_str(), path.as_str()) {
                    ("POST", "/v1/cc/decision") => r#"{"hold":true}"#,
                    ("GET", p) if p.starts_with("/v1/cc/decision/") => r#"{"status":"pending"}"#,
                    _ => "{}",
                };
                let _ = seen.send(format!("{method} {path}"));
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            });
        }
    });
    port
}

#[test]
fn a_claude_hold_whose_parent_dies_withdraws_its_card() {
    let sandbox = support::Sandbox::new("hold-parent");
    let cc = sandbox.cc();
    std::fs::create_dir_all(cc.join("sessions")).unwrap();
    let (tx, rx) = mpsc::channel();
    let port = relay(tx);
    std::fs::write(
        cc.join("config.json"),
        format!(
            r#"{{"url":"http://127.0.0.1:{port}","pairingId":"00112233445566778899aabbccddeeff","pcSecret":"secret","e2eKeyB64":"JWpAzMPLtMczjV_iv7964vAh1GpxqZwNmpNfSOmm_iI","machineName":"Test PC"}}"#
        ),
    )
    .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    std::fs::write(
        cc.join("sessions/s1.json"),
        format!(
            r#"{{"op":"update","prio":1,"lastEvent":"needsAttention","ts":{}}}"#,
            now - 600_000
        ),
    )
    .unwrap();
    let mut parent = sandbox
        .nomo_under_cmd("cc-permission")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    parent
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"PowerShell","tool_input":{"command":"Set-Content test.txt hello"},"permission_mode":"default"}"#)
        .unwrap(); // dropped here: the hold reads its stdin to the end

    // The hold is polling: its parent is still there, so it keeps the card. Production cadence (~3.4 s a round):
    // `cargo test` builds a release-kind engine, which ignores the `NOMO_HOLD_POLL_MS` seam (NOM-389).
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut polls = 0_usize;
    while polls < 2 {
        let seen = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the hold never polled");
        assert_ne!(
            seen, "POST /v1/cc/decision/resolve",
            "withdrawn while its parent lived"
        );
        polls += usize::from(seen.starts_with("GET /v1/cc/decision/"));
    }

    parent.kill().unwrap(); // TerminateProcess: no handler runs, like a closed window
    parent.wait().unwrap();
    let killed = Instant::now();
    let resolved = loop {
        let seen = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the card was never withdrawn after the parent died");
        if seen == "POST /v1/cc/decision/resolve" {
            break killed.elapsed();
        }
    };
    let trace_path = cc.join("permission-trace.log");
    let ended = Instant::now() + Duration::from_secs(10);
    let trace = loop {
        let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
        if trace.contains(r#""event":"exit-event""#) || Instant::now() > ended {
            break trace;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Checked once per poll round: within one round (3 s + up to 350 ms jitter) plus the resolve POST.
    assert!(
        resolved < Duration::from_secs(5),
        "withdrawn {resolved:?} after the parent died:\n{trace}"
    );
    for event in [
        r#""event":"exit","reason":"abandoned""#,
        r#""event":"withdraw","reason":"abandoned""#,
        r#""resolveSent":true,"status":200"#,
        r#""event":"exit-event","code":0"#,
    ] {
        assert!(trace.contains(event), "{event} missing from:\n{trace}");
    }
    assert!(
        !trace.contains(r#""event":"emit""#),
        "a dead parent never yields a decision:\n{trace}"
    );
}
