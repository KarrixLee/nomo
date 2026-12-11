//! `nomo update` against a local stand-in for nomo.gg and GitHub: every way a host can lie must leave the
//! install folder as it was.

use super::*;
use crate::base::fsx::testdir::TestDir;
use crate::desktop::install::Installed;
use crate::desktop::update_manifest::DEV_TEST_KEY;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use base64::Engine as _;
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpListener;
use std::sync::mpsc;

/// The fixture's private key (developer-only; its public half is [`DEV_TEST_KEY`]).
fn test_signer() -> EcdsaKeyPair {
    let pem = include_str!("../../../tests/fixtures/update-test-key.pem");
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body)
        .unwrap();
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der).unwrap()
}

/// `json` as a v1 envelope signed by `signer` (the signature covers the format tag and the JSON).
fn envelope(signer: &EcdsaKeyPair, json: &str) -> Vec<u8> {
    let message = [b"nomo-update-v1\n".as_slice(), json.as_bytes()].concat();
    let sig = signer.sign(&SystemRandom::new(), &message).unwrap();
    let mut out = format!(
        "nomo-update-v1 {}\n",
        base64::engine::general_purpose::STANDARD.encode(sig.as_ref())
    )
    .into_bytes();
    out.extend_from_slice(json.as_bytes());
    out
}

const ENGINE: &[u8] = b"engine 2.5.10";
const DESKTOP: &[u8] = b"desktop 2.5.10";
const ISSUED: &str = "2026-12-20T03:00:00Z";
const MANIFEST_PATH: &str = "/update/v1/windows-x86_64.signed";

fn sha(bytes: &[u8]) -> String {
    crate::crypto::hex(&crate::crypto::kdf::sha256(bytes))
}

fn json(version: &str, issued: &str) -> String {
    format!(
        r#"{{"schema":1,"product":"nomo-desktop-windows-x86_64","version":"{version}","build":"1a2b3c","issued":"{issued}","expires":"2027-06-18T03:00:00Z","files_host":"github","engine":{{"sha256":"{}","size":{}}},"desktop":{{"sha256":"{}","size":{}}}}}"#,
        sha(ENGINE),
        ENGINE.len(),
        sha(DESKTOP),
        DESKTOP.len()
    )
}

fn signed(version: &str) -> Vec<u8> {
    envelope(&test_signer(), &json(version, ISSUED))
}

fn good() -> Vec<u8> {
    signed("2.5.10")
}

fn bin_path(version: &str, kind: FileKind) -> String {
    format!(
        "/KarrixLee/nomo/v{version}/plugin/bin/{}",
        Platform::Windows.published_name(kind)
    )
}

fn engine_path() -> String {
    bin_path("2.5.10", FileKind::Engine)
}

fn desktop_path() -> String {
    bin_path("2.5.10", FileKind::Desktop)
}

/// One canned answer.
#[derive(Clone)]
struct Reply {
    status: u16,
    body: Vec<u8>,
    /// Send `Content-Length` (otherwise the body runs to the close).
    length: bool,
    location: Option<String>,
    /// Send this many body bytes, then wait this long before the rest (a slow drip).
    pause: Option<(usize, Duration)>,
}

fn ok(body: &[u8]) -> Reply {
    Reply {
        status: 200,
        body: body.to_vec(),
        length: true,
        location: None,
        pause: None,
    }
}

fn status(status: u16) -> Reply {
    Reply {
        status,
        body: Vec::new(),
        length: true,
        location: None,
        pause: None,
    }
}

/// A stand-in host on 127.0.0.1 (never the real ones): answers each GET by its path (404 for the rest), one
/// connection per request, each on its own thread, and reports every path asked for. It lives until the test
/// binary exits.
fn serve(routes: Vec<(String, Reply)>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (asked, hits) = mpsc::channel();
    let here = origin.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim_end().is_empty() {
                    break;
                }
            }
            let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
            let reply = routes
                .iter()
                .find(|(p, _)| *p == path)
                .map_or_else(|| status(404), |(_, r)| r.clone());
            let _ = asked.send(path);
            let here = here.clone();
            std::thread::spawn(move || {
                let mut head = format!("HTTP/1.1 {} X\r\nconnection: close\r\n", reply.status);
                if reply.length {
                    let _ = write!(head, "content-length: {}\r\n", reply.body.len());
                }
                if let Some(to) = &reply.location {
                    // `{origin}`: this stand-in itself (a redirect to another path of the same host).
                    let _ = write!(head, "location: {}\r\n", to.replace("{origin}", &here));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let (first, wait) = reply.pause.unwrap_or((reply.body.len(), Duration::ZERO));
                let (now, later) = reply.body.split_at(first.min(reply.body.len()));
                let _ = stream.write_all(now);
                let _ = stream.flush();
                std::thread::sleep(wait);
                let _ = stream.write_all(later);
            });
        }
    });
    (origin, hits)
}

/// The good host: the update file at nomo.gg's path, both programs at GitHub's.
fn good_host(envelope: &[u8]) -> Vec<(String, Reply)> {
    vec![
        (MANIFEST_PATH.to_owned(), ok(envelope)),
        (engine_path(), ok(ENGINE)),
        (desktop_path(), ok(DESKTOP)),
    ]
}

fn source(origin: &str, urls: &[String]) -> Source {
    Source {
        platform: Platform::Windows,
        urls: urls.to_vec(),
        keys: &[DEV_TEST_KEY],
        allow_http: true,
        envelope_stall: ENVELOPE_STALL,
        file_stall: FILE_STALL,
        #[cfg(target_os = "macos")]
        app: crate::desktop::mac_app::Checks::production(),
        files_origin: Some(origin.to_owned()),
    }
}

fn manifest_url(origin: &str) -> String {
    format!("{origin}{MANIFEST_PATH}")
}

/// One stand-in host serving `routes`, and a source pointed at it.
fn host(routes: Vec<(String, Reply)>) -> (Source, mpsc::Receiver<String>) {
    let (origin, hits) = serve(routes);
    (source(&origin, &[manifest_url(&origin)]), hits)
}

/// A state folder and an install folder holding an old pair under `2.5.9 aaaa`.
struct Computer {
    /// Held so the folders live as long as the computer.
    _tmp: TestDir,
    paths: StatePaths,
    dir: PathBuf,
}

const OLD_STAMP: &str = "2.5.9 aaaa";

fn computer(tag: &str) -> Computer {
    let tmp = TestDir::new(tag);
    let paths = StatePaths::at(tmp.path().join("state"));
    std::fs::create_dir_all(paths.root()).unwrap();
    let dir = tmp.path().join("Programs").join("Nomo Desktop");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("e"), "engine old").unwrap();
    std::fs::write(src.join("d"), "desktop old").unwrap();
    install::install(&dir, &src.join("e"), &src.join("d")).unwrap();
    std::fs::write(dir.join("build-stamp"), OLD_STAMP).unwrap();
    Computer {
        _tmp: tmp,
        paths,
        dir,
    }
}

