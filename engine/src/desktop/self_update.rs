//! `nomo update` (NOM-368, PR 2): Nomo Desktop updates itself on a Windows computer with no agent plugin.
//! Fetch the owner's signed update file, decide, download both programs, install them with the same step a
//! plugin update uses (`update::apply`: under `setup.lock`, each copy hash-checked inside the install folder,
//! the new engine's `--version`, the health check, the roll-back). The scheduler that runs this daily is PR 3;
//! the signing script PR 4.
//!
//! THE ORDER IS THE SECURITY:
//! 1. No source: a release build whose owner key is still a placeholder, or a developer's build without
//!    `NOMO_UPDATE_MANIFEST_URL` ([`Source::from_env`]). Refused before any network call. A developer's build
//!    never asks the real hosts and a release build never trusts the test key (its private half is in this
//!    repo).
//! 2. Claude Code has the Nomo plugin registered and enabled: its hooks bring the install folder up to date
//!    (`update::run`, NOM-367); defer, and say why ([`claude_code_plugin`]).
//! 3. No install stamp: nothing installed, or a folder an install or roll-back left without one ("repair").
//!    An elevated process is refused here too, before any download (as `update::run`).
//! 4. UNLOCKED: the update file from nomo.gg, then raw GitHub (`MANIFEST_URLS`), at most `MAX_ENVELOPE` bytes,
//!    no redirect followed (the engine client has redirects off). Its signature is checked before its JSON is
//!    read (`update_manifest::open`), then `decide` against the floor (the running build, the installed one,
//!    the highest ever installed, a version that failed) and the newest `issued` verified. Every refusal tries
//!    the next host. When it offers an update, each program downloads into this run's own folder
//!    `<state>/update/<pid>-<nanos>/<published name>.download` (a name Windows will not run), from a URL built
//!    only from the signed version's integers, the signed host enum and a fixed name (`Manifest::file_url`),
//!    capped at its signed size, hashed while it streams; a size or SHA-256 that is not the signed one deletes
//!    it. `setup.lock` is not held for any of this: a slow download never blocks `nomo setup`.
//! 5. LOCKED: `setup.lock`, then the state and the install stamp read AGAIN and the decision made again (another
//!    install may have finished meanwhile). The try is recorded BEFORE the install folder changes, so a run
//!    killed half way counts; a version gets [`update::MAX_ATTEMPTS`] tries, then waits for a newer one. Then
//!    `update::apply` copies each program into the install folder and checks its SHA-256 there again before the
//!    rename (a file swapped after step 4 is refused). The stamp is the signed `<version> <build>`.
//!
//! WHAT IS REMEMBERED (`update-state.json`, written atomically under the lock): parsed versions, `issued`, the
//! tries, never the file's bytes or its signature (ECDSA signatures are malleable, see `update_manifest`). A
//! file that is there but unreadable refuses the update instead of starting over: the replay floor must not
//! reset by itself. Unknown fields are accepted and dropped at the next write (a newer engine's fields must
//! not stop an older one; this file is only ever read by this module).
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
use super::update::{self, ApplyError, Checked, DesktopStart, MAX_ATTEMPTS};
use super::update_manifest::{
    self as manifest, FileKind, Manifest, Offer, Seen, TrustedKey, Version,
};
use crate::base::clock::Clock;
use crate::base::fsx;
use crate::base::paths::{EnvLookup, StatePaths};
use crate::base::trace::TraceFile;
use crate::wire::relay::{DownloadError, RelayClient};

/// The entry `nomo update` runs (`cli.rs`, `setup::commands`).
pub const ENTRY: &str = "update";

/// A developer's build only: the one update file URL it asks (a staging file signed with the test key).
/// A release build never reads it.
pub const MANIFEST_URL_VAR: &str = "NOMO_UPDATE_MANIFEST_URL";

/// In the state folder: what this computer has verified and installed.
const STATE_FILE: &str = "update-state.json";
/// In the state folder: each run's download folder.
const STAGING_DIR: &str = "update";
/// A downloaded program's suffix: not `.exe`, so Windows never runs it.
const DOWNLOAD_MARK: &str = ".download";
/// A run folder older than this belongs to a run that was killed: its downloads are deleted. Far above one
/// run's longest download ([`FILE_WAIT`] for each of two files).
const STALE_RUN: Duration = Duration::from_secs(3600);

