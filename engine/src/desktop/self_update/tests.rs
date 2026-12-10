//! `nomo update` against a local stand-in for nomo.gg and GitHub: every way a host can lie must leave the
//! install folder as it was.

use super::*;
use crate::base::fsx::testdir::TestDir;
use crate::desktop::install::Installed;
use crate::desktop::update_manifest::DEV_TEST_KEY;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use base64::Engine as _;
use std::fmt::Write as _;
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

fn good() -> Vec<u8> {
    envelope(&test_signer(), &json("2.5.10", ISSUED))
}

fn bin_path(file: &str) -> String {
    format!("/KarrixLee/nomo/v2.5.10/plugin/bin/{file}")
}

fn engine_path() -> String {
    bin_path(FileKind::Engine.published_name())
}

fn desktop_path() -> String {
    bin_path(FileKind::Desktop.published_name())
}

/// One canned answer.
#[derive(Clone)]
struct Reply {
    status: u16,
    body: Vec<u8>,
    /// Send `Content-Length` (otherwise the body runs to the close).
    length: bool,
    location: Option<String>,
}

fn ok(body: &[u8]) -> Reply {
    Reply {
        status: 200,
        body: body.to_vec(),
        length: true,
        location: None,
    }
}

fn status(status: u16) -> Reply {
    Reply {
        status,
        body: Vec::new(),
        length: true,
        location: None,
    }
}

/// A stand-in host on 127.0.0.1 (never the real ones): answers each GET by its path (404 for the rest), one
/// connection per request, and reports every path asked for. It lives until the test binary exits.
fn serve(routes: Vec<(String, Reply)>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (asked, hits) = mpsc::channel();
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
            let mut head = format!("HTTP/1.1 {} X\r\nconnection: close\r\n", reply.status);
            if reply.length {
                let _ = write!(head, "content-length: {}\r\n", reply.body.len());
            }
            if let Some(to) = &reply.location {
                let _ = write!(head, "location: {to}\r\n");
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&reply.body);
        }
    });
    (origin, hits)
}

/// The good host: the update file at nomo.gg's path, both programs at GitHub's.
fn good_host(envelope: &[u8]) -> Vec<(String, Reply)> {
    vec![
        ("/update/v1/windows-x86_64.signed".to_owned(), ok(envelope)),
        (engine_path(), ok(ENGINE)),
        (desktop_path(), ok(DESKTOP)),
    ]
}

fn source(origin: &str, urls: &[String]) -> Source {
    Source {
        urls: urls.to_vec(),
        keys: &[DEV_TEST_KEY],
        files_origin: Some(origin.to_owned()),
    }
}

fn manifest_url(origin: &str) -> String {
    format!("{origin}/update/v1/windows-x86_64.signed")
}

/// A state folder and an install folder holding an old pair under `2.5.9 aaaa`.
struct Computer {
    tmp: TestDir,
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
    Computer { tmp, paths, dir }
}