impl Computer {
    fn job(&self, install: bool) -> Job<'_> {
        Job {
            dir: &self.dir,
            paths: &self.paths,
            running: Version::parse("2.5.9"),
            install,
            skip_start: true,
            elevated: false,
            background: false,
            now: "2026-12-21T00:00:00Z".parse().unwrap(),
        }
    }

    /// [`run`], taken again while it reads [`Outcome::Busy`]: another test of this binary that forks a child
    /// at that moment holds a copy of our lock until the child execs (as `update`'s tests).
    fn ran(&self, source: &Source, install: bool) -> Ran {
        for _ in 0..50 {
            match run(Some(source), &self.job(install)) {
                Ran {
                    outcome: Outcome::Busy,
                    ..
                } => std::thread::sleep(Duration::from_millis(20)),
                ran => return ran,
            }
        }
        Ran {
            outcome: Outcome::Busy,
            state_error: None,
        }
    }

    fn run(&self, source: &Source, install: bool) -> Outcome {
        self.ran(source, install).outcome
    }

    fn installed(&self) -> (String, String, Option<String>) {
        let i = Installed::at(&self.dir);
        (
            std::fs::read_to_string(i.engine).unwrap(),
            std::fs::read_to_string(i.companion).unwrap(),
            install::installed_build(&self.dir),
        )
    }

    fn staging_left(&self) -> Vec<String> {
        let staging = self.paths.root().join(STAGING_DIR);
        std::fs::read_dir(&staging).map_or_else(
            |_| Vec::new(),
            |d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            },
        )
    }

    fn assert_untouched(&self) {
        assert_eq!(
            self.installed(),
            (
                "engine old".to_owned(),
                "desktop old".to_owned(),
                Some(OLD_STAMP.to_owned())
            )
        );
        assert_eq!(
            self.staging_left(),
            Vec::<String>::new(),
            "downloads left behind"
        );
    }

    fn state(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.paths.root().join(STATE_FILE)).unwrap()).unwrap()
    }

    fn write_state(&self, json: &str) {
        std::fs::write(self.paths.root().join(STATE_FILE), json).unwrap();
    }

    fn trace(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.paths.session_trace())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .filter(|v: &serde_json::Value| v["event"] == "self-update")
            .collect()
    }

    /// Nomo Desktop's copy cannot be written (a folder where its `.new` copy goes): every install fails part
    /// way, after the engine was placed.
    fn block_desktop_copy(&self) {
        let mut blocked = Installed::at(&self.dir).companion.into_os_string();
        blocked.push(".new");
        std::fs::create_dir_all(&blocked).unwrap();
    }
}

fn failed(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed(why) => why,
        other => panic!("not a failure: {other:?}"),
    }
}

fn paths_asked(hits: &mpsc::Receiver<String>) -> Vec<String> {
    hits.try_iter().collect()
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// The whole way: the verified pair is installed under the signed stamp, nothing is left in the staging
/// folder, the state remembers the version and `issued` and no tries, one trace line says so. A second run
/// finds the installed version is the floor now and downloads nothing.
#[test]
fn a_verified_update_installs_under_the_signed_stamp() {
    let pc = computer("selfupd-ok");
    let (src, hits) = host(good_host(&good()));
    assert_eq!(
        pc.ran(&src, true),
        Ran {
            outcome: Outcome::Updated {
                version: v("2.5.10"),
                desktop: DesktopStart::Skipped
            },
            state_error: None
        }
    );
    assert_eq!(
        pc.installed(),
        (
            "engine 2.5.10".to_owned(),
            "desktop 2.5.10".to_owned(),
            Some("2.5.10 1a2b3c".to_owned())
        )
    );
    assert_eq!(
        paths_asked(&hits),
        [MANIFEST_PATH.to_owned(), engine_path(), desktop_path()]
    );
    let state = pc.state();
    assert_eq!(state["highest_version"], "2.5.10");
    assert_eq!(state["highest_issued"], ISSUED);
    assert_eq!(state["fails"], 0);
    assert_eq!(state["tries"], 0);
    assert!(state["tried_version"].is_null(), "{state}");
    assert_eq!(state["last_result"], "updated");
    assert_eq!(state["last_update"], "2026-12-21T00:00:00Z");
    // The scheduler's anchor for the next daily check: the same instant as the `last_ok` text, as an integer.
    let now = pc.job(true).now;
    assert_eq!(state["last_ok"], now.to_string());
    assert_eq!(state["last_ok_ms"], now.as_millisecond());
    let ms = u64::try_from(now.as_millisecond()).unwrap();
    assert_eq!(
        last_ok_at(&pc.paths),
        Some(SystemTime::UNIX_EPOCH + Duration::from_millis(ms))
    );
    let lines = pc.trace();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        (&lines[0]["result"], &lines[0]["from"], &lines[0]["to"]),
        (
            &serde_json::json!("updated"),
            &serde_json::json!("2.5.9"),
            &serde_json::json!("2.5.10")
        )
    );
    assert_eq!(pc.staging_left(), Vec::<String>::new());

    // Still "running 2.5.9" (this process), but 2.5.10 is installed: never downloaded again.
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(paths_asked(&hits), [MANIFEST_PATH.to_owned()]);
}

/// nomo.gg down (a 500): GitHub's copy is used.
#[test]
fn a_failing_first_host_falls_back_to_github() {
    let pc = computer("selfupd-fallback");
    let (down, down_hits) = serve(vec![(MANIFEST_PATH.to_owned(), status(500))]);
    let (origin, hits) = serve(good_host(&good()));
    let src = source(&origin, &[manifest_url(&down), manifest_url(&origin)]);
    assert!(matches!(pc.run(&src, true), Outcome::Updated { .. }));
    assert_eq!(paths_asked(&down_hits).len(), 1);
    assert_eq!(paths_asked(&hits).len(), 3);
}

/// A file no trusted key signed: refused before its JSON is read, nothing downloaded.
#[test]
fn a_bad_signature_downloads_nothing() {
    let pc = computer("selfupd-badsig");
    let stranger = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    let (src, hits) = host(good_host(&envelope(&stranger, &json("2.5.10", ISSUED))));
    let why = failed(pc.run(&src, true));
    assert!(why.contains("no trusted key signed it"), "{why}");
    assert_eq!(paths_asked(&hits).len(), 1, "only the update file");
    pc.assert_untouched();
    assert_eq!(pc.state()["fails"], 1);
    assert!(pc.state()["highest_issued"].is_null(), "nothing verified");
}