const MAX_ENVELOPE: u64 = manifest::MAX_ENVELOPE as u64;
const ENVELOPE_WAIT: Duration = Duration::from_secs(30);
const ENVELOPE_STALL: Duration = Duration::from_secs(15);
/// A program: 10 minutes in all, and no 60 s without a byte (NOM-368 L5).
const FILE_WAIT: Duration = Duration::from_secs(600);
const FILE_STALL: Duration = Duration::from_secs(60);
/// The longest `why` kept in `update-state.json` (the trace has the whole text).
const RESULT_LIMIT: usize = 300;

const USAGE: &str = "usage: nomo update [--check]\n  (none)    check for a newer Nomo Desktop and install it now\n  --check   check only; install nothing";

/// Where update files come from and which keys may sign them. Only [`Source::from_env`] makes one outside the
/// tests.
#[derive(Debug)]
pub struct Source {
    urls: Vec<String>,
    keys: &'static [TrustedKey],
    /// Plain `http://` allowed: a developer's staging seam (a local server) and the tests. Never a release.
    allow_http: bool,
    envelope_stall: Duration,
    file_stall: Duration,
    /// Tests: the local server that stands in for both file hosts (the path stays the one built from the
    /// signed fields).
    #[cfg(test)]
    files_origin: Option<String>,
}

impl Source {
    /// A release build (`dev_build` false): the real hosts and the owner's keys only, or `None` while the main
    /// key is a placeholder; [`MANIFEST_URL_VAR`] is ignored. A developer's build: only [`MANIFEST_URL_VAR`]'s
    /// URL with only the test key, or `None` without it, so a developer's build never asks the real hosts.
    pub fn from_env(dev_build: bool, env: &impl EnvLookup) -> Option<Self> {
        Self::pick(dev_build, manifest::release_keys_configured(), env)
    }

