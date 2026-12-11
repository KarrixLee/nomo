//! `pair`: the computer's side of pairing, in two phases plus the Codex notify wiring (`entries/pair.ts`).
//!
//! - `pair` (default), the FAST start: mint the pairing, register it, write a PENDING config (QR secret,
//!   ephemeral ratchet key and `codeIkm`, 0600), write the self-contained themed `pair.html` (QR +
//!   click-to-reveal one-time code), open it in the browser and exit within a couple of seconds. It also
//!   starts the helper, so the pairing still completes if the wait step never runs.
//! - `pair --show-code`: the escape hatch for someone who cannot open a browser AT ALL (headless, SSH):
//!   no QR, no page; the one-time code is printed instead.
//! - `pair wait [--timeout <s>]`: poll until the phone claims (up to 10 min), complete, ack, and print
//!   `Paired with … ✓`.
//! - `pair wire-notify [<plugin-root>]`: the idempotent Codex notify backstop wiring.
//!
//! The split exists because Claude Code's Bash tool shows nothing until a process exits: a foreground
//! 10-minute poll would hide the page-opened line. NO QR art and no `nomo://pair` URL ever reach stdout
//! (stdout lands in greppable agent transcripts); the code does only on an explicit `--show-code`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use zeroize::Zeroizing;

use super::pair_code::random_code_words;
use super::pair_page::{PagePoll, PairPage, render_pair_page};
use super::print;
use super::qr::{EcLevel, render_qr_svg};
use crate::base::config::{self, PairingId, PcSecret};
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{js_number_text, parse_object, to_js_json};
use crate::base::jsstr::js_parse_int;
use crate::base::paths::{StatePaths, codex_home, process_env};
use crate::base::seams::Seams;
use crate::base::tier;
use crate::crypto::kem::KemKeyPair;
use crate::crypto::pairing::EphemeralKeyPair;
use crate::crypto::{self, b64, kdf};
use crate::helper::ownership::ensure_helper;
use crate::helper::pairing_heal::{
    CompleteOpts, PairPoll, complete_pending_pairing, remove_pending_config,
};
use crate::hook::notify_wire::{
    NotifyLine, config_toml_write_path, nomo_notify_program, parse_notify_from_toml,
    replace_notify_in_toml, wire_notify_array,
};
use crate::wire::relay::{self, Auth, HeaderValue, Method, RelayClient, Request};

/// The production worker (`DEFAULT_WORKER_URL`). A developer's build only: override with `NOMO_WORKER_URL`
/// (wrangler dev, staging); a release build always pairs here (NOM-389).
pub const DEFAULT_WORKER_URL: &str = "https://api.nomo.gg";
/// `POLL_INTERVAL_MS`.
const POLL_INTERVAL: Duration = Duration::from_millis(3000);
/// `MAX_WAIT_MS`, the worker's 10-minute pending-pairing TTL.
const MAX_WAIT_MS: i64 = 600_000;
/// `FETCH_TIMEOUT_MS`: every network call has its own ceiling, so a hung socket cannot stall the window.
const FETCH_TIMEOUT: Duration = Duration::from_millis(10_000);
/// `ACK_ATTEMPTS`.
const ACK_ATTEMPTS: u32 = 3;

const USAGE: &str = "usage: pair [wait [--timeout <seconds>]] [wire-notify [<plugin-root>]] [--show-code] [--check]  — pair this machine with the Nomo app (opens a browser page with the QR + click-to-reveal code; --show-code is for when you can't open a browser at all — it skips the QR/page and prints the one-time code to the terminal instead; wire-notify idempotently wires the Codex notify backstop into config.toml)";
const NO_PAIRING: &str = "No pairing in progress — run /nomo-cc:pair first.";
const WINDOW_EXPIRED: &str = "Pairing window expired (10 minutes) with no phone claiming it — run /nomo-cc:pair again when ready.";

/// The entry. The dispatch order is TypeScript's `process.argv.includes` checks.
pub fn main(args: &[String]) -> i32 {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--check") {
        print(USAGE);
        return 0;
    }
    let env = PairEnv::from_process();
    if let Some(i) = args.iter().position(|a| a == "wire-notify") {
        let root = args
            .get(i + 1)
            .filter(|r| !r.is_empty() && !r.starts_with("--"))
            .map_or_else(crate::cli::plugin_root, String::to_owned);
        return wire_notify(&env, &root);
    }
    // D16: a linked (or special) config.json is never read or replaced behind the user's back (the new
    // pairing's rename would silently swap a dotfile manager's link for a file). Say why, change nothing.
    if let Some(problem) = fsx::state_file_problem(&env.paths.config()) {
        print(&format!(
            "{} Nothing was changed.",
            super::refused_file_line(env.paths.root(), "config.json", problem, "run pair again")
        ));
        return 1;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail("could not start its runtime");
    };
    let Ok(client) = RelayClient::new() else {
        return fail("could not build its HTTP client");
    };
    if has("wait") {
        runtime.block_on(pair_wait(&env, &client, parse_timeout_ms(args)))
    } else {
        runtime.block_on(pair_start(&env, &client, has("--show-code")))
    }
}

