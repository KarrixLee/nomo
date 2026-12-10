//! `nomo update` (NOM-368, PR 2): Nomo Desktop updates itself on a Windows computer with no agent plugin.
//! Fetch the owner's signed update file, decide, download both programs, install them with the same step a
//! plugin update uses (`update::apply`: under `setup.lock`, each copy hash-checked inside the install folder,
//! the health check, the roll-back). The scheduler that runs this daily is PR 3; the signing script PR 4.
//!
//! THE ORDER IS THE SECURITY:
//! 1. No release key yet (the placeholders of `update_manifest`): refuse, before any network call.
//! 2. An agent plugin is installed: its updates own this computer (`update::run`, NOM-367); defer.
//! 3. The update file, from nomo.gg, then raw GitHub (`MANIFEST_URLS`), at most `MAX_ENVELOPE` bytes, no
//!    redirect followed (the engine client has redirects off). Its signature is checked before its JSON is
//!    read (`update_manifest::open`), then `decide`: a version above the running build's, the highest ever
//!    installed and any that failed; an `issued` never older than one already verified, never over 7 days
//!    ahead. Every refusal tries the next host.
//! 4. Each program downloads into `<state>/update/<published name>.download` (a name Windows will not run), from
//!    a URL built only from the signed version's integers, the signed host enum and a fixed name
//!    (`Manifest::file_url`), capped at its signed size, hashed while it streams. A size or SHA-256 that is not
//!    the signed one deletes it; nothing else ever opens it.
//! 5. `update::apply` copies each into the install folder and checks its SHA-256 there again before the rename,
//!    so a file swapped after step 4 is refused. The stamp is the signed `<version> <build>`.
//!
//! WHAT IS REMEMBERED (`update-state.json`, written atomically under the lock): the parsed versions and
//! `issued` only, never the file's bytes or its signature (ECDSA signatures are malleable, see
//! `update_manifest`). A file that is there but unreadable refuses the update instead of starting over: the
//! replay floor must not reset by itself.
//!
//! Downloads land in the private state folder, not beside the install folder: `update::apply` copies (it never
//! renames a source in), so the same volume buys nothing, and the state folder is the guarded, owner-only one.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::install;
use super::update::{self, ApplyError, Checked, DesktopStart};
use super::update_manifest::{
    self as manifest, FileKind, Manifest, Offer, Seen, TrustedKey, Version,
};
use crate::base::clock::Clock;
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::trace::TraceFile;
use crate::setup::agents::AgentId;
use crate::setup::ctx::Ctx;
use crate::wire::relay::{DownloadError, RelayClient};

/// The entry `nomo update` runs (`cli.rs`, `setup::commands`).
pub const ENTRY: &str = "update";

/// In the state folder: what this computer has verified and installed.
const STATE_FILE: &str = "update-state.json";
/// In the state folder: where the two programs download.
const STAGING_DIR: &str = "update";
/// A downloaded program's suffix: not `.exe`, so Windows never runs it.
const DOWNLOAD_MARK: &str = ".download";

const MAX_ENVELOPE: u64 = manifest::MAX_ENVELOPE as u64;
const ENVELOPE_WAIT: Duration = Duration::from_secs(30);
const ENVELOPE_STALL: Duration = Duration::from_secs(15);
/// A program: 10 minutes in all, and no 60 s without a byte (NOM-368 L5).
const FILE_WAIT: Duration = Duration::from_secs(600);
const FILE_STALL: Duration = Duration::from_secs(60);

const USAGE: &str = "usage: nomo update [--check]\n  (none)    check for a newer Nomo Desktop and install it now\n  --check   check only; install nothing";

/// Where update files come from and which keys may sign them. Only [`Source::release`] makes one outside the
/// tests, so engine code can never point the updater at another host or trust another key.
#[derive(Debug)]
pub struct Source {
    urls: Vec<String>,
    keys: &'static [TrustedKey],
    /// Tests: the local server that stands in for both file hosts (the path stays the one built from the
    /// signed fields).
    #[cfg(test)]
    files_origin: Option<String>,
}