    /// [`Source::from_env`] with "is the owner's key in yet" passed in (the tests see a release source today).
    fn pick(dev_build: bool, keys_configured: bool, env: &impl EnvLookup) -> Option<Self> {
        let (urls, keys, allow_http) = if dev_build {
            let url = env(MANIFEST_URL_VAR).filter(|u| !u.is_empty())?;
            (vec![url], &[manifest::DEV_TEST_KEY][..], true)
        } else {
            if !keys_configured {
                return None;
            }
            let urls = manifest::MANIFEST_URLS
                .iter()
                .map(|u| (*u).to_owned())
                .collect();
            (urls, manifest::release_keys(), false)
        };
        Some(Source {
            urls,
            keys,
            allow_http,
            envelope_stall: ENVELOPE_STALL,
            file_stall: FILE_STALL,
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
    /// Would Nomo Desktop and the helper start elevated (`install::starts_elevated`)?
    pub elevated: bool,
    pub now: Timestamp,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No source: the release key is a placeholder (or a developer's build without its seam). Nothing was
    /// checked, no network call.
    NotConfigured,
    /// An agent plugin's updates own the install folder (why).
    Deferred(String),
    /// No install folder: nothing to update.
    NotInstalled,
    /// An install folder with no stamp: an install or roll-back did not finish.
    NeedsRepair,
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
    /// This version failed [`MAX_ATTEMPTS`] tries: not tried again; a newer one will be.
    GaveUp { version: Version },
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
            Outcome::Deferred(_) => "deferred",
            Outcome::NotInstalled => "not-installed",
            Outcome::NeedsRepair => "needs-repair",
            Outcome::DevBuild => "dev-build",
            Outcome::Busy => "busy",
            Outcome::NoInfoYet => "no-info",
            Outcome::UpToDate { .. } => "up-to-date",
            Outcome::Available { .. } => "available",
            Outcome::GaveUp { .. } => "gave-up",
            Outcome::Updated { .. } => "updated",
            Outcome::Failed(_) => "failed",
        }
    }

    fn why(&self) -> Option<&str> {
        match self {
            Outcome::Deferred(why) | Outcome::Failed(why) => Some(why),
            _ => None,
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
            Outcome::Deferred(why) => {
                format!("{why}: its updates keep Nomo Desktop up to date, so nothing was checked.")
            }
            Outcome::NotInstalled => {
                "Nomo Desktop is not installed on this computer, so there is nothing to \
                 update (`nomo update` is for Nomo Desktop on Windows)."
                    .to_owned()
            }
            Outcome::NeedsRepair => {
                "Nomo Desktop's install folder needs repair (an earlier install did not \
                 finish): run `npx nomo-ai` to install it again."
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
            Outcome::GaveUp { version } => format!(
                "Nomo {version} failed to install {MAX_ATTEMPTS} times, so it is not tried again (a newer \
                 version will be). Run `npx nomo-ai` to install it by hand."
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
        i32::from(matches!(
            self,
            Outcome::Failed(_) | Outcome::Busy | Outcome::NeedsRepair | Outcome::GaveUp { .. }
        ))
    }
}

/// A run's end: the outcome, and why `update-state.json` could not be written, if it could not (the outcome
/// stands: an install that happened is not undone by that, but the person is told).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub outcome: Outcome,
    pub state_error: Option<String>,
}

/// THE RUN. `source`: [`Source::from_env`]. `plugin`: [`claude_code_plugin`]. Traces one `self-update` line,
/// whatever the end.
pub fn run(source: Option<&Source>, plugin: Option<&str>, job: &Job<'_>) -> Ran {
    let mut to = None;
    let (outcome, state_error) = run_untraced(source, plugin, job, &mut to);
    trace(job, to, &outcome, state_error.as_deref());
    Ran {
        outcome,
        state_error,
    }
}

fn run_untraced(
    source: Option<&Source>,
    plugin: Option<&str>,
    job: &Job<'_>,
    to: &mut Option<Version>,
) -> (Outcome, Option<String>) {
    let Some(source) = source else {
        return (Outcome::NotConfigured, None);
    };
    if let Some(plugin) = plugin {
        // Said in the state too, so `status` can tell why this computer never updates by itself.
        let outcome = Outcome::Deferred(format!("{plugin} is installed and enabled"));
        let state_error = note_only(job, &outcome);
        return (outcome, state_error);
    }
    let Some(running) = job.running else {
        return (Outcome::DevBuild, None);
    };
    let installed = match installed_version(job.dir) {
        Ok(installed) => installed,
        Err(early) => return (early, None),
    };
    // As setup and `update::run`: Nomo Desktop and the helper would run elevated. Before any download.
    if !job.skip_start && job.elevated {
        return (Outcome::Failed(ApplyError::Elevated.to_string()), None);
    }
    let (before, seen) = match State::read(job.paths) {
        Ok(read) => read,
        Err(why) => return (Outcome::Failed(why), None),
    };
    // UNLOCKED: fetch, decide, download.
    let (fetched, downloads) = match Net::new() {
        Ok(net) => {
            let fetched = fetch(&net, source, floor(running, installed), &seen, job.now);
            let downloads = match &fetched {
                // Not worth 20 MB when this version is already given up on; re-checked under the lock.
                Ok((m, Offer::Update { .. })) if job.install && !before.gave_up(m.version) => {
                    Some(Downloads::fetch(&net, source, job.paths, m))
                }
                _ => None,
            };
            net.runtime.shutdown_background();
            (fetched, downloads)
        }
        Err(why) => (Err(Fetched::Failed(why)), None),
    };
    // LOCKED: decide again with what is true now, then install.
    let lock = match update::install_lock(job.paths) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return (Outcome::Busy, None),
        Err(e) => return (Outcome::Failed(format!("lock: {e}")), None),
    };
    let (mut state, seen) = match State::read(job.paths) {
        Ok(read) => read,
        Err(why) => return (Outcome::Failed(why), None),
    };
    let installed = match installed_version(job.dir) {
        Ok(installed) => installed,
        Err(early) => return (early, None),
    };
    let outcome = match fetched {
        Err(Fetched::NoInfoYet) if seen.highest_issued.is_none() => Outcome::NoInfoYet,
        Err(Fetched::NoInfoYet) => {
            Outcome::Failed("no update file at any host, after one was verified".to_owned())
        }
        Err(Fetched::Failed(why)) => Outcome::Failed(why),
        Ok((m, _)) => {
            *to = Some(m.version);
            match manifest::decide(&m, floor(running, installed), &seen, job.now) {
                Err(refusal) => Outcome::Failed(refusal.to_string()),
                Ok(offer) => {
                    // Verified and current: the replay floor moves up (`decide` refused an older `issued`).
                    let issued = seen.highest_issued.map_or(m.issued, |h| h.max(m.issued));
                    state.highest_issued = Some(issued.to_string());
                    settle(offer, &m, downloads.as_ref(), job, &lock, &mut state)
                }
            }
        }
    };
    state.finish(job.now, &outcome);
    let state_error = state
        .write(job.paths)
        .err()
        .map(|e| format!("{STATE_FILE} could not be written: {e}"));
    // The lock goes first (declared after the downloads), then the downloads are deleted.
    (outcome, state_error)
}

/// Under the lock, a decided offer: report it, or record the try and install what was downloaded.
fn settle(
    offer: Offer,
    m: &Manifest,
    downloads: Option<&Downloads>,
    job: &Job<'_>,
    lock: &update::InstallLock,
    state: &mut State,
) -> Outcome {
    let past_expiry = match offer {
        Offer::UpToDate { stale } => return Outcome::UpToDate { stale },
        Offer::Update { stale } => stale,
    };
    if !job.install {
        return Outcome::Available {
            version: m.version,
            stale: past_expiry,
        };
    }
    if state.gave_up(m.version) {
        return Outcome::GaveUp { version: m.version };
    }
    let (engine, desktop) = match downloads.map(|d| &d.files) {
        Some(Ok((engine, desktop))) => (engine, desktop),
        Some(Err(why)) => return Outcome::Failed(why.clone()),
        None => return Outcome::Failed("nothing was downloaded".to_owned()),
    };
    // The try is on disk before the install folder changes: a run killed half way counts (as
    // `update::run`'s `update-tried`). Not recorded, not installed.
    state.count_try(m.version);
    if let Err(e) = state.write(job.paths) {
        return Outcome::Failed(format!(
            "{STATE_FILE} could not be written, so nothing was installed: {e}"
        ));
    }
    let applied = update::apply(
        lock,
        job.dir,
        Checked {
            path: engine,
            sha256: &m.engine.sha256,
        },
        Checked {
            path: desktop,
            sha256: &m.desktop.sha256,
        },
        &format!("{} {}", m.version, m.build),
        job.paths,
        job.skip_start,
    )
    .map(|(_, started)| started);
    state.after_apply(m.version, &applied);
    match applied {
        Ok(desktop) => Outcome::Updated {
            version: m.version,
            desktop,
        },
        Err(why) => Outcome::Failed(why.to_string()),
    }
}

/// The install folder's version, from its stamp (`None`: a stamp whose version is not plain). No stamp: not
/// installed, or a folder that needs repair (an install or roll-back that did not finish), which is never
/// installed over (as `update::decide`: an uninstall that stopped half way is not undone either).
///
/// # Errors
///
/// [`Outcome::NotInstalled`] or [`Outcome::NeedsRepair`].
fn installed_version(dir: &Path) -> Result<Option<Version>, Outcome> {
    match install::installed_build(dir) {
        Some(stamp) => Ok(Version::parse(
            stamp.split_once(' ').map_or(stamp.as_str(), |(v, _)| v),
        )),
        None if dir.is_dir() => Err(Outcome::NeedsRepair),
        None => Err(Outcome::NotInstalled),
    }
}

/// The running build's version, raised to the installed one's when that is newer.
fn floor(running: Version, installed: Option<Version>) -> Version {
    installed.map_or(running, |i| i.max(running))
}

/// A deferred run: only `last_check` and `last_result` are written, under the lock when it is free (busy:
/// skipped, the next run says the same). Returns why the state could not be written.
fn note_only(job: &Job<'_>, outcome: &Outcome) -> Option<String> {
    let _lock = update::install_lock(job.paths).ok()?;
    let (mut state, _) = State::read(job.paths).ok()?;
    state.last_check = Some(job.now.to_string());
    state.last_result = Some(result_text(outcome));
    state
        .write(job.paths)
        .err()
        .map(|e| format!("{STATE_FILE} could not be written: {e}"))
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

    /// GET `url` into `out` (see [`RelayClient::download_to`]). HTTPS only unless the source allows a local
    /// staging server (a developer's build, the tests).
    fn get(
        &self,
        source: &Source,
        url: &str,
        out: &mut impl io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        if !source.allow_http && !url.starts_with("https://") {
            return Err(DownloadError::Setup);
        }
        self.runtime
            .block_on(self.client.download_to(url, out, max, total, stall))
    }
}

enum Fetched {
    NoInfoYet,
    Failed(String),
}

/// The first host whose file verifies and passes [`manifest::decide`]; every failure tries the next. A 404 from
/// every host is [`Fetched::NoInfoYet`] (the caller tells "nothing published yet" from "the file vanished").
fn fetch(
    net: &Net,
    source: &Source,
    floor: Version,
    seen: &Seen,
    now: Timestamp,
) -> Result<(Manifest, Offer), Fetched> {
    let mut why = Vec::new();
    let mut all_missing = true;
    for url in &source.urls {
        let mut body = Vec::new();
        if let Err(e) = net.get(
            source,
            url,
            &mut body,
            MAX_ENVELOPE,
            ENVELOPE_WAIT,
            source.envelope_stall,
        ) {
            all_missing &= matches!(e, DownloadError::Status(404));
            why.push(format!("{url}: {e}"));
            continue;
        }
        all_missing = false;
        let decided = manifest::open(&body, source.keys)
            .and_then(|m| manifest::decide(&m, floor, seen, now).map(|offer| (m, offer)));
        match decided {
            Ok(found) => return Ok(found),
            Err(refusal) => why.push(format!("{url}: {refusal}")),
        }
    }
    if all_missing {
        Err(Fetched::NoInfoYet)
    } else {
        Err(Fetched::Failed(why.join("; ")))
    }
}

/// One run's downloads, in its own folder (two runs at once never share a file).
struct Downloads {
    dir: Option<PathBuf>,
    /// The engine and Nomo Desktop, each exactly the signed file; or why not.
    files: Result<(PathBuf, PathBuf), String>,
}

impl Downloads {
    /// Make this run's folder (and delete what killed runs left), then download and check both programs.
    fn fetch(net: &Net, source: &Source, paths: &StatePaths, m: &Manifest) -> Self {
        let dir = match run_dir(paths) {
            Ok(dir) => dir,
            Err(why) => {
                return Downloads {
                    dir: None,
                    files: Err(why),
                };
            }
        };
        let engine = download_path(&dir, FileKind::Engine);
        let desktop = download_path(&dir, FileKind::Desktop);
        let files = download_checked(net, source, m, FileKind::Engine, &engine)
            .and_then(|()| download_checked(net, source, m, FileKind::Desktop, &desktop))
            .map(|()| (engine, desktop));
        Downloads {
            dir: Some(dir),
            files,
        }
    }
}

/// Whatever way the run ends (busy, refused, installed, a panic), its downloads go.
impl Drop for Downloads {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            remove_run_dir(dir);
        }
    }
}

fn download_path(dir: &Path, kind: FileKind) -> PathBuf {
    dir.join(format!("{}{DOWNLOAD_MARK}", kind.published_name()))
}

/// Delete a run folder's two downloads, then the folder (left when anything else is in it: nothing is
/// deleted that this module did not name).
fn remove_run_dir(dir: &Path) {
    for kind in [FileKind::Engine, FileKind::Desktop] {
        fsx::remove_if_present(&download_path(dir, kind));
    }
    let _ = std::fs::remove_dir(dir);
}

/// A new folder for this run, `<state>/update/<pid>-<nanos>/`, owner-only; `<state>/update/` refused when it is
/// a link or junction (NOM-368 L7). Run folders older than [`STALE_RUN`] (a killed run's) are emptied first.
///
/// # Errors
///
/// Why there is none.
fn run_dir(paths: &StatePaths) -> Result<PathBuf, String> {
    let staging = paths.root().join(STAGING_DIR);
    fsx::create_private_dir_all(&staging).map_err(|e| format!("{STAGING_DIR}/: {e}"))?;
    let plain_dir = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|m| !fsx::is_link(&m) && m.is_dir())
    };
    if !plain_dir(&staging) {
        return Err(format!("{STAGING_DIR}/ is not a plain folder: refused"));
    }
    if let Ok(entries) = std::fs::read_dir(&staging) {
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STALE_RUN));
            if old && plain_dir(&entry.path()) {
                remove_run_dir(&entry.path());
            }
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = staging.join(format!("{}-{nanos}", std::process::id()));
    fsx::create_dir_mode(&dir, 0o700).map_err(|e| format!("{STAGING_DIR}/: {e}"))?;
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
                source,
                &source.file_url(m, kind),
                &mut sink,
                spec.size,
                FILE_WAIT,
                source.file_stall,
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