/// Where TypeScript dies of an uncaught exception (an unwritable config or page, a non-JSON status
/// answer), Bun prints a stack trace on stderr and exits 1. One plain stderr line instead; stdout is the
/// same (D59).
fn fail(what: &str) -> i32 {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "nomo pair: {what}");
    1
}

/// What the phases read from the process.
struct PairEnv {
    paths: StatePaths,
    seams: Seams,
    /// `NOMO_WORKER_URL ?? DEFAULT_WORKER_URL`, one trailing `/` removed. The variable: a developer's build
    /// only.
    worker_url: String,
    home: String,
    codex_home: String,
    /// `NOMO_NO_OPEN=1`: never launch a browser (tests; a developer's build only, headless users have
    /// `pair --show-code`).
    no_open: bool,
}

impl PairEnv {
    fn from_process() -> Self {
        let url = process_env("NOMO_WORKER_URL").unwrap_or_else(|| DEFAULT_WORKER_URL.to_owned());
        Self {
            paths: StatePaths::from_env(&process_env),
            seams: Seams::from_env(&process_env),
            worker_url: url.strip_suffix('/').unwrap_or(&url).to_owned(),
            home: process_env("HOME").unwrap_or_default(),
            codex_home: codex_home(&process_env),
            no_open: process_env("NOMO_NO_OPEN").as_deref() == Some("1"),
        }
    }

    fn now_ms(&self) -> i64 {
        self.seams.clock.now().0
    }
}

/// `parseTimeoutMs`: `--timeout <seconds>` as ms, when `parseInt` gives a positive number.
fn parse_timeout_ms(args: &[String]) -> Option<f64> {
    let i = args.iter().position(|a| a == "--timeout")?;
    let seconds = js_parse_int(args.get(i + 1).map_or("", String::as_str))?;
    (seconds.is_finite() && seconds > 0.0).then_some(seconds * 1000.0)
}

// ── phase 1: the fast start ─────────────────────────────────────────────────────────────────────

/// The `/pair/start` body, in TypeScript's key order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StartBody<'a> {
    pairing_id: &'a str,
    pc_auth_hash: &'a str,
    pc_eph_pub: &'a str,
    /// The ML-KEM-768 encapsulation key for the hybrid ratchet (pairing v4). Old workers ignore it.
    pc_kem_ek: &'a str,
}

/// The pending `config.json`: `url, pairingId, pcSecret, qrSecretB64, pcEphPrivB64, pcKemDkB64, codeIkmB64?,
/// createdAt`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingOut<'a> {
    url: &'a str,
    pairing_id: &'a str,
    pc_secret: &'a str,
    qr_secret_b64: &'a str,
    pc_eph_priv_b64: &'a str,
    pc_kem_dk_b64: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code_ikm_b64: Option<&'a str>,
    created_at: i64,
}

/// The freshly minted secrets of one attempt.
struct Minted {
    pairing_id: String,
    pc_secret: Zeroizing<String>,
    qr_secret: Zeroizing<[u8; 16]>,
    eph: EphemeralKeyPair,
    kem: KemKeyPair,
}

fn mint() -> Result<Minted, crypto::CryptoError> {
    Ok(Minted {
        pairing_id: crypto::hex(&crypto::random_bytes::<16>()?),
        pc_secret: Zeroizing::new(b64::encode_url(
            Zeroizing::new(crypto::random_bytes::<24>()?).as_ref(),
        )),
        // Never sent to the worker: it rides only in the QR.
        qr_secret: Zeroizing::new(crypto::random_bytes::<16>()?),
        // The private half is persisted 0600 (wait / the helper finish the ratchet); the public half is in
        // the `/pair/start` body and the QR `e=`: a public key, safe for the blind worker to relay.
        eph: EphemeralKeyPair::generate()?,
        // The same split for the ML-KEM-768 half of the hybrid ratchet (NOM-243): the decapsulation key is
        // persisted 0600, the encapsulation key goes to the worker (too big for the QR; the phone fetches it).
        kem: KemKeyPair::generate()?,
    })
}