impl Source {
    /// The release hosts and keys, or `None` while the owner's main key is still a placeholder.
    pub fn release() -> Option<Self> {
        manifest::release_keys_configured().then(|| Source {
            urls: manifest::MANIFEST_URLS
                .iter()
                .map(|u| (*u).to_owned())
                .collect(),
            keys: manifest::trusted_keys(),
            #[cfg(test)]
            files_origin: None,
        })
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "only the tests' stand-in host reads it")
    )]
    fn file_url(&self, m: &Manifest, kind: FileKind) -> String {
        let url = m.file_url(kind);
        #[cfg(test)]
        if let Some(origin) = &self.files_origin {
            for host in ["https://raw.githubusercontent.com", "https://nomo.gg"] {
                if let Some(path) = url.strip_prefix(host) {
                    return format!("{origin}{path}");
                }
            }
        }
        url
    }
}

/// One `nomo update` run's facts.
#[derive(Debug)]
pub struct Job<'a> {
    /// The install folder (`%LOCALAPPDATA%\Programs\Nomo Desktop`).
    pub dir: &'a Path,
    pub paths: &'a StatePaths,
    /// The running build's version (`None`: not plain, a developer's `0.0.0-dev`).
    pub running: Option<Version>,
    /// `false`: `--check`, nothing is downloaded.
    pub install: bool,
    /// A test run (`NOMO_SKIP_WATCHDOG=1`): nothing is started.
    pub skip_start: bool,
    pub now: Timestamp,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The release keys are placeholders: nothing was checked, no network call.
    NotConfigured,
    /// An agent plugin is installed: its updates bring the install folder up to date (NOM-367).
    Deferred,
    /// No install folder with a stamp: nothing to update.
    NotInstalled,
    /// This build's version is not plain (`0.0.0-dev`): it never updates itself.
    DevBuild,
    /// `setup.lock` is held: another install runs.
    Busy,
    /// Every host answered 404 and no file was ever verified here: nothing is published yet.
    NoInfoYet,
    /// Nothing newer. `stale`: the info is past its expiry.
    UpToDate { stale: bool },
    /// `--check`: a newer version is signed and offered.
    Available { version: Version, stale: bool },
    Updated {
        version: Version,
        desktop: DesktopStart,
    },
    /// Why, for the person and the trace. The old pair is in place unless the message says otherwise.
    Failed(String),
}

impl Outcome {
    fn result(&self) -> &'static str {
        match self {
            Outcome::NotConfigured => "not-configured",
            Outcome::Deferred => "deferred",
            Outcome::NotInstalled => "not-installed",
            Outcome::DevBuild => "dev-build",
            Outcome::Busy => "busy",
            Outcome::NoInfoYet => "no-info",
            Outcome::UpToDate { .. } => "up-to-date",
            Outcome::Available { .. } => "available",
            Outcome::Updated { .. } => "updated",
            Outcome::Failed(_) => "failed",
        }
    }

    /// What `nomo update` prints.
    fn line(&self, running: Option<Version>) -> String {
        let have = running.map_or_else(|| "this build".to_owned(), |v| v.to_string());
        let stale_note = |stale: bool| {
            if stale {
                " (the update info is past its expiry date: stale)"
            } else {
                ""
            }
        };
        match self {
            Outcome::NotConfigured => {
                "Self-update is not set up in this build yet (no release signing key), so \
                 nothing was checked. Run `npx nomo-ai` to update Nomo."
                    .to_owned()
            }
            Outcome::Deferred => {
                "An agent plugin is installed on this computer: its updates keep Nomo Desktop up \
                 to date, so nothing was checked."
                    .to_owned()
            }
            Outcome::NotInstalled => {
                "Nomo Desktop is not installed on this computer, so there is nothing to \
                 update (`nomo update` is for Nomo Desktop on Windows)."
                    .to_owned()
            }
            Outcome::DevBuild => {
                format!("This is a developer's build ({have}): it never updates itself.")
            }
            Outcome::Busy => {
                "Another Nomo install is running right now; try again in a minute.".to_owned()
            }
            Outcome::NoInfoYet => {
                format!("No update info is published yet; you have Nomo {have}.")
            }
            Outcome::UpToDate { stale } => {
                format!("Nomo is up to date ({have}){}.", stale_note(*stale))
            }
            Outcome::Available { version, stale } => format!(
                "Nomo {version} is available (you have {have}){}. Run `nomo update` to install it.",
                stale_note(*stale)
            ),
            Outcome::Updated { version, desktop } => {
                let then = match desktop {
                    DesktopStart::Restarted => " Nomo Desktop restarted on it.",
                    DesktopStart::NotRunning => {
                        " Nomo Desktop was not running; it starts on the new version next time."
                    }
                    DesktopStart::Skipped => "",
                };
                format!("Nomo updated to {version}.{then}")
            }
            Outcome::Failed(why) => format!("Update failed: {why}"),
        }
    }

    fn exit_code(&self) -> i32 {
        i32::from(matches!(self, Outcome::Failed(_) | Outcome::Busy))
    }
}