impl Computer {
    fn job(&self, install: bool) -> Job<'_> {
        Job {
            dir: &self.dir,
            paths: &self.paths,
            running: Version::parse("2.5.9"),
            install,
            skip_start: true,
            now: "2026-12-21T00:00:00Z".parse().unwrap(),
        }
    }

    /// [`run`], taken again while it reads [`Outcome::Busy`]: another test of this binary that forks a child
    /// at that moment holds a copy of our lock until the child execs (as `update`'s tests).
    fn run(&self, source: &Source, install: bool) -> Outcome {
        for _ in 0..50 {
            match run(Some(source), false, &self.job(install)) {
                Outcome::Busy => std::thread::sleep(Duration::from_millis(20)),
                outcome => return outcome,
            }
        }
        Outcome::Busy
    }

    fn installed(&self) -> (String, String, Option<String>) {
        let i = Installed::at(&self.dir);
        (
            std::fs::read_to_string(i.engine).unwrap(),
            std::fs::read_to_string(i.companion).unwrap(),
            install::installed_build(&self.dir),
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
        let staging = self.paths.root().join(STAGING_DIR);
        let left: Vec<_> = std::fs::read_dir(&staging).map_or_else(
            |_| Vec::new(),
            |d| d.flatten().map(|e| e.file_name()).collect(),
        );
        assert!(left.is_empty(), "downloads left behind: {left:?}");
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

/// The whole way: the verified pair is installed under the signed stamp, nothing is left in the staging
/// folder, the state remembers the version and `issued`, one trace line says so. A second run finds the
/// installed version is the floor now and downloads nothing.
#[test]
fn a_verified_update_installs_under_the_signed_stamp() {
    let pc = computer("selfupd-ok");
    let (origin, hits) = serve(good_host(&good()));
    let src = source(&origin, &[manifest_url(&origin)]);
    assert_eq!(
        pc.run(&src, true),
        Outcome::Updated {
            version: Version::parse("2.5.10").unwrap(),
            desktop: DesktopStart::Skipped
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
        [
            "/update/v1/windows-x86_64.signed".to_owned(),
            engine_path(),
            desktop_path()
        ]
    );
    let state = pc.state();
    assert_eq!(state["highest_version"], "2.5.10");
    assert_eq!(state["highest_issued"], ISSUED);
    assert_eq!(state["fails"], 0);
    assert_eq!(state["last_result"], "updated");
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
    let staging = pc.paths.root().join(STAGING_DIR);
    assert_eq!(std::fs::read_dir(staging).unwrap().count(), 0);

    // Still "running 2.5.9" (this process), but 2.5.10 was installed: never downloaded again.
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(
        paths_asked(&hits),
        ["/update/v1/windows-x86_64.signed".to_owned()]
    );
}

/// nomo.gg down (a 500): GitHub's copy is used.
#[test]
fn a_failing_first_host_falls_back_to_github() {
    let pc = computer("selfupd-fallback");
    let (down, down_hits) = serve(vec![(
        "/update/v1/windows-x86_64.signed".to_owned(),
        status(500),
    )]);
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
    let (origin, hits) = serve(good_host(&envelope(&stranger, &json("2.5.10", ISSUED))));
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
    assert!(why.contains("no trusted key signed it"), "{why}");
    assert_eq!(paths_asked(&hits).len(), 1, "only the update file");
    pc.assert_untouched();
    assert_eq!(pc.state()["fails"], 1);
    assert!(pc.state()["highest_issued"].is_null(), "nothing verified");
}

/// An older version, or one at or under the highest ever installed: up to date, nothing downloaded.
#[test]
fn a_downgrade_is_never_offered() {
    let pc = computer("selfupd-downgrade");
    let (origin, hits) = serve(good_host(&envelope(&test_signer(), &json("2.5.8", ISSUED))));
    let src = source(&origin, &[manifest_url(&origin)]);
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(paths_asked(&hits).len(), 1);

    pc.write_state(r#"{"highest_version":"2.6.0"}"#);
    let (origin, hits) = serve(good_host(&good()));
    let src = source(&origin, &[manifest_url(&origin)]);
    assert_eq!(pc.run(&src, true), Outcome::UpToDate { stale: false });
    assert_eq!(paths_asked(&hits).len(), 1);
    pc.assert_untouched();
}

/// A signed file older than one already verified (a replay) is refused, even with a newer version.
#[test]
fn a_replayed_older_file_is_refused() {
    let pc = computer("selfupd-replay");
    pc.write_state(r#"{"highest_issued":"2026-12-20T03:00:01Z"}"#);
    let (origin, hits) = serve(good_host(&good()));
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
    assert!(why.contains("older than one already verified"), "{why}");
    assert_eq!(paths_asked(&hits).len(), 1);
    pc.assert_untouched();
    assert_eq!(
        pc.state()["highest_issued"],
        "2026-12-20T03:00:01Z",
        "the floor never moves down"
    );
}

/// A program whose bytes are not the signed ones (same size) is deleted; the install folder is not touched.
#[test]
fn a_wrong_hash_installs_nothing() {
    let pc = computer("selfupd-hash");
    let mut routes = good_host(&good());
    routes[2].1 = ok(b"desktop 2.5.1X");
    let (origin, _hits) = serve(routes);
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
    assert!(why.contains("SHA-256 is not the signed one"), "{why}");
    pc.assert_untouched();
    assert!(
        pc.state()["bad_version"].is_null(),
        "a download is retried later"
    );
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
        let (origin, _hits) = serve(routes);
        let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
        assert!(why.contains("over 13 bytes"), "{length}: {why}");
        pc.assert_untouched();
    }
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
    let (origin, _hits) = serve(routes);
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
    assert!(why.contains("HTTP 302"), "{why}");
    pc.assert_untouched();

    let (origin, _hits) = serve(vec![(
        "/update/v1/windows-x86_64.signed".to_owned(),
        redirect("/update/v1/windows-x86_64.signed".to_owned()),
    )]);
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
    assert!(why.contains("HTTP 302"), "{why}");
    assert_eq!(paths_asked(&elsewhere_hits), Vec::<String>::new());
}

/// While the release key is a placeholder there is no release source, and a run with none stops before
/// anything: no lock, no state, no network.
#[test]
fn the_placeholder_key_refuses_to_run() {
    assert_eq!(
        Source::release().is_none(),
        !manifest::release_keys_configured()
    );
    assert!(
        !manifest::release_keys_configured(),
        "the owner's key landed: this test and PR 4's release check change with it"
    );
    let pc = computer("selfupd-placeholder");
    assert_eq!(run(None, false, &pc.job(true)), Outcome::NotConfigured);
    assert!(!pc.paths.root().join(STATE_FILE).exists());
    pc.assert_untouched();
}

/// An agent plugin present: its own updates own the install folder; nothing is fetched. The check finds a
/// Claude Code marketplace copy in the home folder it is given.
#[test]
fn an_agent_plugin_defers_to_its_own_updates() {
    let pc = computer("selfupd-plugin");
    let (origin, hits) = serve(good_host(&good()));
    let src = source(&origin, &[manifest_url(&origin)]);
    assert_eq!(run(Some(&src), true, &pc.job(true)), Outcome::Deferred);
    assert_eq!(paths_asked(&hits), Vec::<String>::new());
    pc.assert_untouched();

    let mut ctx = Ctx::new(crate::setup::out::Out::new(false));
    let home = pc.tmp.path().join("home");
    ctx.home = home.to_string_lossy().into_owned();
    ctx.checkout = home.join(".nomo").to_string_lossy().into_owned();
    assert!(!agent_plugin_present(&ctx));
    std::fs::create_dir_all(home.join(".claude/plugins/cache/nomo/nomo-cc/2.5.8")).unwrap();
    assert!(agent_plugin_present(&ctx));
}

/// The install fails part way (Nomo Desktop's copy cannot be written): the engine already placed goes back,
/// and the old stamp stays. Not a bad version: an install error is tried again later.
#[test]
fn an_apply_failure_rolls_back_to_the_old_pair() {
    let pc = computer("selfupd-rollback");
    let mut blocked = Installed::at(&pc.dir).companion.into_os_string();
    blocked.push(".new");
    std::fs::create_dir_all(&blocked).unwrap();
    let (origin, _hits) = serve(good_host(&good()));
    let why = failed(pc.run(&source(&origin, &[manifest_url(&origin)]), true));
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
    assert!(state["bad_version"].is_null(), "{state}");
    assert!(state["highest_version"].is_null(), "{state}");
}

/// The new Nomo Desktop that did not come up marks the version bad (never offered again); a success raises
/// the installed floor; anything else changes neither.
#[test]
fn only_a_failed_health_check_marks_a_version_bad() {
    let v = Version::parse("2.5.10").unwrap();
    let mut state = State::default();
    state.after_apply(v, &Err(InstallError::Download("x".to_owned())));
    state.after_apply(
        v,
        &Err(InstallError::Apply(ApplyError::Install(io::Error::other(
            "disk",
        )))),
    );
    assert_eq!((&state.highest_version, &state.bad_version), (&None, &None));
    state.after_apply(
        v,
        &Err(InstallError::Apply(ApplyError::DesktopNotUp {
            why: "it exited".to_owned(),
            roll_back: None,
        })),
    );
    assert_eq!(state.bad_version.as_deref(), Some("2.5.10"));
    state.after_apply(
        Version::parse("2.5.9").unwrap(),
        &Ok(DesktopStart::Restarted),
    );
    state.after_apply(v, &Ok(DesktopStart::Restarted));
    state.after_apply(
        Version::parse("2.5.9").unwrap(),
        &Ok(DesktopStart::Restarted),
    );
    assert_eq!(
        state.highest_version.as_deref(),
        Some("2.5.10"),
        "never down"
    );
}

/// `--check` downloads nothing, but the verified file still moves the replay floor.
#[test]
fn check_only_reports_and_downloads_nothing() {
    let pc = computer("selfupd-check");
    let (origin, hits) = serve(good_host(&good()));
    assert_eq!(
        pc.run(&source(&origin, &[manifest_url(&origin)]), false),
        Outcome::Available {
            version: Version::parse("2.5.10").unwrap(),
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
    assert!(why.contains("HTTP 404"), "{why}");
}

/// A state file that is there but damaged refuses the run, never starts over.
#[test]
fn a_damaged_state_file_refuses_instead_of_starting_over() {
    let pc = computer("selfupd-damaged");
    let (origin, hits) = serve(good_host(&good()));
    let src = source(&origin, &[manifest_url(&origin)]);
    for bad in [
        "{not json",
        r#"{"highest_issued":"yesterday"}"#,
        r#"{"bad_version":"2.5"}"#,
    ] {
        pc.write_state(bad);
        let why = failed(pc.run(&src, true));
        assert!(why.contains("update-state.json is damaged"), "{bad}: {why}");
    }
    assert_eq!(paths_asked(&hits), Vec::<String>::new());
    pc.assert_untouched();
}