/// `pairStart`: register the pairing, persist the PENDING config, open the page (or print the code under
/// `--show-code`) and return. Exit code: 0 = success, wait next.
async fn pair_start(env: &PairEnv, client: &RelayClient, show_code: bool) -> i32 {
    // A leftover page embedding an old (now revoked) QR secret or code must never be reused.
    fsx::remove_if_present(&env.paths.pair_html());
    let Ok(m) = mint() else {
        return fail("could not read the system's random source");
    };
    // POST /pair/start BEFORE revoking any existing pairing: a failed start must not nuke a healthy
    // pairing (the old revoke-then-start bug left the user unpaired on a transient failure).
    let reply = match register(env, client, &m).await {
        Ok(reply) => reply,
        Err(code) => return code,
    };

    // A pairing-v2 worker assigns a numeric `channel` (>= 1), the routing prefix of the typeable code. An
    // old worker (absent, not a number, no JSON body) gets the QR alone and a config with no codeIkm. The
    // code STRING is shown on the page only; codeIkm is persisted so `wait` / the helper can complete a
    // code claim without redoing the 600k-round PBKDF2.
    let code = match start_channel(&reply) {
        Some(channel) => {
            let mut random2 = crypto::random_bytes::<2>;
            let Ok(words) = random_code_words(&mut random2) else {
                return fail("could not read the system's random source");
            };
            let Ok(ikm) = kdf::derive_code_ikm(&words, &m.pairing_id) else {
                return fail("could not derive the code key");
            };
            Some((code_string(channel, &words), ikm))
        }
        None => None,
    };

    // The pairing about to be replaced (completed, or an abandoned pending one: both own a claimable server
    // record), read BEFORE the write below overwrites it.
    let previous = read_config_text(&env.paths.config()).and_then(|raw| revoke_creds(&raw));

    // Persisted BEFORE the page opens, so `wait` or the helper can finish even if this process is killed
    // the instant after. Owner-only: it is key material.
    if let Err(what) = write_pending(env, &m, code.as_ref().map(|(_, ikm)| ikm)) {
        return fail(what);
    }
    // /start succeeded AND the new config is on disk: NOW revoke the old pairing. Never before the write
    // (NOM-265): a write that failed after the revoke left config.json naming a pairing the worker no
    // longer knew, so a healthy pairing was lost to a full disk or a read-only folder.
    if let Some(previous) = previous {
        revoke_existing(client, &previous).await;
    }
    // The old pairing's tier must not leak into this one (completion sets it from the claim).
    tier::clear_free_mode(&env.paths);
    // The helper completes a claimed-but-pending config if `wait` never runs (Ctrl-C, closed terminal).
    ensure_helper(&env.paths.watchdog_pid(), env.seams.skip_helper);
    // Windows (NOM-328): no hook ever starts the helper there, so Nomo Desktop must run once paired: it adds
    // the start at sign-in and keeps the helper running. It waits for this pairing to complete.
    #[cfg(windows)]
    if !env.seams.skip_helper
        && let Some(installed) =
            crate::desktop::install::installed(&crate::base::paths::process_env)
    {
        // Only this build's companion: an older one would start an older helper beside this pairing. Never
        // from an elevated terminal: it would run elevated, out of a normal uninstall's reach.
        if crate::desktop::install::starts_elevated(&crate::base::paths::process_env) {
            print(crate::desktop::install::NOT_STARTED_ELEVATED);
        } else if crate::desktop::install::is_this_build(&installed.dir) {
            // Best-effort: without it the helper still runs until it idles out, and nothing else restarts
            // it until the next pairing (or sign-in, once the companion added its Run value).
            let _ = crate::desktop::install::start_companion(&installed.companion);
        } else {
            print(
                "Nomo Desktop was not started: the copy on this computer is a different build. Run `nomo setup` to update it.",
            );
        }
    }

    let code = code.as_ref().map(|(c, _)| c.as_str());
    // `--show-code` skips the browser only when there IS a code to read instead (an old worker has none,
    // and then the QR is the only way in).
    if let (true, Some(code)) = (show_code, code) {
        print(&format!("One-time code: {code} · expires in 10 min"));
        print(
            "No browser page was opened (--show-code). Enter the code in the Nomo app: Sessions → \"Pair a Computer\" → \"Enter code\".",
        );
        return 0;
    }
    show_page(env, &m, code)
}