/// THE RUN. `source`: `None` while the release keys are placeholders. `plugin_present`:
/// [`agent_plugin_present`]. Traces one `self-update` line, whatever the end.
pub fn run(source: Option<&Source>, plugin_present: bool, job: &Job<'_>) -> Outcome {
    let (outcome, to, state_error) = run_traced(source, plugin_present, job);
    trace(job, to, &outcome, state_error.as_deref());
    outcome
}

/// [`run`] without its trace line: the outcome, the version the verified file offered, and why the state
/// could not be written (the outcome stands: an install that happened is not undone by that).
fn run_traced(
    source: Option<&Source>,
    plugin_present: bool,
    job: &Job<'_>,
) -> (Outcome, Option<Version>, Option<String>) {
    let early = |outcome| (outcome, None, None);
    let Some(source) = source else {
        return early(Outcome::NotConfigured);
    };
    if plugin_present {
        return early(Outcome::Deferred);
    }
    let Some(running) = job.running else {
        return early(Outcome::DevBuild);
    };
    // No stamp: nothing installed, or an uninstall that stopped half way, which is never undone (as
    // `update::decide`).
    if install::installed_build(job.dir).is_none() {
        return early(Outcome::NotInstalled);
    }
    let lock = match update::install_lock(job.paths) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return early(Outcome::Busy),
        Err(e) => return early(Outcome::Failed(format!("lock: {e}"))),
    };
    let (mut state, seen) = match State::read(job.paths) {
        Ok(read) => read,
        Err(why) => return early(Outcome::Failed(why)),
    };
    let (outcome, to) = match Net::new() {
        Ok(net) => {
            let done = check_and_install(&net, source, job, running, &seen, &lock, &mut state);
            net.runtime.shutdown_background();
            done
        }
        Err(why) => (Outcome::Failed(why), None),
    };
    state.finish(job.now, &outcome);
    let state_error = state
        .write(job.paths)
        .err()
        .map(|e| format!("{STATE_FILE}: {e}"));
    (outcome, to, state_error)
}

/// The network: one current-thread runtime and the engine's one HTTP client (TLS by rustls, certificates
/// always checked, redirects off).
struct Net {
    runtime: tokio::runtime::Runtime,
    client: RelayClient,
}

impl Net {
    fn new() -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("no runtime: {e}"))?;
        let client = RelayClient::new().map_err(|e| e.to_string())?;
        Ok(Net { runtime, client })
    }

    /// GET `url` into `out` (see [`RelayClient::download_to`]). HTTPS only outside the tests: every release
    /// URL is a constant or built from one, so this is the belt to that brace.
    fn get(
        &self,
        url: &str,
        out: &mut impl io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        if !cfg!(test) && !url.starts_with("https://") {
            return Err(DownloadError::Setup);
        }
        self.runtime
            .block_on(self.client.download_to(url, out, max, total, stall))
    }
}

