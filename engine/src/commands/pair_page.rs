//! The local pairing page `pair.html` (`core/pair-page.ts`, `core/icon-data.ts`): one self-contained,
//! light/dark themed document with the QR (the Nomo logo overlaid dead-centre), the click-to-reveal
//! one-time code with a copy button, a countdown from the baked `expiresAt`, and, with `poll`, a live
//! status poll that flips the card to "Paired successfully" on claim (or "expired" on a 404).
//!
//! The page carries the QR secret, the code and `pcSecret`: `pair` writes it 0600 and every completion or
//! teardown deletes it. Strict CSP: inline only, `connect-src` = the worker origin (or `'none'`).
//! Every template piece below is TypeScript's text verbatim; `spec/vectors/ledger-pair-page.json` pins
//! the whole document byte for byte.

/// The page's live-status poll parameters (`PairPageOptions.poll`).
#[derive(Debug, Clone, Copy)]
pub struct PagePoll<'a> {
    /// The worker base URL, no trailing slash.
    pub worker_url: &'a str,
    pub pairing_id: &'a str,
    pub pc_secret: &'a str,
}

/// `PairPageOptions`.
#[derive(Debug, Clone, Copy)]
pub struct PairPage<'a> {
    /// The QR as a complete `<svg …>…</svg>` string, embedded verbatim.
    pub svg: &'a str,
    /// The one-time code, or `None` (QR-only: the code section is hidden). An empty code hides it too,
    /// as TypeScript's falsy test did.
    pub code: Option<&'a str>,
    /// Epoch ms the pairing expires.
    pub expires_at: i64,
    pub poll: Option<PagePoll<'a>>,
}

/// The Nomo app icon (`assets/icon.png`, 256x256) as a base64 PNG data URI, copied from
/// `core/icon-data.ts`.
const NOMO_ICON_DATA_URI: &str = include_str!("nomo-icon.datauri");

const CLIPBOARD_ICON: &str = r#"<svg class="ic" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>"#;
const CHECK_ICON: &str = r#"<svg class="ic" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="20 6 9 17 4 12"/></svg>"#;
const CODE_SECTION_0: &str = r#"
      <div class="or">or enter the code</div>
      <div class="code-row">
        <span class="code code-hidden" id="code" aria-label="one-time pairing code (hidden)">"#;
const CODE_SECTION_1: &str = r#"</span>
        <button class="copy" id="copy" type="button" aria-label="Copy the code" title="Copy the code">"#;
const CODE_SECTION_2: &str = r#"</button>
      </div>
      <button class="reveal" id="reveal" type="button" aria-expanded="false" aria-controls="code">Tap to reveal code</button>
      <p class="hint">In the Nomo app: <b>Sessions</b> → <b>Pair a Computer</b> → scan the QR, or tap <b>“Enter code”</b>.</p>"#;
const NO_CODE_SECTION: &str = r#"
      <p class="hint">In the Nomo app: <b>Sessions</b> → <b>Pair a Computer</b> → point the camera at the QR.</p>"#;
const POLL_0: &str = r"
    polling = true;
    var poll = {
      url: ";
const POLL_1: &str = r#" + "/v1/cc/pair/status?p=" + "#;
const POLL_2: &str = r",
      auth: ";
const POLL_3: &str = r#"
    };
    // state "claimed" → swap the whole card to a success state; stop polling + the countdown, and drop
    // the QR/code with it (the secrets are no longer needed on screen).
    function paired() {
      if (!polling) return;
      polling = false;
      if (pollIv) clearInterval(pollIv);
      clearInterval(iv);
      var card = document.getElementById("card");
      card.classList.add("done");
      card.innerHTML =
        '<div class="check" aria-hidden="true">✓</div>' +
        '<h1>Paired successfully</h1>' +
        "#;
/// The success card's last line(s). Windows (NOM-339): Windows 11 puts a new tray icon in the hidden-icons
/// overflow, and there is no supported way for a program to promote it (Nomo never writes `IsPromoted`), so the
/// page says how to show it. Windows (NOM-347): a few seconds after the claim the helper opens its LAN socket,
/// which is when Windows Defender Firewall asks about `nomo.exe` (it has no version resource, so that is the
/// name the dialog shows); the card is still on screen, so it says what the dialog is and what to choose.
const PAIRED_NOTE: &str = if cfg!(windows) {
    r#"'<p class="sub">You can close this window.</p>' +
        '<p class="sub">Windows may ask whether to allow nomo.exe on your networks. Tick Private networks only, then choose Allow access, so your phone can connect directly on your home Wi-Fi. Cancel is fine too: your phone then connects through the cloud.</p>' +
        '<p class="sub">Can’t see Nomo Desktop’s icon by the clock? Click ^ (Show hidden icons), or turn it on in Settings › Personalization › Taskbar › Other system tray icons.</p>';"#
} else {
    r#"'<p class="sub">You can close this window.</p>';"#
};
const POLL_4: &str = r#"
    }
    // GET {workerURL}/v1/cc/pair/status?p={pairingId} with the x-cc-auth header (worker serves CORS for
    // this route). 404 → the pending record is gone (expired) → expire(). Network / CORS blips are
    // swallowed so an offline page keeps trying quietly; only a 404 is terminal.
    function pollOnce() {
      if (!polling) return;
      fetch(poll.url, { headers: { "x-cc-auth": poll.auth }, cache: "no-store" })
        .then(function (r) {
          if (r.status === 404) { expire(); return null; }
          if (!r.ok) return null; // transient server hiccup — keep polling
          return r.json();
        })
        .then(function (body) { if (body && body.state === "claimed") paired(); })
        .catch(function () { /* offline / CORS blip — keep trying quietly */ });
    }
    pollIv = setInterval(pollOnce, 3000);
    pollOnce();"#;