/// The `/pair/start` POST: the reply body on a 2xx; otherwise the one error line is printed and the exit
/// code returned. Nothing is written on any failure.
async fn register(env: &PairEnv, client: &RelayClient, m: &Minted) -> Result<String, i32> {
    let body = to_js_json(&StartBody {
        pairing_id: &m.pairing_id,
        pc_auth_hash: &kdf::sha256_hex(&m.pc_secret),
        pc_eph_pub: &b64::encode_url(&m.eph.public_sec1),
        pc_kem_ek: &b64::encode_url(&m.kem.ek),
    })
    .map_err(|_| fail("could not encode the pairing request"))?;
    let start = Request {
        method: Method::Post,
        url: format!("{}/v1/cc/pair/start", env.worker_url),
        headers: vec![(
            "content-type",
            HeaderValue::Plain("application/json".to_owned()),
        )],
        body: Some(bytes::Bytes::from(body)),
        timeout: FETCH_TIMEOUT,
    };
    let Ok(response) = client.send(&start).await else {
        print(&format!(
            "Could not reach the worker at {} — check your network and try again.",
            env.worker_url
        ));
        return Err(1);
    };
    match response.status {
        200..=299 => Ok(response.body_text().into_owned()),
        429 => {
            print("Too many pairing attempts from this network — wait an hour and try again.");
            Err(1)
        }
        409 => {
            print("Pairing id collision with an existing pairing — just run pair again.");
            Err(1)
        }
        status => {
            print(&format!(
                "The worker rejected the pairing request (HTTP {status}) — try again."
            ));
            Err(1)
        }
    }
}

/// Write the PENDING `config.json` (0600, atomic). `Err` names what failed.
fn write_pending(
    env: &PairEnv,
    m: &Minted,
    code_ikm: Option<&crypto::SymmetricKey>,
) -> Result<(), &'static str> {
    let qr_b64 = Zeroizing::new(b64::encode_url(m.qr_secret.as_ref()));
    let priv_b64 = Zeroizing::new(b64::encode_url(&m.eph.private_pkcs8));
    let kem_b64 = Zeroizing::new(b64::encode_url(&m.kem.dk));
    let ikm_b64 = code_ikm.map(|ikm| Zeroizing::new(b64::encode_url(ikm.expose())));
    let pending = PendingOut {
        url: &env.worker_url,
        pairing_id: &m.pairing_id,
        pc_secret: &m.pc_secret,
        qr_secret_b64: &qr_b64,
        pc_eph_priv_b64: &priv_b64,
        pc_kem_dk_b64: &kem_b64,
        code_ikm_b64: ikm_b64.as_ref().map(|s| s.as_str()),
        // Bounds the helper's self-heal to the QR's 10-minute lifetime.
        created_at: env.now_ms(),
    };
    let text = to_js_json(&pending)
        .map(Zeroizing::new)
        .map_err(|_| "could not encode the pending config")?;
    fsx::atomic_write(&env.paths.config(), text.as_bytes(), Some(MODE_OWNER_ONLY))
        .map_err(|_| "could not write config.json")?;
    // A fresh key of ours replaces whatever the folder held while it was open to others (D98): the
    // warning `status-cmd` gave for that is answered.
    fsx::remove_if_present(&env.paths.folder_was_open());
    Ok(())
}

/// Write the 0600 pairing page, open it, and print the three (or two) lines.
///
/// SECURITY (E2E, blind worker): the QR carries qrSecret and the page the code, the HKDF inputs the worker
/// must never see. Both live ONLY on this page, deleted the moment pairing completes; nothing secret (no
/// QR art, no `nomo://pair` URL, no code words) is ever printed.
fn show_page(env: &PairEnv, m: &Minted, code: Option<&str>) -> i32 {
    let html = env.paths.pair_html();
    let url = build_pair_url(
        &env.worker_url,
        &m.pairing_id,
        m.qr_secret.as_ref(),
        &m.eph.public_sec1,
    );
    // Q leaves room for the centred logo; render_qr_svg falls back to L when the payload needs it.
    let Some(svg) = render_qr_svg(&url, EcLevel::Q) else {
        return fail("the pairing link is too long for a QR code");
    };
    let page = render_pair_page(&PairPage {
        svg: &svg,
        code,
        expires_at: env.now_ms() + MAX_WAIT_MS,
        // The page polls the worker itself and flips to "Paired ✓" / "expired". pcSecret already lives in
        // config.json (same folder, same 0600), and the page is deleted on completion.
        poll: Some(PagePoll {
            worker_url: &env.worker_url,
            pairing_id: &m.pairing_id,
            pc_secret: &m.pc_secret,
        }),
    });
    if fsx::atomic_write(&html, page.as_bytes(), Some(MODE_OWNER_ONLY)).is_err() {
        return fail("could not write pair.html");
    }
    if !env.no_open && open_in_browser(&html) {
        print("Pairing page opened in your browser.");
    } else {
        print(&format!(
            "Open this file in a browser: {}",
            html.to_string_lossy()
        ));
    }
    print(
        "This expires in 10 minutes. Keep this session open — the next step waits for your phone.",
    );
    // Hidden on the page too (click to reveal); say how to see it either way.
    if code.is_some() {
        print(
            "The one-time code is hidden for privacy — click \"Tap to reveal code\" on the pairing page. If you can't open a browser, re-run with --show-code to read it in the terminal instead.",
        );
    }
    0
}

