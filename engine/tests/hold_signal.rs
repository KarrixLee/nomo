//! Plan 5.6 D18: a signal wakes every wait of an approval hold at once. TypeScript wakes only the poll
//! sleep, so a SIGTERM during the fresh-session re-ask wait (~4 s at production cadence) is noticed only when
//! the wait ends. Here the same scenario as BS-HD-61 (a) runs at production cadence against a tiny relay:
//! the first card answers `hold:false` on a young row, SIGTERM lands in the re-ask wait, and the hold must
//! withdraw the card and exit 0 within a second, with no second card and nothing on stdout.

// Unix only: Windows has no SIGTERM (console signals for the hold are NOM-328).
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One recorded request: method and path.
type Seen = (String, String);

/// A relay that answers every decision POST `{"hold":false}` and everything else `{}`, reporting each
/// request line to `seen`.
fn relay(seen: mpsc::Sender<Seen>) -> u16 {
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
                let reply = if method == "POST" && path == "/v1/cc/decision" {
                    r#"{"hold":false}"#
                } else {
                    "{}"
                };
                let _ = seen.send((method, path));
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
fn a_signal_in_the_re_ask_wait_ends_the_hold_at_once() {
    let dir = std::env::temp_dir().join(format!("nomo-hold-signal-{}", std::process::id()));
    let cc = dir.join("cc");
    std::fs::create_dir_all(cc.join("sessions")).unwrap();
    let (tx, rx) = mpsc::channel();
    let port = relay(tx);
    std::fs::write(
        cc.join("config.json"),
        format!(
            r#"{{"url":"http://127.0.0.1:{port}","pairingId":"00112233445566778899aabbccddeeff","pcSecret":"secret","e2eKeyB64":"JWpAzMPLtMczjV_iv7964vAh1GpxqZwNmpNfSOmm_iI","machineName":"Test Mac"}}"#
        ),
    )
    .unwrap();
    // A young working row: the worker's hold:false is re-asked once after the ~4 s wait.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    std::fs::write(
        cc.join("sessions/s1.json"),
        format!(r#"{{"op":"update","prio":0,"lastEvent":"working","ts":{now}}}"#),
    )
    .unwrap();
    let mut hold = Command::new(env!("CARGO_BIN_EXE_nomo"))
        .arg("cc-permission")
        .env("NOMO_CC_DIR", &cc)
        .env("HOME", &dir)
        .env_remove("NOMO_HOLD_POLL_MS")
        .env_remove("CURSOR_VERSION")
        .env_remove("DEVIN_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    hold.stdin
        .take()
        .unwrap()
        .write_all(br#"{"session_id":"s1","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"rm -rf build"},"permission_mode":"default"}"#)
        .unwrap();
    let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(first, ("POST".to_owned(), "/v1/cc/decision".to_owned()));
    std::thread::sleep(Duration::from_millis(300)); // inside the ~4 s re-ask wait
    let signalled = Instant::now();
    assert!(
        Command::new("kill")
            .args(["-TERM", &hold.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let output = hold.wait_with_output().unwrap();
    let took = signalled.elapsed();

    assert!(output.status.success());
    assert_eq!(output.stdout, b"");
    assert!(
        took < Duration::from_millis(1500),
        "the signal woke the wait: exited {took:?} after it (TypeScript: ~3.7 s)"
    );
    let rest: Vec<Seen> = rx.try_iter().collect();
    assert_eq!(
        rest,
        vec![("POST".to_owned(), "/v1/cc/decision/resolve".to_owned())],
        "no second card; the first one withdrawn"
    );
    let trace = std::fs::read_to_string(cc.join("permission-trace.log")).unwrap();
    for event in [
        r#""event":"signal","signal":"SIGTERM""#,
        r#""event":"exit","reason":"abandoned","seq":0"#,
        r#""event":"withdraw","reason":"abandoned","seq":0,"resolveSent":true,"status":200"#,
        r#""event":"exit-event","code":0"#,
    ] {
        assert!(trace.contains(event), "{event} missing from:\n{trace}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