/// The CSP up to its `connect-src` value.
const CSP_HEAD: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src ";
const PAGE_0: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content=""#;
const PAGE_1: &str = r#"">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Pair with Nomo</title>
<style>
  :root {
    --bg: #f4f4f5; --card: #ffffff; --fg: #18181b; --muted: #71717a;
    --border: #e4e4e7; --accent: #6366f1; --code-bg: #f4f4f5; --shadow: rgba(0,0,0,.08);
    --ok: #16a34a;
  }
  @media (prefers-color-scheme: dark) {
    :root {
      --bg: #09090b; --card: #18181b; --fg: #fafafa; --muted: #a1a1aa;
      --border: #27272a; --accent: #818cf8; --code-bg: #27272a; --shadow: rgba(0,0,0,.5);
      --ok: #22c55e;
    }
  }
  * { box-sizing: border-box; }
  html, body { margin: 0; height: 100%; }
  body {
    background: var(--bg); color: var(--fg);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
    display: flex; align-items: center; justify-content: center; padding: 24px;
    -webkit-font-smoothing: antialiased;
  }
  .card {
    background: var(--card); border: 1px solid var(--border); border-radius: 20px;
    box-shadow: 0 12px 40px var(--shadow);
    padding: 40px; max-width: 400px; width: 100%; text-align: center;
  }
  h1 { font-size: 22px; font-weight: 650; margin: 0 0 4px; letter-spacing: -0.01em; }
  .sub { color: var(--muted); font-size: 14px; margin: 0 0 28px; }
  .qr-tile {
    position: relative;
    background: #ffffff; border-radius: 16px; padding: 16px;
    display: inline-block; line-height: 0; box-shadow: 0 2px 10px var(--shadow);
  }
  .qr-tile svg { width: 232px; height: 232px; display: block; }
  /* Nomo logo overlaid dead-centre on a rounded white tile. The pairing-v3 QR renders at EC level L
     (~7% recovery — the e= ephemeral key pushes it past level-Q capacity), so the tile + its white
     halo are kept to ~46px on the 232px symbol (~4% of the area), safely inside L's budget with margin. */
  .logo {
    position: absolute; top: 50%; left: 50%; transform: translate(-50%, -50%);
    width: 42px; height: 42px; border-radius: 10px; background: #ffffff;
    box-shadow: 0 0 0 2px #ffffff, 0 1px 4px rgba(0,0,0,.18);
    display: flex; align-items: center; justify-content: center; line-height: 0;
  }
  .logo img { width: 32px; height: 32px; border-radius: 8px; display: block; }
  .or {
    color: var(--muted); font-size: 12px; text-transform: uppercase; letter-spacing: 0.08em;
    margin: 26px 0 10px; font-weight: 600;
  }
  .code-row { display: flex; align-items: stretch; gap: 8px; }
  .code {
    flex: 1 1 auto; min-width: 0;
    font-family: ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace;
    font-size: 19px; font-weight: 600; color: var(--fg);
    background: var(--code-bg); border: 1px solid var(--border); border-radius: 12px;
    padding: 12px 12px; word-break: break-word; line-height: 1.35;
    display: flex; align-items: center; justify-content: center; text-align: center;
  }
  .copy {
    flex: 0 0 auto; cursor: pointer; color: #ffffff;
    background: var(--accent); border: none; border-radius: 12px;
    width: 48px; display: flex; align-items: center; justify-content: center;
    transition: background .15s, opacity .15s;
  }
  .copy:hover { opacity: .92; }
  .copy.copied { background: var(--ok); }
  .copy .ic { display: block; }
  /* Click-to-reveal: the code is blurred + unselectable until "Tap to reveal code" is pressed. */
  .code.code-hidden { filter: blur(7px); user-select: none; }
  .reveal {
    display: block; width: 100%; margin: 10px 0 0; padding: 9px 12px;
    font-size: 13px; font-weight: 600; color: var(--accent);
    background: transparent; border: 1px dashed var(--border); border-radius: 10px; cursor: pointer;
  }
  .reveal:hover { background: var(--code-bg); }
  .hint { color: var(--muted); font-size: 13px; line-height: 1.5; margin: 20px 0 0; }
  .hint b { color: var(--fg); font-weight: 600; }
  .timer {
    margin-top: 24px; font-size: 13px; color: var(--muted);
    padding-top: 20px; border-top: 1px solid var(--border);
  }
  .timer #count { font-variant-numeric: tabular-nums; font-weight: 600; color: var(--accent); }
  .timer.expired { color: #ef4444; }
  .timer.expired #count { color: #ef4444; }
  /* Success state (swapped in on claim). */
  .card.done { padding-top: 48px; padding-bottom: 48px; }
  .check {
    width: 72px; height: 72px; margin: 0 auto 20px; border-radius: 50%;
    background: var(--ok); color: #ffffff; font-size: 40px; font-weight: 700;
    display: flex; align-items: center; justify-content: center; line-height: 0;
  }
</style>
</head>
<body>
  <main class="card" id="card">
    <h1>Pair with Nomo</h1>
    <p class="sub">Scan this with the Nomo app on your iPhone.</p>
    <div class="qr-tile" id="qr-wrap">"#;
const PAGE_2: &str = r#"<div class="logo"><img src=""#;
const PAGE_3: &str = r#"" alt="Nomo"></div></div>
    <div id="code-block">"#;
const PAGE_4: &str = r#"
    </div>
    <div class="timer" id="timer">
      Expires in <span id="count">10:00</span>
    </div>
  </main>
<script>
  (function () {
    var expiresAt = "#;
const PAGE_5: &str = r#";
    var timer = document.getElementById("timer");
    var count = document.getElementById("count");
    var pollIv = null;   // the poll interval handle (set by the poll block below, if any)
    var polling = false; // true only while the poll block is actively polling

    // Expired state: the countdown hit zero OR the poll saw a 404. Stop everything and hide the QR +
    // code (the secrets are dead). Defined once here so it's safe with OR without the poll block.
    function expire() {
      polling = false;
      if (pollIv) clearInterval(pollIv);
      clearInterval(iv);
      var qr = document.getElementById("qr-wrap"); if (qr) qr.style.display = "none";
      var cb = document.getElementById("code-block"); if (cb) cb.style.display = "none";
      timer.classList.add("expired");
      timer.textContent = "Code expired — run /nomo-cc:pair again for a fresh one.";
    }
    function tick() {
      var ms = expiresAt - Date.now();
      if (ms <= 0) {
        clearInterval(iv);
        expire();
        return;
      }
      var total = Math.floor(ms / 1000);
      var m = Math.floor(total / 60);
      var s = total % 60;
      count.textContent = m + ":" + (s < 10 ? "0" : "") + s;
    }

    // Click-to-reveal: the code starts blurred; pressing the button toggles the blur + swaps its own
    // label ("Tap to reveal code" ↔ "Tap to hide code") and aria-expanded, so a screen-shared window
    // doesn't show the code by default. Keyboard-operable — it's a real <button>.
    var revealBtn = document.getElementById("reveal");
    var codeEl = document.getElementById("code");
    if (revealBtn && codeEl) {
      revealBtn.addEventListener("click", function () {
        var hidden = codeEl.classList.toggle("code-hidden");
        revealBtn.textContent = hidden ? "Tap to reveal code" : "Tap to hide code";
        revealBtn.setAttribute("aria-expanded", hidden ? "false" : "true");
        codeEl.setAttribute("aria-label", hidden ? "one-time pairing code (hidden)" : "one-time pairing code");
      });
    }

    // Copy button: clipboard API first (best-effort), execCommand fallback (file:// pages may block the
    // async clipboard API). Flashes "Copied ✓" for ~1.5s.
    var copyBtn = document.getElementById("copy");
    var codeEl = document.getElementById("code");
    if (copyBtn && codeEl) {
      var CLIP = copyBtn.innerHTML;           // the idle clipboard glyph (as rendered)
      var CHECK = "#;
const PAGE_6: &str = r#";       // swapped in on a successful copy
      copyBtn.addEventListener("click", function () {
        var text = codeEl.textContent || "";
        var done = function () {
          copyBtn.classList.add("copied");
          copyBtn.innerHTML = CHECK;          // clipboard → checkmark feedback
          copyBtn.setAttribute("aria-label", "Copied");
          setTimeout(function () {
            copyBtn.classList.remove("copied");
            copyBtn.innerHTML = CLIP;
            copyBtn.setAttribute("aria-label", "Copy the code");
          }, 1500);
        };
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(done, function () { legacyCopy(text, done); });
        } else {
          legacyCopy(text, done);
        }
      });
    }
    function legacyCopy(text, done) {
      try {
        var ta = document.createElement("textarea");
        ta.value = text;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.focus();
        ta.select();
        document.execCommand("copy");
        document.body.removeChild(ta);
        done();
      } catch (e) { /* clipboard unavailable — the code is still visible to type */ }
    }
    "#;
const PAGE_7: &str = r"

    var iv = setInterval(tick, 250);
    tick();
  })();