/// The `channel` of a `/pair/start` answer: a JSON number that is an integer >= 1
/// (`Number.isInteger(c) && c >= 1`), as the double JavaScript holds. A stranger can reach this (the relay's
/// reply), so it is fuzzed (`fuzz_targets/pair_start.rs`).
pub fn start_channel(body: &str) -> Option<f64> {
    let c = parse_object(body)?.get("channel")?.as_f64()?;
    (c.is_finite() && c.fract() == 0.0 && c >= 1.0).then_some(c)
}

/// `formatCodeString(channel, words)`: `<channel>-w1-…-w6`, lowercased, the channel printed as JavaScript
/// prints the number (`1e+21` for an absurd one, never a Rust float form).
pub fn code_string(channel: f64, words: &[&str]) -> String {
    format!("{}-{}", js_number_text(channel), words.join("-")).to_lowercase()
}

/// `buildPairURL`: `nomo://pair?v=1[&u=<b64url(utf8 url)>]&p=<id>&s=<b64url(qrSecret)>&e=<b64url(pub)>`.
/// `u` is omitted for the production worker (the app fills in the same constant): the b64url URL is over
/// half the payload, so dropping it keeps the production QR small even with the 87-char `e=`.
pub fn build_pair_url(
    worker_url: &str,
    pairing_id: &str,
    qr_secret: &[u8],
    pc_eph_pub: &[u8],
) -> String {
    let u = if worker_url == DEFAULT_WORKER_URL {
        String::new()
    } else {
        format!("&u={}", b64::encode_url(worker_url.as_bytes()))
    };
    format!(
        "nomo://pair?v=1{u}&p={pairing_id}&s={}&e={}",
        b64::encode_url(qr_secret),
        b64::encode_url(pc_eph_pub)
    )
}

/// `openInBrowser`: `open` (macOS) / `xdg-open` (Linux) / `explorer.exe` (Windows, NOM-331: it opens the
/// file with the default browser), detached and never waited on. `false` on any other platform or a spawn
/// failure: the caller prints the saved path instead.
fn open_in_browser(path: &Path) -> bool {
    let Some(program) = browser_program() else {
        return false;
    };
    std::process::Command::new(program)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// The program that opens a file or a URL in the default browser (the pairing page here, Nomo Desktop's Help):
/// `None` on any other platform, or a Linux without `xdg-open`. Never a PATH lookup from the user's project
/// folder (plan D86): macOS's `open` and Windows' Explorer are fixed, `xdg-open` is resolved on an absolute
/// PATH entry.
pub fn browser_program() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(PathBuf::from("/usr/bin/open"))
    } else if cfg!(target_os = "linux") {
        crate::base::program::find_program("xdg-open", &crate::base::paths::process_env).ok()
    } else if cfg!(windows) {
        Some(windows_folder(&crate::base::paths::process_env).join("explorer.exe"))
    } else {
        None
    }
}