/// Fetch, decide, and (unless `--check`) install. Returns the version the verified file offered too.
fn check_and_install(
    net: &Net,
    source: &Source,
    job: &Job<'_>,
    running: Version,
    seen: &Seen,
    lock: &update::InstallLock,
    state: &mut State,
) -> (Outcome, Option<Version>) {
    let (m, offer) = match fetch(net, source, running, seen, job.now) {
        Ok(found) => found,
        Err(Fetched::NoInfoYet) => return (Outcome::NoInfoYet, None),
        Err(Fetched::Failed(why)) => return (Outcome::Failed(why), None),
    };
    // Verified and current: the replay floor moves up (`decide` refused an older `issued`).
    let issued = seen.highest_issued.map_or(m.issued, |h| h.max(m.issued));
    state.highest_issued = Some(issued.to_string());
    let outcome = match offer {
        Offer::UpToDate { stale } => Outcome::UpToDate { stale },
        Offer::Update { stale } if !job.install => Outcome::Available {
            version: m.version,
            stale,
        },
        Offer::Update { .. } => {
            let applied = download_and_apply(net, source, job, &m, lock);
            state.after_apply(m.version, &applied);
            match applied {
                Ok(desktop) => Outcome::Updated {
                    version: m.version,
                    desktop,
                },
                Err(why) => Outcome::Failed(why.to_string()),
            }
        }
    };
    (outcome, Some(m.version))
}

enum Fetched {
    NoInfoYet,
    Failed(String),
}

/// The first host whose file verifies and passes [`manifest::decide`]; every failure tries the next. A 404 from
/// every host before any file was ever verified here is "nothing published yet"; after one was, a failure (a
/// file that vanished is not "up to date").
fn fetch(
    net: &Net,
    source: &Source,
    running: Version,
    seen: &Seen,
    now: Timestamp,
) -> Result<(Manifest, Offer), Fetched> {
    let mut why = Vec::new();
    let mut all_missing = true;
    for url in &source.urls {
        let mut body = Vec::new();
        if let Err(e) = net.get(url, &mut body, MAX_ENVELOPE, ENVELOPE_WAIT, ENVELOPE_STALL) {
            all_missing &= matches!(e, DownloadError::Status(404));
            why.push(format!("{url}: {e}"));
            continue;
        }
        all_missing = false;
        let decided = manifest::open(&body, source.keys)
            .and_then(|m| manifest::decide(&m, running, seen, now).map(|offer| (m, offer)));
        match decided {
            Ok(found) => return Ok(found),
            Err(refusal) => why.push(format!("{url}: {refusal}")),
        }
    }
    if all_missing && seen.highest_issued.is_none() {
        Err(Fetched::NoInfoYet)
    } else {
        Err(Fetched::Failed(why.join("; ")))
    }
}

/// Why an update that was offered did not install.
#[derive(Debug)]
enum InstallError {
    /// Before anything in the install folder was touched (the staging folder, a download, its check).
    Download(String),
    Apply(ApplyError),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::Download(why) => f.write_str(why),
            InstallError::Apply(e) => write!(f, "{e}"),
        }
    }
}

/// Download both programs into the staging folder, check each against the signed size and SHA-256, then
/// [`update::apply`] them with the signed stamp. The downloads are deleted at the end, whatever happened.
fn download_and_apply(
    net: &Net,
    source: &Source,
    job: &Job<'_>,
    m: &Manifest,
    lock: &update::InstallLock,
) -> Result<DesktopStart, InstallError> {
    let staging = staging_dir(job.paths).map_err(InstallError::Download)?;
    let engine = download_path(&staging, FileKind::Engine);
    let desktop = download_path(&staging, FileKind::Desktop);
    let result = download_checked(net, source, m, FileKind::Engine, &engine)
        .and_then(|()| download_checked(net, source, m, FileKind::Desktop, &desktop))
        .map_err(InstallError::Download)
        .and_then(|()| {
            let stamp = format!("{} {}", m.version, m.build);
            update::apply(
                lock,
                job.dir,
                Checked {
                    path: &engine,
                    sha256: &m.engine.sha256,
                },
                Checked {
                    path: &desktop,
                    sha256: &m.desktop.sha256,
                },
                &stamp,
                job.paths,
                job.skip_start,
            )
            .map(|(_, started)| started)
            .map_err(InstallError::Apply)
        });
    fsx::remove_if_present(&engine);
    fsx::remove_if_present(&desktop);
    result
}

fn download_path(staging: &Path, kind: FileKind) -> PathBuf {
    staging.join(format!("{}{DOWNLOAD_MARK}", kind.published_name()))
}

