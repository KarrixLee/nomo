//! The pairing page and its QR on arbitrary values: the code (from the relay's `channel`), the worker URL
//! (`NOMO_WORKER_URL`), the pairing id, the secret and the QR payload. Must never panic, and a code or poll
//! value must never break out of its HTML text or `<script>` literal.
#![no_main]

use libfuzzer_sys::fuzz_target;
use nomo::commands::pair_page::{PagePoll, PairPage, render_pair_page};
use nomo::commands::qr::{EcLevel, render_qr_svg};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    // Four fields separated by NUL; missing ones are empty.
    let mut fields = text.split('\0');
    let mut next = || fields.next().unwrap_or("");
    let (code, worker_url, pairing_id, pc_secret) = (next(), next(), next(), next());
    let svg = render_qr_svg(&text, EcLevel::Q).unwrap_or_default();
    let page = render_pair_page(&PairPage {
        svg: &svg,
        code: Some(code),
        expires_at: i64::from(data.first().copied().unwrap_or(0)),
        poll: Some(PagePoll { worker_url, pairing_id, pc_secret }),
    });
    // Exactly one `</script` (the page's own): no value closes the script element early.
    assert_eq!(page.to_ascii_lowercase().matches("</script").count(), 1);
    // The code is HTML-escaped: no raw `<` from it reaches the document.
    if !code.is_empty() {
        assert!(!page.contains(&format!(">{code}</span>")) || !code.contains('<'));
    }
});