/// The Windows folder: `SystemRoot` when it is a full DRIVE path (`X:\` or `X:/`), else its usual place. Never a
/// relative path (it would resolve against the folder we run in) nor a network share (`\\host\share`): Windows
/// itself is always on a local drive, so a share there is not the system's own folder.
fn windows_folder(env: &impl crate::base::paths::EnvLookup) -> PathBuf {
    env("SystemRoot")
        .filter(|v| {
            matches!(v.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
        })
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
}

/// What a revoke presents, from EITHER a completed or a still-pending config (`revokeCreds`; unpair's
/// and re-pair's copy are one function here).
#[derive(Debug)]
pub struct RevokeCreds {
    pub url: String,
    pub pairing_id: PairingId,
    pub pc_secret: PcSecret,
}

/// `revokeCreds(raw)`: `None` for a corrupt or pre-v2 config (nothing to present).
pub fn revoke_creds(raw: &str) -> Option<RevokeCreds> {
    if let Some(c) = config::parse_config(raw) {
        return Some(RevokeCreds {
            url: c.url,
            pairing_id: c.pairing_id,
            pc_secret: c.pc_secret,
        });
    }
    config::parse_pending_config(raw).map(|p| RevokeCreds {
        url: p.url,
        pairing_id: p.pairing_id,
        pc_secret: p.pc_secret,
    })
}

/// `POST <url>/v1/cc/pair/revoke` with `x-cc-pairing, x-cc-auth`, no body.
pub fn revoke_request(creds: &RevokeCreds, timeout: Duration) -> Request {
    let auth = Auth {
        pairing_id: &creds.pairing_id,
        pc_secret: &creds.pc_secret,
    };
    Request {
        method: Method::Post,
        url: format!("{}/v1/cc/pair/revoke", creds.url),
        headers: relay::auth_headers(auth).into(),
        body: None,
        timeout,
    }
}

/// `readFile(path, "utf8")` of `config.json` (a command, not the hook path), read as every state file is:
/// never through a link, never a FIFO, at most [`config::CONFIG_READ_LIMIT`] (plan D16, D93). Wiped on drop.
pub fn read_config_text(path: &Path) -> Option<Zeroizing<String>> {
    fsx::read_limited(path, config::CONFIG_READ_LIMIT)
        .ok()
        .map(Zeroizing::new)
}

/// `revokeExisting`: best-effort revoke of the pairing just replaced, so the worker keeps no orphan (an
/// unclaimed pending record squats 600 s, a claimed-but-unacked one 24 h). No previous config, or a
/// corrupt / pre-v2 one, has nothing to revoke. Any failure is ignored: an unreachable worker must not block
/// re-pairing.
async fn revoke_existing(client: &RelayClient, creds: &RevokeCreds) {
    print(&format!(
        "Revoking the previous pairing (pairing {}…) before starting fresh.",
        creds.pairing_id.as_str().get(..8).unwrap_or_default()
    ));
    let _ = client.send(&revoke_request(creds, FETCH_TIMEOUT)).await;
}

// ── phase 2: the wait ───────────────────────────────────────────────────────────────────────────

/// The completed config on disk, if `config.json` now is one.
fn read_completed(path: &Path) -> Option<config::Config> {
    config::parse_config(&read_config_text(path)?)
}

fn print_paired(c: &config::Config) {
    match &c.machine_name {
        Some(name) => print(&format!("Paired with {name} ✓")),
        None => print("Paired ✓"),
    }
}

/// `pairWait`: poll until the phone claims (up to 10 min), completing and acking on claim.
async fn pair_wait(env: &PairEnv, client: &RelayClient, soft_timeout_ms: Option<f64>) -> i32 {
    let config_path = env.paths.config();
    let Some(raw) = read_config_text(&config_path) else {
        print(NO_PAIRING);
        return 1;
    };
    // Already completed (the helper, or a prior wait, finished it): nothing to do.
    if config::parse_config(&raw).is_some() {
        print("This machine is already paired ✓");
        return 0;
    }
    let Some(pending) = config::parse_pending_config(&raw) else {
        print(NO_PAIRING);
        return 1;
    };
    drop(raw);

    print("Waiting for your phone to scan the QR…");
    let opts = CompleteOpts {
        timeout: FETCH_TIMEOUT,
        ack_attempts: ACK_ATTEMPTS,
        skip_helper: env.seams.skip_helper,
    };
    // `--timeout` bounds the loop (the Codex flow); the QR's real TTL below always uses the full window.
    #[expect(
        clippy::cast_precision_loss,
        reason = "MAX_WAIT_MS is an exact small integer"
    )]
    let max_wait = MAX_WAIT_MS as f64;
    let bound = soft_timeout_ms.map_or(max_wait, |t| t.min(max_wait));
    #[expect(clippy::cast_precision_loss, reason = "a fixed 3000 ms interval")]
    let step = POLL_INTERVAL.as_millis() as f64;
    let mut waited = 0.0;
    while waited < bound {
        // (1) The race check FIRST: whoever completed the pairing (this wait or the helper) wrote the
        // completed form, so a completed config means success. This is what stops us losing the race to
        // the helper and then spinning to a false 10-minute expiry.
        if let Some(done) = read_completed(&config_path) {
            print_paired(&done);
            return 0;
        }
        // (2) Past the QR's lifetime (from when the start minted it) the record is gone at the worker,
        // however long THIS wait has run. Older configs without createdAt fall to the loop's own bound.
        if pending
            .created_at
            .is_some_and(|created| env.now_ms() - created.0 >= MAX_WAIT_MS)
        {
            remove_pending_config(&env.paths, &pending.pairing_id);
            print(WINDOW_EXPIRED);
            return 1;
        }
        let poll =
            complete_pending_pairing(client, &env.paths, &pending, opts, env.seams.clock.now())
                .await;
        match poll {
            // A 2xx answer that is not JSON: TypeScript's `res.json()` throws out of the command.
            None => return fail("the worker's status answer was not JSON"),
            Some(PairPoll::Completed { device_name }) => {
                print(&format!("Paired with {device_name} ✓"));
                return 0;
            }
            Some(PairPoll::AlreadyCompleted | PairPoll::Gone) => {
                // No claimable record for us: a concurrent completer acked it, or it expired. Completed on
                // disk = success; otherwise it is genuinely gone, so status stops saying "waiting".
                if let Some(done) = read_completed(&config_path) {
                    print_paired(&done);
                    return 0;
                }
                remove_pending_config(&env.paths, &pending.pairing_id);
                print(
                    "The pairing expired or was removed before a phone claimed it — run /nomo-cc:pair again.",
                );
                return 1;
            }
            Some(PairPoll::Tampered) => {
                print(
                    "The phone's response could not be decrypted — the QR may have been tampered with. Run /nomo-cc:pair again.",
                );
                return 1;
            }
            Some(PairPoll::Rejected { status }) => {
                print(&format!(
                    "The worker rejected the status poll (HTTP {status}) — run /nomo-cc:pair again."
                ));
                return 1;
            }
            // Transient: keep polling until the window closes.
            Some(PairPoll::Pending | PairPoll::Network) => {}
        }
        tokio::time::sleep(POLL_INTERVAL).await;
        waited += step;
    }

    // A bounded wait that ran out is NOT an error in the Codex flow: the QR is live for its full 10 min
    // and the helper completes the pairing the moment the phone scans.
    if soft_timeout_ms.is_some() {
        print(
            "Still waiting for the scan — pairing completes automatically in the background once you scan; check with the status command.",
        );
        return 0;
    }
    print(WINDOW_EXPIRED);
    1
}