/// An older version, one at or under the highest ever installed, or one at the INSTALLED folder's version
/// (newer than the running build): up to date, nothing downloaded.
#[test]
fn a_downgrade_is_never_offered() {
    let pc = computer("selfupd-downgrade");
    let (src, hits) = host(good_host(&signed("2.5.8")));
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(paths_asked(&hits).len(), 1);

    pc.write_state(r#"{"highest_version":"2.6.0"}"#);
    let (src, hits) = host(good_host(&good()));
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(paths_asked(&hits).len(), 1);
    pc.assert_untouched();

    pc.write_state("{}");
    std::fs::write(pc.dir.join("build-stamp"), "2.5.10 zzzz").unwrap();
    let (src, hits) = host(good_host(&good()));
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(
        paths_asked(&hits).len(),
        1,
        "the installed 2.5.10 is the floor"
    );
}

/// A signed file older than one already verified (a replay) is refused, even with a newer version.
#[test]
fn a_replayed_older_file_is_refused() {
    let pc = computer("selfupd-replay");
    pc.write_state(r#"{"highest_issued":"2026-12-20T03:00:01Z"}"#);
    let (src, hits) = host(good_host(&good()));
    let why = failed(pc.run(&src, true));
    assert!(why.contains("older than one already verified"), "{why}");
    assert_eq!(paths_asked(&hits).len(), 1);
    pc.assert_untouched();
    assert_eq!(
        pc.state()["highest_issued"],
        "2026-12-20T03:00:01Z",
        "the floor never moves down"
    );
}

/// A program whose bytes are not the signed ones (same size) is deleted; the install folder is not touched,
/// and no try is used (a download failure never reaches the install folder).
#[test]
fn a_wrong_hash_installs_nothing() {
    let pc = computer("selfupd-hash");
    let mut routes = good_host(&good());
    routes[2].1 = ok(b"desktop 2.5.1X");
    let (src, _hits) = host(routes);
    let why = failed(pc.run(&src, true));
    assert!(why.contains("SHA-256 is not the signed one"), "{why}");
    pc.assert_untouched();
    let state = pc.state();
    assert!(state["bad_version"].is_null(), "{state}");
    assert_eq!(state["tries"], 0, "{state}");
}

/// More bytes than signed: refused by its `Content-Length`, and without one, cut at the signed size.
#[test]
fn an_oversize_file_is_refused() {
    for length in [true, false] {
        let pc = computer("selfupd-size");
        let mut routes = good_host(&good());
        routes[1].1 = Reply {
            length,
            ..ok(b"engine 2.5.10 and then some")
        };
        let (src, _hits) = host(routes);
        let why = failed(pc.run(&src, true));
        assert!(why.contains("over 13 bytes"), "{length}: {why}");
        pc.assert_untouched();
    }
}

/// A host that sends a few bytes and then nothing: cut at the stall limit, not at the 10-minute one.
#[test]
fn a_stalled_download_is_cut_at_the_stall_limit() {
    let pc = computer("selfupd-stall");
    let mut routes = good_host(&good());
    routes[1].1 = Reply {
        pause: Some((4, Duration::from_secs(5))),
        ..ok(ENGINE)
    };
    let (mut src, _hits) = host(routes);
    src.file_stall = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let why = failed(pc.run(&src, true));
    assert!(why.contains("no bytes for 300 ms"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "cut at the stall"
    );
    pc.assert_untouched();
}

/// A redirect is never followed, for the update file or a program: another host is never asked.
#[test]
fn a_redirect_to_another_host_is_not_followed() {
    let pc = computer("selfupd-redirect");
    let (elsewhere, elsewhere_hits) = serve(good_host(&good()));
    let redirect = |path: String| Reply {
        location: Some(format!("{elsewhere}{path}")),
        ..status(302)
    };
    let mut routes = good_host(&good());
    routes[1].1 = redirect(engine_path());
    let (src, _hits) = host(routes);
    let why = failed(pc.run(&src, true));
    assert!(why.contains("HTTP 302"), "{why}");
    pc.assert_untouched();

    let (src, _hits) = host(vec![(
        MANIFEST_PATH.to_owned(),
        redirect(MANIFEST_PATH.to_owned()),
    )]);
    let why = failed(pc.run(&src, true));
    assert!(why.contains("HTTP 302"), "{why}");
    assert_eq!(paths_asked(&elsewhere_hits), Vec::<String>::new());
}

/// Where update files come from. A release build: the real hosts with the owner's keys (nothing while the main
/// key is a placeholder), the seam never read, the test key never trusted. A developer's build: nothing without
/// the seam (the update file never comes from the real hosts), and with it only that URL, only the test key. No source: the run stops before
/// anything.
#[test]
fn the_source_is_the_release_or_a_developers_seam_never_both() {
    let seam = |name: &str| (name == MANIFEST_URL_VAR).then(|| "http://127.0.0.1:9/u".to_owned());
    let none = |_: &str| None;
    assert!(
        manifest::release_keys_configured(),
        "the owner's main key is in"
    );
    // The build's own choice: tests build as a release unless `NOMO_DEV_BUILD=1` is set.
    let expected = if crate::hook::shim_upkeep::DEV_BUILD {
        vec!["http://127.0.0.1:9/u".to_owned()]
    } else {
        Platform::THIS.manifest_urls().map(str::to_owned).to_vec()
    };
    assert_eq!(Source::from_env(&seam).map(|s| s.urls), Some(expected));
    assert!(Source::release(false).is_none());
    assert!(!manifest::release_keys().contains(&DEV_TEST_KEY));
    // Once the owner's key is in: the real hosts, HTTPS only, the owner's keys only.
    let release = Source::release(true).unwrap();
    assert_eq!(
        release.urls,
        Platform::THIS.manifest_urls().map(str::to_owned).to_vec()
    );
    assert_eq!(release.keys, manifest::release_keys());
    assert!(!release.keys.contains(&DEV_TEST_KEY));
    assert!(!release.allow_http);
    assert!(Source::developer(&none).is_none());
    let dev = Source::developer(&seam).unwrap();
    assert_eq!(dev.urls, ["http://127.0.0.1:9/u".to_owned()]);
    assert_eq!(dev.keys, [DEV_TEST_KEY]);

    let pc = computer("selfupd-placeholder");
    assert_eq!(run(None, &pc.job(true)).outcome, Outcome::NotConfigured);
    assert!(!pc.paths.root().join(STATE_FILE).exists());
    pc.assert_untouched();
}

/// A newer engine's field in `update-state.json` survives this one's write, so an older engine never erases
/// it.
#[test]
fn a_newer_engines_state_fields_are_kept() {
    let pc = computer("selfupd-extra");
    pc.write_state(r#"{"highest_issued":"2026-12-01T00:00:00Z","floor_v2":{"min":"2.6.0"}}"#);
    let (src, _hits) = host(good_host(&good()));
    assert!(matches!(pc.run(&src, false), Outcome::Available { .. }));
    let state = pc.state();
    assert_eq!(state["floor_v2"], serde_json::json!({"min": "2.6.0"}));
    assert_eq!(state["highest_issued"], ISSUED);
}

/// The install fails part way (Nomo Desktop's copy cannot be written): the engine already placed goes back,
/// the old stamp stays. Each failure uses a try (recorded before the copy); after `MAX_ATTEMPTS` the version
/// is given up on (nothing downloaded), and a newer version starts over. Not a bad version: an install error
/// is not a health check.
#[test]
fn a_failing_install_rolls_back_and_is_tried_at_most_twice() {
    let pc = computer("selfupd-rollback");
    pc.block_desktop_copy();
    let (src, hits) = host(good_host(&good()));
    let why = failed(pc.run(&src, true));
    assert_ne!(why, "");
    pc.assert_untouched();
    // The new engine was placed, then rolled back: it waits aside for the next install's prune.
    let engine = format!("nomo{}.old-", std::env::consts::EXE_SUFFIX);
    let aside = std::fs::read_dir(&pc.dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&engine))
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(aside, ["engine 2.5.10"], "{why}");
    let state = pc.state();
    assert_eq!(
        (&state["tried_version"], &state["tries"]),
        (&serde_json::json!("2.5.10"), &serde_json::json!(1))
    );
    assert!(state["bad_version"].is_null(), "{state}");
    assert!(state["highest_version"].is_null(), "{state}");

    failed(pc.run(&src, true));
    assert_eq!(pc.state()["tries"], 2);
    let _ = paths_asked(&hits);
    assert_eq!(
        pc.run(&src, true),
        Outcome::GaveUp {
            version: v("2.5.10")
        }
    );
    assert_eq!(
        paths_asked(&hits),
        [MANIFEST_PATH.to_owned()],
        "nothing downloaded"
    );
    assert_eq!(
        pc.run(&src, false),
        Outcome::Available {
            version: v("2.5.10"),
            stale: false
        },
        "--check still says what is published"
    );
    pc.assert_untouched();

    // A newer version gets its own tries.
    let newer = |kind| bin_path("2.5.11", kind);
    let (src, _hits) = host(vec![
        (MANIFEST_PATH.to_owned(), ok(&signed("2.5.11"))),
        (newer(FileKind::Engine), ok(ENGINE)),
        (newer(FileKind::Desktop), ok(DESKTOP)),
    ]);
    failed(pc.run(&src, true));
    let state = pc.state();
    assert_eq!(
        (&state["tried_version"], &state["tries"]),
        (&serde_json::json!("2.5.11"), &serde_json::json!(1))
    );
}

/// A run killed half way through an install left its try on disk: the next run counts the second, and the
/// one after gives up. Nothing about the try lives only in memory.
#[test]
fn a_try_left_by_a_killed_run_counts() {
    let pc = computer("selfupd-killed");
    pc.write_state(r#"{"tried_version":"2.5.10","tries":1}"#);
    pc.block_desktop_copy();
    let (src, _hits) = host(good_host(&good()));
    failed(pc.run(&src, true));
    assert_eq!(
        pc.run(&src, true),
        Outcome::GaveUp {
            version: v("2.5.10")
        }
    );
}

/// The try is written BEFORE the install folder changes: when it cannot be written, nothing is installed.
/// Unix only: a read-only state folder stands in for the failing write.
#[cfg(unix)]
#[test]
fn no_try_recorded_means_no_install() {
    use std::os::unix::fs::PermissionsExt as _;
    let pc = computer("selfupd-norecord");
    // What the run needs to exist already: its download folder and the lock file.
    std::fs::create_dir_all(pc.paths.root().join(STAGING_DIR)).unwrap();
    drop(update::install_lock(&pc.paths).unwrap());
    let mode = |m| std::fs::set_permissions(pc.paths.root(), std::fs::Permissions::from_mode(m));
    mode(0o500).unwrap();
    if std::fs::write(pc.paths.root().join("probe"), "").is_ok() {
        // Root ignores the mode: nothing to prove here.
        mode(0o700).unwrap();
        return;
    }
    let (src, hits) = host(good_host(&good()));
    let outcome = pc.run(&src, true);
    mode(0o700).unwrap();
    let why = failed(outcome);
    assert!(why.contains("nothing was installed"), "{why}");
    assert_eq!(paths_asked(&hits).len(), 3, "downloaded, then refused");
    pc.assert_untouched();
}

/// A new Nomo Desktop (or engine) that did not come up marks the version bad only the second time in a row:
/// once can be an antivirus scanning a fresh `.exe` past the wait. A success raises the installed floor and
/// forgets the tries; another failure in between starts the count over.
#[test]
fn only_repeated_failed_health_checks_mark_a_version_bad() {
    let ver = v("2.5.10");
    let not_up = || {
        Err(ApplyError::DesktopNotUp {
            why: "it exited".to_owned(),
            roll_back: None,
        })
    };
    let mut state = State::default();
    state.count_try(ver);
    state.after_apply(ver, &not_up());
    assert_eq!(state.bad_version, None, "once is not enough");
    state.count_try(ver);
    state.after_apply(ver, &Err(ApplyError::Install(io::Error::other("disk"))));
    state.count_try(ver);
    state.after_apply(ver, &not_up());
    assert_eq!(state.bad_version, None, "not in a row");
    state.after_apply(
        ver,
        &Err(ApplyError::NotRunnable {
            why: "--version says 2.5.9".to_owned(),
            roll_back: None,
        }),
    );
    assert_eq!(state.bad_version.as_deref(), Some("2.5.10"));

    let mut state = State::default();
    state.count_try(ver);
    state.after_apply(v("2.5.9"), &Ok(DesktopStart::Restarted));
    state.after_apply(ver, &Ok(DesktopStart::Restarted));
    state.after_apply(v("2.5.9"), &Ok(DesktopStart::Restarted));
    assert_eq!(
        state.highest_version.as_deref(),
        Some("2.5.10"),
        "never down"
    );
    assert_eq!((state.tried_version, state.tries), (None, 0));
}

/// `--check` downloads nothing, but the verified file still moves the replay floor.
#[test]
fn check_only_reports_and_downloads_nothing() {
    let pc = computer("selfupd-check");
    let (src, hits) = host(good_host(&good()));
    assert_eq!(
        pc.run(&src, false),
        Outcome::Available {
            version: v("2.5.10"),
            stale: false
        }
    );
    assert_eq!(paths_asked(&hits).len(), 1);
    pc.assert_untouched();
    assert_eq!(pc.state()["highest_issued"], ISSUED);
}

/// 404 everywhere: nothing published yet, until a file was verified once; then it is a failure.
#[test]
fn missing_everywhere_is_no_info_only_before_the_first_file() {
    let pc = computer("selfupd-404");
    let (a, _) = serve(Vec::new());
    let (b, _) = serve(Vec::new());
    let src = source(&b, &[manifest_url(&a), manifest_url(&b)]);
    assert_eq!(pc.run(&src, true), Outcome::NoInfoYet);
    pc.write_state(r#"{"highest_issued":"2026-12-20T03:00:00Z"}"#);
    let why = failed(pc.run(&src, true));
    assert!(why.contains("after one was verified"), "{why}");
}

/// A state file that is there but damaged refuses the run, never starts over.
#[test]
fn a_damaged_state_file_refuses_instead_of_starting_over() {
    let pc = computer("selfupd-damaged");
    let (src, hits) = host(good_host(&good()));
    for bad in [
        "{not json",
        r#"{"highest_issued":"yesterday"}"#,
        r#"{"bad_version":"2.5"}"#,
        r#"{"tried_version":"x"}"#,
    ] {
        pc.write_state(bad);
        let why = failed(pc.run(&src, true));
        assert!(why.contains("update-state.json is damaged"), "{bad}: {why}");
    }
    assert_eq!(paths_asked(&hits), Vec::<String>::new());
    pc.assert_untouched();
}

/// No stamp: an install folder that needs repair is said so (never installed over); no folder at all is
/// "not installed". An elevated run stops before any download. Neither asks a host.
#[test]
fn repair_not_installed_and_elevated_stop_before_the_network() {
    let pc = computer("selfupd-repair");
    let (src, hits) = host(good_host(&good()));
    std::fs::remove_file(pc.dir.join("build-stamp")).unwrap();
    assert_eq!(pc.run(&src, true), Outcome::NeedsRepair);
    std::fs::remove_dir_all(&pc.dir).unwrap();
    assert_eq!(pc.run(&src, true), Outcome::NotInstalled);

    let pc = computer("selfupd-elevated");
    let job = Job {
        skip_start: false,
        elevated: true,
        ..pc.job(true)
    };
    let why = failed(run(Some(&src), &job).outcome);
    assert!(why.contains("elevated"), "{why}");
    assert_eq!(paths_asked(&hits), Vec::<String>::new());
    pc.assert_untouched();
}

/// `setup.lock` is not held while fetching and downloading: with it held elsewhere, the downloads still run,
/// then the run is busy, installs nothing and leaves no download behind. Two runs never share a folder.
#[test]
fn the_network_runs_unlocked_in_a_folder_of_its_own() {
    let pc = computer("selfupd-unlocked");
    let held = update::install_lock(&pc.paths).unwrap();
    let (src, hits) = host(good_host(&good()));
    assert_eq!(run(Some(&src), &pc.job(true)).outcome, Outcome::Busy);
    assert_eq!(paths_asked(&hits).len(), 3, "downloaded without the lock");
    drop(held);
    pc.assert_untouched();

    let (one, two) = (run_dir(&pc.paths).unwrap(), run_dir(&pc.paths).unwrap());
    assert_ne!(one, two);
    assert!(one.exists() && two.exists());
}

/// A run folder older than `STALE_RUN` (a killed run's) is emptied by the next run; fresh ones stay. Unix only:
/// a folder's time is set through a plain open there.
#[cfg(unix)]
#[test]
fn a_killed_runs_downloads_are_deleted_later() {
    let pc = computer("selfupd-prune");
    let fresh = run_dir(&pc.paths).unwrap();
    let killed = pc.paths.root().join(STAGING_DIR).join("1-1");
    std::fs::create_dir(&killed).unwrap();
    std::fs::write(
        download_path(&killed, Platform::Windows, FileKind::Engine),
        "half",
    )
    .unwrap();
    let old = std::time::SystemTime::now() - STALE_RUN - Duration::from_secs(60);
    std::fs::File::open(&killed)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let next = run_dir(&pc.paths).unwrap();
    assert!(!killed.exists(), "a killed run's folder is emptied");
    assert!(fresh.exists() && next.exists(), "fresh ones stay");
}

/// `--verify-file` (tools/sign-update.sh's self-check) prints exactly what the engine's own parser read, names
/// the key that signed, and refuses a file that does not verify. Its command answers only in a developer's
/// build: `cargo test` builds without `NOMO_DEV_BUILD` (a release build's value), so there it must refuse.
#[test]
fn verify_file_reads_a_signed_file_with_the_engines_parser_in_a_developers_build_only() {
    let dir = TestDir::new("selfupd-verify");
    let file = dir.path().join("windows-x86_64.signed");
    std::fs::write(&file, good()).unwrap();
    let text = verify_file(&file).unwrap();
    let want = format!(
        "ok: signed by dev-test\nversion 2.5.10\nbuild 1a2b3c\nissued {ISSUED}\nexpires 2027-06-18T03:00:00Z\nfiles_host github\n\
         engine {} {} https://raw.githubusercontent.com/KarrixLee/nomo/v2.5.10/plugin/bin/nomo-windows-x86_64.exe\n\
         desktop {} {} https://raw.githubusercontent.com/KarrixLee/nomo/v2.5.10/plugin/bin/{}",
        sha(ENGINE),
        ENGINE.len(),
        sha(DESKTOP),
        DESKTOP.len(),
        Platform::Windows.published_name(FileKind::Desktop)
    );
    assert_eq!(text, want);

    let mut tampered = good();
    let last = tampered.len() - 2;
    tampered[last] ^= 1;
    std::fs::write(&file, &tampered).unwrap();
    assert_eq!(
        verify_file(&file),
        Err(manifest::Refusal::BadSignature.to_string())
    );
    std::fs::write(&file, vec![b'x'; manifest::MAX_ENVELOPE + 1]).unwrap();
    assert_eq!(
        verify_file(&file),
        Err(manifest::Refusal::TooLarge.to_string())
    );
    assert!(verify_file(&dir.path().join("missing")).is_err());

    std::fs::write(&file, good()).unwrap();
    let path = file.to_str().unwrap();
    let want_code = if crate::hook::shim_upkeep::DEV_BUILD {
        0
    } else {
        2
    };
    assert_eq!(verify_file_command(path), want_code);
    assert_eq!(
        main(&["--verify-file".to_owned(), path.to_owned()]),
        want_code
    );
}

/// `--off` writes the flag and `--on` removes it; `NOMO_DISABLE_AUTOUPDATE` (anything but empty or `0`) is off
/// too, and `--on` says it still is.
#[test]
fn the_off_switch_is_the_flag_or_the_variable() {
    let pc = computer("selfupd-off");
    let no_env = |_: &str| None;
    let set = |value: &'static str| move |name: &str| (name == OFF_VAR).then(|| value.to_owned());
    assert_eq!(auto_update_off(&pc.paths, &no_env), None);
    let line = switch(&pc.paths, false, &no_env).unwrap();
    assert!(line.contains("`nomo update` still"), "{line}");
    assert!(pc.paths.no_auto_update().exists());
    assert_eq!(auto_update_off(&pc.paths, &no_env), Some(Off::Flag));
    let line = switch(&pc.paths, true, &no_env).unwrap();
    assert!(!line.contains(OFF_VAR), "{line}");
    assert!(!pc.paths.no_auto_update().exists());
    assert_eq!(auto_update_off(&pc.paths, &set("1")), Some(Off::Env));
    assert_eq!(auto_update_off(&pc.paths, &set("true")), Some(Off::Env));
    assert_eq!(auto_update_off(&pc.paths, &set("0")), None);
    assert_eq!(auto_update_off(&pc.paths, &set("")), None);
    let line = switch(&pc.paths, true, &set("1")).unwrap();
    assert!(line.contains(OFF_VAR), "{line}");
}

/// A scheduled run says so in its one trace line.
#[test]
fn a_background_run_is_marked_in_its_trace_line() {
    let pc = computer("selfupd-bg");
    let job = Job {
        background: true,
        ..pc.job(true)
    };
    assert_eq!(run(None, &job).outcome, Outcome::NotConfigured);
    let lines = pc.trace();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["result"], "not-configured");
    assert_eq!(lines[0]["background"], true);
    assert_eq!(Outcome::Off.exit_code(), 0);
}

/// Nomo Desktop's anchor (`last_ok_at`) is `last_ok_ms` alone: missing in an older file, negative, not an
/// integer, a damaged or missing file all mean none (the schedule then runs as on a fresh install), and the rest
/// of the file is never checked (a version or date `State::read` would refuse does not hide it).
#[test]
fn desktop_reads_last_ok_ms_alone() {
    let dir = TestDir::new("upd-last-ok-at");
    let paths = StatePaths::at(dir.path().to_owned());
    let at = |json: &str| {
        std::fs::write(paths.root().join(STATE_FILE), json).unwrap();
        last_ok_at(&paths)
    };
    assert_eq!(last_ok_at(&paths), None, "no file");
    let t = SystemTime::UNIX_EPOCH + Duration::from_millis(1_797_000_000_123);
    assert_eq!(at(r#"{"last_ok_ms":1797000000123}"#), Some(t));
    assert_eq!(
        at(
            r#"{"highest_version":"x","highest_issued":"never","last_ok_ms":1797000000123,"new":{"a":1}}"#
        ),
        Some(t),
        "the other fields are not checked"
    );
    assert_eq!(
        at(r#"{"last_ok":"2026-12-22T01:02:03Z","fails":0}"#),
        None,
        "written before last_ok_ms"
    );
    assert_eq!(at(r#"{"last_ok_ms":null}"#), None);
    assert_eq!(at(r#"{"last_ok_ms":-5}"#), None, "before 1970");
    assert_eq!(
        at(r#"{"last_ok_ms":"1797000000123"}"#),
        None,
        "not an integer"
    );
    assert_eq!(at("{"), None, "damaged");
    std::fs::write(paths.root().join(STATE_FILE), vec![b' '; STATE_LIMIT + 1]).unwrap();
    assert_eq!(last_ok_at(&paths), None, "over the limit");
}

/// `nomo status`'s Updates row: the facts on one line, every problem on a second.
#[test]
fn status_says_what_was_verified_and_installed_and_what_is_wrong() {
    let read = |json: &str| serde_json::from_str::<State>(json).unwrap();
    let fresh = State::default();
    assert_eq!(
        describe(Ok(&fresh), false, None, true),
        ("no update info verified yet".to_owned(), None)
    );
    assert_eq!(
        describe(Ok(&fresh), false, None, false).0,
        "automatic updates are not set up in this build yet (`npx nomo-ai` updates Nomo)"
    );
    let good = read(
        r#"{"highest_version":"2.5.10","highest_issued":"2026-12-20T03:00:00Z","last_ok":"2026-12-22T01:02:03Z","last_update":"2026-12-21T00:00:00Z"}"#,
    );
    assert_eq!(
        describe(Ok(&good), false, None, true),
        (
            "update info verified 2026-12-22 · updated to 2.5.10 on 2026-12-21".to_owned(),
            None
        )
    );
    // A run that ended well before any file was verified (nothing published yet) verified nothing.
    let none_yet = read(r#"{"last_ok":"2026-12-22T01:02:03Z","last_result":"no-info"}"#);
    assert_eq!(
        describe(Ok(&none_yet), false, None, true).0,
        "no update info verified yet"
    );

    let bad = read(
        r#"{"highest_issued":"2026-12-20T03:00:00Z","last_ok":"2026-12-22T01:02:03Z","bad_version":"2.5.11","tried_version":"2.5.12","tries":2,"fails":3}"#,
    );
    assert_eq!(
        describe(Ok(&bad), true, Some(Off::Flag), true).1.as_deref(),
        Some(
            "automatic updates are off (`nomo update --on` turns them back on); the install folder needs \
             repair: run `npx nomo-ai`; 2.5.11 did not start after installing, so it is skipped; gave up on \
             2.5.12 after 2 tries (a newer version will be tried)"
        )
    );
    let failing = read(r#"{"fails":1}"#);
    assert_eq!(
        describe(Ok(&failing), false, Some(Off::Env), true)
            .1
            .as_deref(),
        Some(
            "automatic updates are off (NOMO_DISABLE_AUTOUPDATE is set; a change to it takes effect from the \
             next sign-in); the last check failed \
             (`nomo update --check` shows why)"
        )
    );
    assert_eq!(
        describe(Ok(&read(r#"{"fails":4}"#)), false, None, true)
            .1
            .as_deref(),
        Some("the last 4 checks failed (`nomo update --check` shows why)")
    );
    assert_eq!(
        describe(
            Err("update-state.json is damaged (x); delete it to start over"),
            false,
            None,
            true
        ),
        (
            "no update info verified yet".to_owned(),
            Some("update-state.json is damaged (x); delete it to start over".to_owned())
        )
    );
}

/// NOM-341 slice 8, end to end on the Mac: a stand-in nomo.gg serving the signed Mac file, a stand-in GitHub
/// whose release asset answers with a redirect to its asset host (as github.com does), and an ad-hoc-signed
/// stand-in app (the tests' requirement seam; production asks for Nomo's team: `mac_app`'s own tests).
#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use crate::desktop::mac_app::tests::{engine_script, stand_in_app, test_checks, zip_of};

    const MAC_MANIFEST: &str = "/update/v1/macos-universal.signed";
    const ASSET: &str = "/KarrixLee/nomo/releases/download/v2.5.10/nomo-desktop-macos.zip";
    const ASSET_HOST_PATH: &str = "/release-assets/nomo-desktop-macos.zip";

    /// The stand-in hosts: the Mac file at nomo.gg's path, the release asset's redirect at GitHub's, and
    /// `asset` at the asset host's.
    fn mac_host(envelope: &[u8], asset: Reply) -> (Source, mpsc::Receiver<String>) {
        let (origin, hits) = serve(vec![
            (MAC_MANIFEST.to_owned(), ok(envelope)),
            (
                ASSET.to_owned(),
                Reply {
                    location: Some(format!("{{origin}}{ASSET_HOST_PATH}")),
                    ..status(302)
                },
            ),
            (ASSET_HOST_PATH.to_owned(), asset),
        ]);
        let mut source = source(&origin, &[format!("{origin}{MAC_MANIFEST}")]);
        source.platform = Platform::Macos;
        source.app = test_checks();
        (source, hits)
    }

    struct Mac {
        _tmp: TestDir,
        paths: StatePaths,
        bundle: PathBuf,
        zip: Vec<u8>,
    }

    /// An `Applications` folder with the 2.5.9 stand-in app, and the 2.5.10 one zipped.
    fn mac(tag: &str) -> Mac {
        let tmp = TestDir::new(tag);
        let paths = StatePaths::at(tmp.path().join("state"));
        std::fs::create_dir_all(paths.root()).unwrap();
        let apps = tmp.path().join("Applications");
        std::fs::create_dir_all(&apps).unwrap();
        let bundle = stand_in_app(&apps, "2.5.9", "gg.nomo.desktop");
        let build = tmp.path().join("build");
        std::fs::create_dir_all(&build).unwrap();
        let zip = tmp.path().join("app.zip");
        zip_of(&stand_in_app(&build, "2.5.10", "gg.nomo.desktop"), &zip);
        let zip = std::fs::read(zip).unwrap();
        Mac {
            _tmp: tmp,
            paths,
            bundle,
            zip,
        }
    }

    impl Mac {
        /// The Mac update file for 2.5.10, signed with the test key, naming `zip_sha` for the app.
        fn signed(&self, zip_sha: &str) -> Vec<u8> {
            let engine = engine_script("2.5.10");
            let json = format!(
                r#"{{"schema":1,"product":"nomo-desktop-macos","version":"2.5.10","build":"1a2b3c","issued":"{ISSUED}","expires":"2027-06-18T03:00:00Z","files_host":"github","engine":{{"sha256":"{}","size":{}}},"desktop":{{"sha256":"{zip_sha}","size":{}}}}}"#,
                sha(engine.as_bytes()),
                engine.len(),
                self.zip.len()
            );
            envelope(&test_signer(), &json)
        }

        fn job(&self, install: bool) -> Job<'_> {
            Job {
                dir: &self.bundle,
                paths: &self.paths,
                running: Version::parse("2.5.9"),
                install,
                skip_start: true,
                elevated: false,
                background: true,
                now: "2026-12-21T00:00:00Z".parse().unwrap(),
            }
        }

        fn run(&self, source: &Source) -> Outcome {
            run(Some(source), &self.job(true)).outcome
        }

        /// The app's version, and how many entries its folder holds (1: the app alone, no work folder left).
        fn installed(&self) -> (Option<Version>, usize) {
            let beside = std::fs::read_dir(self.bundle.parent().unwrap())
                .unwrap()
                .count();
            (
                crate::desktop::mac_app::bundle_version(&self.bundle),
                beside,
            )
        }

        fn downloads_left(&self) -> usize {
            std::fs::read_dir(self.paths.root().join(STAGING_DIR)).map_or(0, Iterator::count)
        }

        fn state(&self) -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(self.paths.root().join(STATE_FILE)).unwrap())
                .unwrap()
        }
    }

    #[test]
    fn a_signed_mac_app_comes_through_the_release_redirect_and_is_swapped_in() {
        let mac = mac("selfupd-mac-good");
        let (source, hits) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        assert!(matches!(
            mac.run(&source),
            Outcome::Updated {
                desktop: DesktopStart::Skipped,
                ..
            }
        ));
        assert_eq!(mac.installed(), (Version::parse("2.5.10"), 1));
        assert_eq!(mac.downloads_left(), 0);
        assert_eq!(
            paths_asked(&hits),
            [MAC_MANIFEST, ASSET, ASSET_HOST_PATH],
            "the Mac file, the release asset, its redirect"
        );
        assert_eq!(mac.state()["highest_version"], "2.5.10");
        // Up to date now: nothing more is downloaded.
        let (source, hits) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        let mut job = mac.job(true);
        job.running = Version::parse("2.5.10");
        assert_eq!(
            run(Some(&source), &job).outcome,
            Outcome::UpToDate { stale: false }
        );
        assert_eq!(paths_asked(&hits), [MAC_MANIFEST]);
    }

    /// The zip's hash is the signed one or nothing is installed; a Windows file is never taken for the Mac.
    #[test]
    fn a_verify_failure_leaves_the_old_app_untouched() {
        let mac = mac("selfupd-mac-refused");
        let mut tampered = mac.zip.clone();
        if let Some(last) = tampered.last_mut() {
            *last ^= 1;
        }
        let (source, _) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&tampered));
        let why = failed(mac.run(&source));
        assert!(why.contains("SHA-256 is not the signed one"), "{why}");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
        assert_eq!(mac.downloads_left(), 0);
        // A Windows file at the Mac path: its product is not the Mac's.
        let (source, hits) = mac_host(&good(), ok(&mac.zip));
        let why = failed(mac.run(&source));
        assert!(why.contains("bad product"), "{why}");
        assert_eq!(paths_asked(&hits), [MAC_MANIFEST], "nothing downloaded");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
    }

    /// The asset host's redirect is followed only to GitHub's own hosts over HTTPS.
    #[test]
    fn a_redirect_elsewhere_is_not_followed() {
        let mac = mac("selfupd-mac-redirect");
        let (mut source, hits) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        // Without the tests' stand-in allowance only GitHub's hosts pass (`mac_bundle::may_follow`'s list).
        let url = |u: &str| reqwest::Url::parse(u).unwrap();
        source.files_origin = None;
        assert!(source.may_follow(&url("https://release-assets.githubusercontent.com/x?sig=1")));
        assert!(!source.may_follow(&url("http://release-assets.githubusercontent.com/x")));
        assert!(!source.may_follow(&url("https://evil.example/x")));
        assert!(!source.may_follow(&url("https://release-assets.githubusercontent.com:444/x")));
        assert!(!source.may_follow(&url("https://user@github.com/x")));
        drop(hits);
        // A redirect the stand-in sends to a host it does not allow: refused, nothing installed.
        let (origin, _hits) = serve(vec![
            (MAC_MANIFEST.to_owned(), ok(&mac.signed(&sha(&mac.zip)))),
            (
                ASSET.to_owned(),
                Reply {
                    location: Some("https://evil.example/app.zip".to_owned()),
                    ..status(302)
                },
            ),
        ]);
        let mut source = super::source(&origin, &[format!("{origin}{MAC_MANIFEST}")]);
        source.platform = Platform::Macos;
        source.app = test_checks();
        let why = failed(mac.run(&source));
        assert!(why.contains("redirect to evil.example refused"), "{why}");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
    }

    /// Three redirects are followed (GitHub's own chain is one), a fourth is refused: nothing installed.
    #[test]
    fn a_fourth_redirect_is_refused() {
        let mac = mac("selfupd-mac-hops");
        let hop = |to: &str| Reply {
            location: Some(format!("{{origin}}{to}")),
            ..status(302)
        };
        let chain = |hops: usize| {
            let mut routes = vec![(MAC_MANIFEST.to_owned(), ok(&mac.signed(&sha(&mac.zip))))];
            let mut from = ASSET.to_owned();
            for n in 1..=hops {
                let to = format!("/hop/{n}");
                routes.push((from, hop(&to)));
                from = to;
            }
            routes.push((from, ok(&mac.zip)));
            let (origin, _hits) = serve(routes);
            let mut source = super::source(&origin, &[format!("{origin}{MAC_MANIFEST}")]);
            source.platform = Platform::Macos;
            source.app = test_checks();
            source
        };
        let why = failed(mac.run(&chain(4)));
        assert!(why.contains("too many redirects"), "{why}");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
        assert_eq!(mac.downloads_left(), 0);
        assert!(matches!(mac.run(&chain(3)), Outcome::Updated { .. }));
        assert_eq!(mac.installed(), (Version::parse("2.5.10"), 1));
    }

    /// A bundle at the app's path that is not Nomo Desktop (another identifier) is never downloaded over or
    /// replaced: the run sends the person to the download page instead.
    #[test]
    fn a_bundle_that_is_not_nomo_desktop_is_never_replaced() {
        let mac = mac("selfupd-mac-notnomo");
        let plist = mac.bundle.join("Contents").join("Info.plist");
        let text = std::fs::read_to_string(&plist).unwrap();
        std::fs::write(&plist, text.replace("gg.nomo.desktop", "com.example.other")).unwrap();
        let (source, hits) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        assert_eq!(
            mac.run(&source),
            Outcome::ByHand {
                version: v("2.5.10")
            }
        );
        assert_eq!(paths_asked(&hits), [MAC_MANIFEST], "nothing downloaded");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
    }

    /// An app this account cannot replace is never downloaded or touched: the run says where to download it,
    /// the menu's flag is set, and a later up-to-date run clears it.
    #[test]
    fn an_app_in_a_folder_it_cannot_write_is_left_for_a_download_by_hand() {
        use std::os::unix::fs::PermissionsExt as _;
        let mac = mac("selfupd-mac-byhand");
        let apps = mac.bundle.parent().unwrap().to_owned();
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (source, hits) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        let ran = run(Some(&source), &mac.job(true));
        std::fs::set_permissions(&apps, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            ran.outcome,
            Outcome::ByHand {
                version: v("2.5.10")
            }
        );
        assert_eq!(ran.outcome.exit_code(), 0, "not a failure: no back-off");
        assert!(
            ran.outcome
                .line(Version::parse("2.5.9"))
                .contains("https://nomo.gg/download/mac")
        );
        assert_eq!(paths_asked(&hits), [MAC_MANIFEST], "nothing downloaded");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
        assert_eq!(mac.state()["by_hand"], "2.5.10");
        assert_eq!(mac.state()["last_result"], "by-hand");
        // The menu's question: newer than the running build (whatever this test build's version is).
        let shown = update_by_hand(&mac.paths);
        assert!(Version::running().is_none_or(|r| shown == (v("2.5.10") > r).then(|| v("2.5.10"))));
        // Writable again and up to date: the flag goes.
        let (source, _) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        let mut job = mac.job(true);
        job.running = Version::parse("2.5.10");
        assert_eq!(
            run(Some(&source), &job).outcome,
            Outcome::UpToDate { stale: false }
        );
        assert_eq!(mac.state()["by_hand"], serde_json::Value::Null);
        assert_eq!(update_by_hand(&mac.paths), None);
    }

    /// While the owner's key is a placeholder the Mac refuses exactly as Windows does: no source, no network.
    #[test]
    fn no_release_key_means_not_configured_as_on_windows() {
        let mac = mac("selfupd-mac-nokey");
        assert!(Source::release(false).is_none());
        assert_eq!(run(None, &mac.job(true)).outcome, Outcome::NotConfigured);
        assert_eq!(
            Source::release(true).unwrap().urls,
            Platform::Macos.manifest_urls().map(str::to_owned).to_vec()
        );
        let app = Source::release(true).unwrap().app;
        assert!(!app.adhoc, "Nomo's team and Gatekeeper");
        assert_eq!(app.open, "/usr/bin/open");
        assert_eq!(mac.installed(), (Version::parse("2.5.9"), 1));
    }

    /// A two-rename swap a killed run left half done (the app missing, the old one parked as
    /// `<app>.<pid>.swap`) is put right by the next run before it reads what is installed; `--check` leaves it.
    #[test]
    fn the_next_run_recovers_an_interrupted_swap() {
        let mac = mac("selfupd-mac-recover");
        let mut parked = mac.bundle.clone().into_os_string();
        parked.push(format!(".{}.swap", std::process::id()));
        std::fs::rename(&mac.bundle, &parked).unwrap();
        let (source, _) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        assert_eq!(
            run(Some(&source), &mac.job(false)).outcome,
            Outcome::NotInstalled
        );
        assert!(Path::new(&parked).is_dir(), "--check changes nothing");
        assert!(matches!(mac.run(&source), Outcome::Updated { .. }));
        assert_eq!(mac.installed(), (Version::parse("2.5.10"), 1));
    }

    /// The #169 review's leftovers: a dead run's stale `old.app` (an older app) beside the installed app, and a
    /// dead run's forward swap parked as `.swap` with no app at the path. Put right under the lock before the
    /// swap: the parked copy (not the stale `old.app`) goes back and is updated, and nothing is left beside it.
    #[test]
    fn a_dead_runs_leftovers_are_put_right_before_the_swap() {
        let mac = mac("selfupd-mac-leftovers");
        let apps = mac.bundle.parent().unwrap().to_owned();
        let stale = apps.join(format!(
            ".{}.99998.tmp",
            crate::desktop::ids::MACOS_APP_BUNDLE
        ));
        std::fs::create_dir_all(&stale).unwrap();
        let older = stand_in_app(&stale, "2.5.8", "gg.nomo.desktop");
        std::fs::rename(older, stale.join("old.app")).unwrap();
        let mut parked = mac.bundle.clone().into_os_string();
        parked.push(".99999.swap");
        std::fs::rename(&mac.bundle, &parked).unwrap();
        let (source, _) = mac_host(&mac.signed(&sha(&mac.zip)), ok(&mac.zip));
        assert!(matches!(mac.run(&source), Outcome::Updated { .. }));
        assert_eq!(mac.installed(), (Version::parse("2.5.10"), 1));
    }
}