/// `update-state.json`. Every field optional on read; unknown ones are dropped at the next write (see the
/// module docs).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    highest_version: Option<String>,
    highest_issued: Option<String>,
    bad_version: Option<String>,
    /// The version the last install try was for, and how many tries it has had (counted before the install
    /// folder changes), and how many of them in a row ended with a new Nomo Desktop or engine that did not
    /// come up.
    tried_version: Option<String>,
    tries: u32,
    not_up: u32,
    last_check: Option<String>,
    last_ok: Option<String>,
    fails: u32,
    last_result: Option<String>,
}

/// Far above the real file (~400 bytes).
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
        version(state.tried_version.as_deref())?;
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

    /// Has `version` used up its tries?
    fn gave_up(&self, version: Version) -> bool {
        self.tries >= MAX_ATTEMPTS && self.tried_version.as_deref() == Some(&*version.to_string())
    }

    /// One more try for `version` (the first of a newer version starts over).
    fn count_try(&mut self, version: Version) {
        let version = version.to_string();
        if self.tried_version.as_deref() == Some(&*version) {
            self.tries = self.tries.saturating_add(1);
        } else {
            self.tried_version = Some(version);
            self.tries = 1;
            self.not_up = 0;
        }
    }

    /// After an install try: a success raises the installed floor and forgets the tries. A new engine or Nomo
    /// Desktop that did not come up ([`MAX_ATTEMPTS`] times in a row for this version: one can be an antivirus
    /// scanning a fresh `.exe` past the wait) marks the version bad, never offered again. Any other failure (a
    /// disk, a rename) only uses up a try.
    fn after_apply(&mut self, version: Version, applied: &Result<DesktopStart, ApplyError>) {
        let raise = |slot: &mut Option<String>| {
            let old = slot.as_deref().and_then(Version::parse);
            *slot = Some(old.map_or(version, |o| o.max(version)).to_string());
        };
        match applied {
            Ok(_) => {
                raise(&mut self.highest_version);
                self.tried_version = None;
                self.tries = 0;
                self.not_up = 0;
            }
            Err(ApplyError::DesktopNotUp { .. } | ApplyError::NotRunnable { .. }) => {
                self.not_up = self.not_up.saturating_add(1);
                if self.not_up >= MAX_ATTEMPTS {
                    raise(&mut self.bad_version);
                }
            }
            Err(_) => self.not_up = 0,
        }
    }

    fn finish(&mut self, now: Timestamp, outcome: &Outcome) {
        let now = now.to_string();
        if matches!(outcome, Outcome::Failed(_) | Outcome::GaveUp { .. }) {
            self.fails = self.fails.saturating_add(1);
        } else {
            self.fails = 0;
            self.last_ok = Some(now.clone());
        }
        self.last_check = Some(now);
        self.last_result = Some(result_text(outcome));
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

/// `last_result`: the result word, with its reason (cut to [`RESULT_LIMIT`] bytes, so the file stays far
/// under [`STATE_LIMIT`]).
fn result_text(outcome: &Outcome) -> String {
    let result = outcome.result();
    let Some(why) = outcome.why() else {
        return result.to_owned();
    };
    let mut end = why.len().min(RESULT_LIMIT);
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    format!("{result}: {}", why.get(..end).unwrap_or_default())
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
    let (stale, desktop) = match outcome {
        Outcome::UpToDate { stale } | Outcome::Available { stale, .. } => (*stale, None),
        Outcome::Updated { desktop, .. } => (false, Some(desktop.as_str())),
        _ => (false, None),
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
            why: outcome.why(),
            state: state_error,
        },
    );
}