// ── wire-notify ─────────────────────────────────────────────────────────────────────────────────
//
// Replaces the skill's old "hand-edit config.toml" step. Hand edits re-wrapped an already-wrapped notify
// on every re-pair (and third-party installers re-embedded nomo via `--previous-notify`), compounding into
// a nested chain that double-fired every turn. This computes the ONE correct value and rewrites the file
// only when it changes (backing the previous file up to `config.toml.bak-nomo` once).

/// `ensureNotifyProgram`: make sure the stable shim exists before `config.toml` points at it. Normally
/// redundant (run.sh installs it on every invocation), but `config.toml` never gets a second chance. Never
/// overwrites an existing shim (a newer one may be there; run.sh owns that discipline).
fn ensure_notify_program(root: &str, program: &str) -> bool {
    #[cfg(unix)]
    if rustix::fs::access(program, rustix::fs::Access::EXEC_OK).is_ok() {
        return true;
    }
    let program = Path::new(program);
    let dir_ready = program
        .parent()
        .is_none_or(|dir| fsx::create_dir_all_mode(dir, 0o700).is_ok());
    dir_ready
        && std::fs::read(Path::new(root).join("scripts").join("hook-shim.sh")).is_ok_and(|shim| {
            let text = String::from_utf8_lossy(&shim);
            fsx::atomic_write(program, text.as_bytes(), Some(0o700)).is_ok()
        })
}