/// `<state>/update/`, made owner-only, refused when it is a link or junction (NOM-368 L7).
///
/// # Errors
///
/// Why it cannot be used.
fn staging_dir(paths: &StatePaths) -> Result<PathBuf, String> {
    let dir = paths.root().join(STAGING_DIR);
    fsx::create_private_dir_all(&dir).map_err(|e| format!("{STAGING_DIR}/: {e}"))?;
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("{STAGING_DIR}/: {e}"))?;
    if fsx::is_link(&meta) || !meta.is_dir() {
        return Err(format!("{STAGING_DIR}/ is not a plain folder: refused"));
    }
    Ok(dir)
}

/// Download one program to `path` (a new file, never through a link), at most its signed size, hashed while
/// it streams; anything but exactly the signed size and SHA-256 deletes it.
///
/// # Errors
///
/// Why it is not the signed file.
fn download_checked(
    net: &Net,
    source: &Source,
    m: &Manifest,
    kind: FileKind,
    path: &Path,
) -> Result<(), String> {
    let name = kind.published_name();
    let spec = m.file(kind);
    let checked = (|| {
        fsx::remove_if_present(path);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        fsx::refuse_links(
            fsx::new_file_mode(&mut options, fsx::MODE_OWNER_ONLY).map_err(|e| e.to_string())?,
        );
        let file = options.open(path).map_err(|e| e.to_string())?;
        let mut sink = Hashing {
            file,
            hash: Sha256::new(),
        };
        let got = net
            .get(
                &source.file_url(m, kind),
                &mut sink,
                spec.size,
                FILE_WAIT,
                FILE_STALL,
            )
            .map_err(|e| e.to_string())?;
        sink.file.sync_all().map_err(|e| e.to_string())?;
        if got != spec.size {
            return Err(format!("{got} bytes, signed {}", spec.size));
        }
        if crate::crypto::hex(&sink.hash.finalize()) != spec.sha256 {
            return Err("its SHA-256 is not the signed one".to_owned());
        }
        Ok(())
    })();
    checked.map_err(|why| {
        fsx::remove_if_present(path);
        format!("{name}: {why}")
    })
}

/// A file that hashes what is written to it.
struct Hashing {
    file: std::fs::File,
    hash: Sha256,
}

impl io::Write for Hashing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.file.write(buf)?;
        self.hash.update(buf.get(..n).unwrap_or_default());
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// `update-state.json`. Every field optional on read (a newer engine may add some); unknown ones are dropped.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    highest_version: Option<String>,
    highest_issued: Option<String>,
    bad_version: Option<String>,
    last_check: Option<String>,
    last_ok: Option<String>,
    fails: u32,
    last_result: Option<String>,
}

/// Far above the real file (~300 bytes).
const STATE_LIMIT: usize = 4096;

impl State {
    /// The state and what it says was seen. Missing: a fresh start.
    ///
    /// # Errors
    ///
    /// A file that is there but cannot be read or parsed: never treated as fresh, so the replay floor cannot
    /// reset by itself.
    fn read(paths: &StatePaths) -> Result<(State, Seen), String> {
        let damaged = |what: &dyn std::fmt::Display| {
            format!("{STATE_FILE} is damaged ({what}); delete it to start over")
        };
        let state: State = match fsx::read_limited(&paths.root().join(STATE_FILE), STATE_LIMIT) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| damaged(&e))?,
            Err(fsx::ReadError::Io(e)) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(damaged(&e)),
        };
        let version = |v: Option<&str>| match v {
            None => Ok(None),
            Some(text) => Version::parse(text)
                .map(Some)
                .ok_or_else(|| damaged(&format!("version {text}"))),
        };
        let seen = Seen {
            highest_version: version(state.highest_version.as_deref())?,
            bad_version: version(state.bad_version.as_deref())?,
            highest_issued: match state.highest_issued.as_deref() {
                None => None,
                Some(text) => Some(
                    text.parse::<Timestamp>()
                        .map_err(|_| damaged(&format!("issued {text}")))?,
                ),
            },
        };
        Ok((state, seen))
    }

    /// After an install: a success raises the installed floor, a new Nomo Desktop that did not come up marks
    /// the version bad (never offered again). Other failures (a download, a disk, a lock) are tried again later.
    fn after_apply(&mut self, version: Version, applied: &Result<DesktopStart, InstallError>) {
        let raise = |slot: &mut Option<String>| {
            let old = slot.as_deref().and_then(Version::parse);
            *slot = Some(old.map_or(version, |o| o.max(version)).to_string());
        };
        match applied {
            Ok(_) => raise(&mut self.highest_version),
            Err(InstallError::Apply(ApplyError::DesktopNotUp { .. })) => {
                raise(&mut self.bad_version);
            }
            Err(_) => {}
        }
    }

    fn finish(&mut self, now: Timestamp, outcome: &Outcome) {
        let now = now.to_string();
        if matches!(outcome, Outcome::Failed(_)) {
            self.fails = self.fails.saturating_add(1);
        } else {
            self.fails = 0;
            self.last_ok = Some(now.clone());
        }
        self.last_check = Some(now);
        self.last_result = Some(outcome.result().to_owned());
    }

    fn write(&self, paths: &StatePaths) -> io::Result<()> {
        let text = serde_json::to_vec(self).map_err(io::Error::other)?;
        fsx::atomic_write(
            &paths.root().join(STATE_FILE),
            &text,
            Some(fsx::MODE_OWNER_ONLY),
        )
    }
}

