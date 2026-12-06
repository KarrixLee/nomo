//! The Codex proxy's server side, hostile: arbitrary bytes into the handshake-response parser and into
//! the frame decoder, before and after the upgrade, in arbitrary chunkings. Nothing may panic, and the
//! decoder's buffer never grows past its cap (it refuses instead).
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::codex_bridge::transport::{Decoder, parse_upgrade_response, websocket_accept};

fuzz_target!(|data: &[u8]| {
    let Some((&split, rest)) = data.split_first() else { return };
    let _ = parse_upgrade_response(rest, &websocket_accept("k"));

    // Raw bytes before the upgrade, in two chunks.
    let mut out = Vec::new();
    let at = usize::from(split).min(rest.len());
    let (a, b) = rest.split_at(at);
    let mut d = Decoder::new("k");
    if d.push(a, &mut out).is_ok() {
        let _ = d.push(b, &mut out);
    }

    // The same bytes as server frames after a valid upgrade.
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        websocket_accept("k")
    );
    let mut d = Decoder::new("k");
    out.clear();
    if d.push(response.as_bytes(), &mut out).is_ok() {
        for chunk in rest.chunks(usize::from(split).max(1)) {
            if d.push(chunk, &mut out).is_err() {
                break;
            }
        }
    }
});