</script>
</body>
</html>
";

/// `esc`: the minimal HTML escape for text interpolated into the page.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `jsStr`: `JSON.stringify(s)` with every `<` as `<`, so a value can never close the `<script>`.
fn js_str(s: &str) -> String {
    // Serialising a string cannot fail.
    crate::base::json::to_js_json(s)
        .unwrap_or_default()
        .replace('<', "\\u003c")
}

/// `new URL(workerURL).origin`. A URL that does not parse gets `'none'` (TypeScript threw, crashing
/// `pair` after the pending config was written; unreachable in practice, since `/pair/start` was just
/// fetched from the same URL). D56.
fn connect_src(poll: Option<&PagePoll<'_>>) -> String {
    poll.and_then(|p| url::Url::parse(p.worker_url).ok())
        .map_or_else(|| "'none'".to_owned(), |u| u.origin().ascii_serialization())
}

/// `renderPairPage(opts)`.
pub fn render_pair_page(page: &PairPage<'_>) -> String {
    let code_section = match page.code.filter(|c| !c.is_empty()) {
        Some(code) => [
            CODE_SECTION_0,
            &esc(code),
            CODE_SECTION_1,
            CLIPBOARD_ICON,
            CODE_SECTION_2,
        ]
        .concat(),
        None => NO_CODE_SECTION.to_owned(),
    };
    let poll_script = page.poll.map_or_else(String::new, |p| {
        [
            POLL_0,
            &js_str(p.worker_url),
            POLL_1,
            &js_str(p.pairing_id),
            POLL_2,
            &js_str(p.pc_secret),
            POLL_3,
            PAIRED_NOTE,
            POLL_4,
        ]
        .concat()
    });
    let csp = format!("{CSP_HEAD}{}", connect_src(page.poll.as_ref()));
    [
        PAGE_0,
        &esc(&csp),
        PAGE_1,
        page.svg,
        PAGE_2,
        NOMO_ICON_DATA_URI,
        PAGE_3,
        &code_section,
        PAGE_4,
        &page.expires_at.to_string(),
        PAGE_5,
        &js_str(CHECK_ICON),
        PAGE_6,
        &poll_script,
        PAGE_7,
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_pair_page_vectors_equal_typescript() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../spec/vectors/ledger-pair-page.json"
        );
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let rows = v["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        for row in rows {
            let input = &row["input"];
            let poll = input.get("poll").map(|p| PagePoll {
                worker_url: p["workerURL"].as_str().unwrap(),
                pairing_id: p["pairingId"].as_str().unwrap(),
                pc_secret: p["pcSecret"].as_str().unwrap(),
            });
            let page = PairPage {
                svg: input["svg"].as_str().unwrap(),
                code: input["code"].as_str(),
                expires_at: input["expiresAt"].as_i64().unwrap(),
                poll,
            };
            // The TypeScript page, plus Windows' tray-icon hint (NOM-339) on Windows.
            let expected = row["expected"].as_str().unwrap().replace(
                r#"'<p class="sub">You can close this window.</p>';"#,
                PAIRED_NOTE,
            );
            assert_eq!(render_pair_page(&page), expected, "{}", row["name"]);
        }
    }

    #[test]
    fn origin_drops_the_path_and_default_port_and_an_unparseable_url_connects_nowhere() {
        let poll = |worker_url| PagePoll {
            worker_url,
            pairing_id: "p",
            pc_secret: "s",
        };
        assert_eq!(
            connect_src(Some(&poll("https://W.test:443/x/</script>"))),
            "https://w.test"
        );
        assert_eq!(
            connect_src(Some(&poll("http://127.0.0.1:8787"))),
            "http://127.0.0.1:8787"
        );
        assert_eq!(connect_src(Some(&poll("not a url"))), "'none'");
        assert_eq!(connect_src(None), "'none'");
    }

    #[test]
    fn an_empty_code_hides_the_code_section_like_null() {
        let page = |code| {
            render_pair_page(&PairPage {
                svg: "<svg/>",
                code,
                expires_at: 1,
                poll: None,
            })
        };
        assert_eq!(page(Some("")), page(None));
        assert!(!page(None).contains("Tap to reveal code</button>"));
    }
}