/// `{event:"self-update",result,from,to?,stale?,desktop?,why?,state?}`: one line per run, no ids.
fn trace(job: &Job<'_>, to: Option<Version>, outcome: &Outcome, state_error: Option<&str>) {
    #[derive(Serialize)]
    struct Line<'a> {
        event: &'static str,
        result: &'static str,
        from: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        stale: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        desktop: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        why: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<&'a str>,
    }
    let (stale, desktop, why) = match outcome {
        Outcome::UpToDate { stale } | Outcome::Available { stale, .. } => (*stale, None, None),
        Outcome::Updated { desktop, .. } => (false, Some(desktop.as_str()), None),
        Outcome::Failed(why) => (false, None, Some(why.as_str())),
        _ => (false, None, None),
    };
    TraceFile::new(job.paths.session_trace()).write(
        Clock::real().now(),
        &Line {
            event: "self-update",
            result: outcome.result(),
            from: job.running.map(|v| v.to_string()),
            to: to.map(|v| v.to_string()),
            stale,
            desktop,
            why,
            state: state_error,
        },
    );
}

/// Is a Nomo agent plugin installed here, whose hooks run a plugin engine that brings the install folder up to
/// date (`update::run`)? Claude Code's or Codex's marketplace copy, or the `~/.nomo` checkout's engine, which
/// OpenCode, Cursor, Antigravity and Devin hooks run.
pub fn agent_plugin_present(ctx: &Ctx) -> bool {
    [AgentId::Claude, AgentId::Codex, AgentId::OpenCode]
        .into_iter()
        .any(|agent| ctx.installed(agent).yes())
}

/// `%LOCALAPPDATA%\Programs\Nomo Desktop`; none off Windows.
fn install_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        install::windows_install_dir(&crate::base::paths::process_env)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// `nomo update [--check]`.
pub fn main(args: &[String]) -> i32 {
    use crate::base::paths::process_env;
    let print = crate::commands::print;
    let install = match args {
        [] => true,
        [only] if only == "--check" => false,
        [only] if only == "-h" || only == "--help" => {
            print(USAGE);
            return 0;
        }
        _ => {
            print(USAGE);
            return 2;
        }
    };
    let running = Version::running();
    let Some(dir) = install_dir() else {
        print(&Outcome::NotInstalled.line(running));
        return 0;
    };
    let paths = StatePaths::from_env(&process_env);
    let plugin_present = agent_plugin_present(&Ctx::new(crate::setup::out::Out::new(false)));
    let job = Job {
        dir: &dir,
        paths: &paths,
        running,
        install,
        skip_start: crate::base::seams::Seams::from_env(&process_env).skip_helper,
        now: Timestamp::now(),
    };
    let outcome = run(Source::release().as_ref(), plugin_present, &job);
    print(&outcome.line(running));
    outcome.exit_code()
}

#[cfg(test)]
mod tests;