/// `wireNotify`: wire (or refresh) the Codex notify backstop. Exit 1 only when an existing notify is a
/// shape that cannot safely be rewritten (it is never clobbered).
fn wire_notify(env: &PairEnv, root: &str) -> i32 {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    let toml_path = format!("{}/config.toml", env.codex_home);
    let program = nomo_notify_program(&env.home);
    let installed = ensure_notify_program(root, &program);
    // No config.toml yet reads as empty.
    let toml = std::fs::read(&toml_path).map_or_else(
        |_| String::new(),
        |b| String::from_utf8_lossy(&b).into_owned(),
    );
    let current = match parse_notify_from_toml(&toml) {
        // An assignment that is not a one-line string array: rewriting blind could corrupt the user's
        // config, so refuse and hand back the exact value to set.
        NotifyLine::Unparseable => {
            print(&format!(
                "Couldn't safely parse the existing notify line in {toml_path} — set it manually to:"
            ));
            print(&format!(
                "notify = [\"{program}\", \"codex-notify\", \"--\", <your original notify command…>]"
            ));
            return 1;
        }
        NotifyLine::Absent => None,
        NotifyLine::Array(v) => Some(v),
    };
    let next = wire_notify_array(current.as_deref(), &program);
    if current.as_ref() == Some(&next) {
        print("Codex notify backstop already wired — no change.");
        return 0;
    }
    // Keep the file's permission bits (it may hold MCP API keys): the atomic rename would not, and the
    // backup would leak a 0644 duplicate. 0600 for a new file.
    #[cfg(unix)]
    let mode = std::fs::metadata(&toml_path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    // No permission bits on Windows: the mode is unused there, and the file inherits its folder's access list.
    #[cfg(windows)]
    let mode = fsx::MODE_OWNER_ONLY;
    // One-time backup of the pre-change file, never overwritten by later runs.
    if !toml.is_empty() {
        let bak = format!("{toml_path}.bak-nomo");
        if std::fs::read(&bak).is_err()
            && fsx::atomic_write(Path::new(&bak), toml.as_bytes(), Some(mode)).is_err()
        {
            return fail("could not write config.toml.bak-nomo");
        }
    }
    let written = config_toml_write_path(Path::new(&toml_path)).and_then(|target| {
        fsx::atomic_write(
            &target,
            replace_notify_in_toml(&toml, &next).as_bytes(),
            Some(mode),
        )
    });
    if written.is_err() {
        return fail("could not write config.toml");
    }
    print(if next.iter().any(|a| a == "--") {
        "Codex notify backstop wired (your original notify command is preserved and still runs)."
    } else {
        "Codex notify backstop wired."
    });
    // Only ever a warning: run.sh installs the shim on the next hook, so this machine still self-heals.
    if !installed {
        print(&format!(
            "Note: {program} isn't installed yet — it appears on the next Codex hook."
        ));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pairing page opens through `<Windows folder>\explorer.exe` (NOM-331): `SystemRoot` only when it names
    /// one place whatever the current folder and drive, else `C:\Windows`.
    #[test]
    fn the_windows_folder_is_systemroot_only_when_it_is_a_full_path() {
        let at = |v: Option<&'static str>| {
            windows_folder(&move |k: &str| v.filter(|_| k == "SystemRoot").map(str::to_owned))
        };
        let usual = PathBuf::from(r"C:\Windows");
        assert_eq!(at(None), usual);
        assert_eq!(at(Some("Windows")), usual, "a relative SystemRoot");
        assert_eq!(at(Some(r"\Windows")), usual, "on whatever drive is current");
        assert_eq!(at(Some("D:Win")), usual, "relative to D:'s current folder");
        assert_eq!(at(Some(r"\\host\share\Windows")), usual, "a network share");
        assert_eq!(at(Some("/win")), usual);
        for full in [r"D:\Win", "d:/Win"] {
            assert_eq!(at(Some(full)), PathBuf::from(full));
        }
    }

    #[test]
    fn the_pair_url_omits_u_for_the_production_worker() {
        let p = "0123456789abcdef0123456789abcdef";
        let url = build_pair_url(DEFAULT_WORKER_URL, p, &[0u8; 16], &[4u8; 65]);
        assert!(url.starts_with(&format!(
            "nomo://pair?v=1&p={p}&s=AAAAAAAAAAAAAAAAAAAAAA&e=BAQE"
        )));
        assert_eq!(url.len(), 165);
        let staging = build_pair_url("http://127.0.0.1:8787", p, &[0u8; 16], &[4u8; 65]);
        assert!(staging.starts_with("nomo://pair?v=1&u=aHR0cDovLzEyNy4wLjAuMTo4Nzg3&p="));
    }

    #[test]
    fn the_channel_is_a_js_integer_of_at_least_one() {
        assert_eq!(start_channel(r#"{"channel":7}"#), Some(7.0));
        assert_eq!(start_channel(r#"{"channel":7.0}"#), Some(7.0));
        for body in [
            "",
            "{}",
            "[]",
            r#"{"channel":0}"#,
            r#"{"channel":1.5}"#,
            r#"{"channel":"7"}"#,
            r#"{"channel":-3}"#,
            r#"{"channel":null}"#,
            r#"{"channel":1e400}"#,
        ] {
            assert_eq!(start_channel(body), None, "{body}");
        }
        assert_eq!(code_string(7.0, &["A", "b"]), "7-a-b");
        // As JavaScript prints the number.
        assert_eq!(code_string(1e21, &["zoo"]), "1e+21-zoo");
    }

    #[test]
    fn timeout_is_parse_int_seconds() {
        let a = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            parse_timeout_ms(&a(&["wait", "--timeout", "5"])),
            Some(5000.0)
        );
        assert_eq!(
            parse_timeout_ms(&a(&["wait", "--timeout", "2.9s"])),
            Some(2000.0)
        );
        assert_eq!(parse_timeout_ms(&a(&["wait", "--timeout", "0"])), None);
        assert_eq!(parse_timeout_ms(&a(&["wait", "--timeout"])), None);
        assert_eq!(parse_timeout_ms(&a(&["wait"])), None);
    }

    /// `spec/vectors/ledger-pair-url.json`: `buildPairURL` (`u=` omitted exactly for the production worker).
    #[test]
    fn ledger_pair_url_vectors() {
        use crate::crypto::vectors::{bytes_at, rows, str_at};
        for r in rows("ledger-pair-url.json") {
            assert_eq!(
                build_pair_url(
                    str_at(&r, "/input/workerUrl"),
                    str_at(&r, "/input/pairingId"),
                    &bytes_at(&r, "/input/qrSecretHex"),
                    &bytes_at(&r, "/input/pcEphPubHex"),
                ),
                str_at(&r, "/expected"),
                "{}",
                str_at(&r, "/name")
            );
        }
    }
}