/// Has Claude Code the Nomo plugin (`nomo-cc@…`) registered AND not turned off? Then its hooks run the
/// plugin's engine (`bin/nomo-hook.exe`, NOM-333), which brings the install folder up to date (`update::run`),
/// and `nomo update` defers. Evidence only, never a guess from a folder: the plugin's entry in
/// `plugins/installed_plugins.json` (what `claude plugin uninstall`, setup's uninstall step, removes; a cache
/// folder can outlive it), and no `false` for it in `settings.json`'s `enabledPlugins`. Claude Code's
/// folders: `~/.claude` and each `CLAUDE_CONFIG_DIR` entry (as `activity::claude::claude_roots`).
///
/// Only Claude Code: the other agents' Nomo hooks are POSIX shell that look for a macOS or Linux engine
/// (`plugin/hooks/codex-hooks.json`, the Devin and Cursor hooks), so on Windows they never reach `update::run`;
/// deferring to them would leave the computer with no updates at all.
///
/// Returns what was found ("Claude Code's Nomo plugin (nomo-cc@nomo)"), for the output, trace and state.
pub fn claude_code_plugin(env: &impl EnvLookup) -> Option<String> {
    #[derive(Deserialize)]
    #[expect(
        clippy::zero_sized_map_values,
        reason = "only the plugin names are read; each entry's value is skipped unparsed"
    )]
    struct Installed {
        #[serde(default)]
        plugins: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
    }
    /// `enabledPlugins` only; a value is `true`, `false` or whatever a later Claude Code writes there.
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default, rename = "enabledPlugins")]
        enabled: std::collections::BTreeMap<String, serde_json::Value>,
    }
    const LIMIT: usize = 4 * 1024 * 1024;
    let home = crate::base::paths::home_text(env);
    let configured = env("CLAUDE_CONFIG_DIR").unwrap_or_default();
    let dirs = std::iter::once(format!("{home}/.claude")).chain(
        configured
            .split(',')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
    );
    for dir in dirs {
        let dir = Path::new(&dir);
        let Some(installed) =
            fsx::read_limited_following(&dir.join("plugins/installed_plugins.json"), LIMIT)
                .ok()
                .and_then(|t| serde_json::from_str::<Installed>(&t).ok())
        else {
            continue;
        };
        let settings = fsx::read_limited_following(&dir.join("settings.json"), LIMIT)
            .ok()
            .and_then(|t| serde_json::from_str::<Settings>(&t).ok());
        let turned_off = |name: &str| {
            settings
                .as_ref()
                .and_then(|s| s.enabled.get(name))
                .is_some_and(|v| *v == serde_json::Value::Bool(false))
        };
        if let Some(name) = installed
            .plugins
            .keys()
            .find(|name| name.starts_with("nomo-cc@") && !turned_off(name))
        {
            return Some(format!("Claude Code's Nomo plugin ({name})"));
        }
    }
    None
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
    let job = Job {
        dir: &dir,
        paths: &paths,
        running,
        install,
        skip_start: crate::base::seams::Seams::from_env(&process_env).skip_helper,
        elevated: install::starts_elevated(&process_env),
        now: Timestamp::now(),
    };
    let source = Source::from_env(crate::hook::shim_upkeep::DEV_BUILD, &process_env);
    let ran = run(
        source.as_ref(),
        claude_code_plugin(&process_env).as_deref(),
        &job,
    );
    print(&ran.outcome.line(running));
    if let Some(e) = &ran.state_error {
        print(&format!("Note: {e}; the next check may repeat this one."));
    }
    ran.outcome.exit_code()
}

#[cfg(test)]
mod tests;
