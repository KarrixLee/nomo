//! `nomo update` (NOM-368, PR 2): Nomo Desktop updates itself, on Windows and (NOM-341, slice 8) on the Mac.
//! Fetch the owner's signed update file, decide, download what it names, install it. Windows: both programs,
//! with the same step a plugin update uses (`update::apply`: under `setup.lock`, each copy hash-checked inside
//! the install folder, the new engine's `--version`, the health check, the roll-back). macOS: the signed app's
//! zip, swapped in whole beside the old bundle (`mac_app::apply`: codesign against Nomo's team, the signed
//! engine hash, `--version`, the same health check and roll-back). The installed Nomo Desktop runs it about
//! daily as `nomo update --background` (`update_schedule`, PR 3); the signing script is PR 4.
//!
//! THE PLUGIN COPY RIDES IN THE ENGINE (NOM-378): Nomo Desktop fills `~/.nomo` from the plugin copy the Windows
//! engine carries (`setup::engine_copy`, `nomo setup --from-engine`), so the signed engine hash covers it and the
//! engine's rename installs it. No third file, no folder beside the exes to go stale or be half replaced.
//!
//! ONE TRUST CHAIN FOR BOTH: the Mac file is the same signed envelope, verified with the same keys and the same
//! rules, with its own product and path (`update_manifest::Platform`). While the owner's key is a placeholder
//! both refuse the same way, before any network call ([`Outcome::NotConfigured`]). The app zip's SHA-256 and
//! size come from that signed file only; GitHub serves the bytes.
//!
//! THE ORDER IS THE SECURITY:
//! 1. No source: a release build whose owner key is still a placeholder, or a developer's build without
//!    `NOMO_UPDATE_MANIFEST_URL` ([`Source::from_env`]). Refused before any network call. A developer's build
//!    never fetches the UPDATE FILE from the real hosts (the programs it offers still come from the signed
//!    host), and a release build never trusts the test key (its private half is in this repo).
//! 2. No install stamp: nothing installed, or a folder an install or roll-back left without one ("repair").
//!    An elevated process is refused here too, before any download (as `update::run`).
//! 3. UNLOCKED: the update file from nomo.gg, then raw GitHub (`Platform::manifest_urls`), at most `MAX_ENVELOPE` bytes,
//!    no redirect followed (the engine client has redirects off). Its signature is checked before its JSON is
//!    read (`update_manifest::open`), then `decide` against the floor (the running build, the installed one,
//!    the highest ever installed, a version that failed) and the newest `issued` verified. Every refusal tries
//!    the next host. When it offers an update, each program downloads into this run's own folder
//!    `<state>/update/<pid>-<nanos>/<published name>.download` (a name Windows will not run), from a URL built
//!    only from the signed version's integers, the signed host enum and a fixed name (`Manifest::file_url`),
//!    capped at its signed size, hashed while it streams; a size or SHA-256 that is not the signed one deletes
//!    it. `setup.lock` is not held for any of this: a slow download never blocks `nomo setup`. The Mac app is
//!    a GitHub release asset, which GitHub serves by a redirect: that download alone follows one
//!    (`RelayClient::download_following`, at most 3), only over HTTPS to GitHub's own hosts
//!    (`mac_bundle::may_follow`, the list `nomo setup`'s install uses too); every other download and the update
//!    file never follow any. A Mac app this account cannot replace is not downloaded at all
//!    ([`Outcome::ByHand`]).
//! 4. LOCKED: `setup.lock`, then the state and the install stamp read AGAIN and the decision made again (another
//!    install may have finished meanwhile). The try is recorded BEFORE the install folder changes, so a run
//!    killed half way counts; a version gets [`update::MAX_ATTEMPTS`] tries, then waits for a newer one. Then
//!    `update::apply` copies each program into the install folder and checks its SHA-256 there again before the
//!    rename (a file swapped after step 3 is refused). The stamp is the signed `<version> <build>`.
//!
//! NO DEFERRAL TO AN AGENT PLUGIN: this runs beside them. It would wait only for a plugin that updates itself,
//! and none does by default on Windows: Claude Code updates a third-party marketplace's plugins only when the
//! user turned auto-update on for it ("Off by default: every other marketplace, including ... third-party
//! marketplaces", <https://code.claude.com/docs/en/discover-plugins>, "Keep plugins updated"); OpenCode's
//! checkout moves only on `/nomo-update` or `bunx nomo-ai` (`commands/opencode_update.rs`); the Codex, Devin
//! and Cursor hooks never run the Windows engine. Running both is safe: `update::run` and this take
//! `setup.lock`, and `update::run` replaces the install folder only with a newer version (`update::decide`),
//! so a plugin never takes Nomo Desktop back down.
//!
//! WHAT IS REMEMBERED (`update-state.json`, written atomically under the lock): parsed versions, `issued`, the
//! tries, never the file's bytes or its signature (ECDSA signatures are malleable, see `update_manifest`). A
//! file that is there but unreadable refuses the update instead of starting over: the replay floor must not
//! reset by itself. Unknown fields are kept as they are at every write ([`State`]'s `extra`): an older engine
//! never erases a newer one's field (a newer floor, say), and never refuses to run over one.
//!
//! Downloads land in the private state folder, not beside the install folder: `update::apply` copies (it never
//! renames a source in), so the same volume buys nothing, and the state folder is the guarded, owner-only one.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::install;
use super::update::{self, ApplyError, Checked, DesktopStart, MAX_ATTEMPTS};
use super::update_manifest::{
    self as manifest, FileKind, Manifest, Offer, Platform, Seen, TrustedKey, Version,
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

const USAGE: &str = "usage: nomo update [--check|--off|--on]\n  (none)    check for a newer Nomo Desktop and install it now\n  --check   check only; install nothing\n  --off     stop Nomo Desktop's automatic checks (`nomo update` still works)\n  --on      let Nomo Desktop check again";
/// `--verify-file` in a release build.
const VERIFY_FILE_REFUSED: &str =
    "`nomo update --verify-file` is for developer builds only (tools/sign-update.sh builds one).";

/// Nomo Desktop's scheduled run (`update_schedule`): a run by hand, quiet. Exit 0 means the next check is the
/// daily one, anything else backs off.
pub const BACKGROUND: &str = "--background";

/// `NOMO_DISABLE_AUTOUPDATE=1` stops the automatic checks, as `nomo update --off` does.
pub const OFF_VAR: &str = "NOMO_DISABLE_AUTOUPDATE";

/// Is [`OFF_VAR`] set (see [`auto_update_off`])?
pub fn env_off(env: &impl EnvLookup) -> bool {
    env(OFF_VAR).is_some_and(|v| !matches!(v.trim(), "" | "0"))
}

/// Why the automatic checks are off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    /// [`OFF_VAR`] is set.
    Env,
    /// `nomo update --off` (the `no-auto-update` flag).
    Flag,
}

/// Are the automatic checks off? [`OFF_VAR`] counts when set to anything but empty or `0`: a person who set it
/// at all meant "off". Only automatic checks: `nomo update` by hand still runs (it is the person asking).
pub fn auto_update_off(paths: &StatePaths, env: &impl EnvLookup) -> Option<Off> {
    if env_off(env) {
        Some(Off::Env)
    } else if fsx::flag_exists(&paths.no_auto_update()) {
        Some(Off::Flag)
    } else {
        None
    }
}

/// Where update files come from and which keys may sign them. Only [`Source::from_env`] makes one outside the
/// tests.
#[derive(Debug)]
pub struct Source {
    /// Whose file: this build's own ([`Platform::THIS`]) outside the tests.
    platform: Platform,
    urls: Vec<String>,
    keys: &'static [TrustedKey],
    /// Plain `http://` allowed: a developer's staging seam (a local server) and the tests. Never a release.
    allow_http: bool,
    envelope_stall: Duration,
    file_stall: Duration,
    /// How the Mac app is checked and opened: always `mac_app::Checks::production()` (Nomo's Developer ID team,
    /// Gatekeeper) outside the tests, which put an ad-hoc-signed stand-in app through the same steps.
    #[cfg(target_os = "macos")]
    app: super::mac_app::Checks,
    /// Tests: the local server that stands in for both file hosts (the path stays the one built from the
    /// signed fields).
    #[cfg(test)]
    files_origin: Option<String>,
}

impl Source {
    /// This build's source, chosen by the `DEV_BUILD` constant itself, so a release binary holds neither the
    /// seam's code nor the test key: [`Source::release`] in a release build, [`Source::developer`] in a
    /// developer's.
    pub fn from_env(env: &impl EnvLookup) -> Option<Self> {
        if crate::hook::shim_upkeep::DEV_BUILD {
            Self::developer(env)
        } else {
            Self::release(manifest::release_keys_configured())
        }
    }

    /// The real hosts and the owner's keys only, HTTPS only; `None` while the main key is a placeholder
    /// (`keys_configured`). [`MANIFEST_URL_VAR`] is never read.
    fn release(keys_configured: bool) -> Option<Self> {
        keys_configured.then(|| {
            let urls = Platform::THIS
                .manifest_urls()
                .iter()
                .map(|u| (*u).to_owned())
                .collect();
            Self::new(urls, manifest::release_keys(), false)
        })
    }

    /// Only [`MANIFEST_URL_VAR`]'s URL (a staging file, `http://` allowed for a local server), with only the
    /// test key; `None` without it, so a developer's build never fetches the update file from the real hosts.
    fn developer(env: &impl EnvLookup) -> Option<Self> {
        let url = env(MANIFEST_URL_VAR).filter(|u| !u.is_empty())?;
        Some(Self::new(vec![url], &[manifest::DEV_TEST_KEY], true))
    }

    fn new(urls: Vec<String>, keys: &'static [TrustedKey], allow_http: bool) -> Self {
        Source {
            platform: Platform::THIS,
            urls,
            keys,
            allow_http,
            envelope_stall: ENVELOPE_STALL,
            file_stall: FILE_STALL,
            #[cfg(target_os = "macos")]
            app: super::mac_app::Checks::production(),
            #[cfg(test)]
            files_origin: None,
        }
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "only the tests' stand-in host reads it")
    )]
    fn file_url(&self, m: &Manifest, kind: FileKind) -> String {
        let url = m.file_url(kind);
        #[cfg(test)]
        if let Some(origin) = &self.files_origin {
            for host in [
                "https://raw.githubusercontent.com",
                "https://nomo.gg",
                "https://github.com",
            ] {
                if let Some(path) = url.strip_prefix(host) {
                    return format!("{origin}{path}");
                }
            }
        }
        url
    }

    /// May the Mac app's download go on to `url` (a redirect's target)? GitHub's own hosts over HTTPS
    /// (`mac_bundle::may_follow`); the tests' stand-in host too.
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "only the tests' stand-in host reads it")
    )]
    fn may_follow(&self, url: &reqwest::Url) -> bool {
        #[cfg(test)]
        if self
            .files_origin
            .as_deref()
            .and_then(|origin| reqwest::Url::parse(origin).ok())
            .is_some_and(|origin| origin.origin() == url.origin())
        {
            return true;
        }
        super::mac_bundle::may_follow(url)
    }
}

/// One `nomo update` run's facts.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts of one run, each read in one place; no two make a state machine"
)]
pub struct Job<'a> {
    /// The install folder (`%LOCALAPPDATA%\Programs\Nomo Desktop`), or on the Mac the app bundle
    /// (`mac_app::installed_bundle`).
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
    /// Nomo Desktop's scheduled run ([`BACKGROUND`]), for the trace.
    pub background: bool,
    pub now: Timestamp,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No source: the release key is a placeholder (or a developer's build without its seam). Nothing was
    /// checked, no network call.
    NotConfigured,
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
    /// `--background` while the automatic checks are off (turned off after the scheduler looked): nothing
    /// checked.
    Off,
    /// macOS: a newer version is signed and offered, but this account cannot replace the app (a root-owned
    /// bundle, a folder it cannot write): nothing downloaded, never elevated. The menu shows "Update available"
    /// ([`update_by_hand`]).
    ByHand { version: Version },
}

impl Outcome {
    fn result(&self) -> &'static str {
        match self {
            Outcome::NotConfigured => "not-configured",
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
            Outcome::Off => "off",
            Outcome::ByHand { .. } => "by-hand",
        }
    }

    fn why(&self) -> Option<&str> {
        match self {
            Outcome::Failed(why) => Some(why),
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
            Outcome::NotInstalled => {
                "Nomo Desktop is not installed on this computer, so there is nothing to \
                 update (`nomo update` updates the Nomo Desktop app)."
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
            Outcome::Off => "Automatic updates are off; nothing was checked.".to_owned(),
            Outcome::ByHand { version } => by_hand_line(*version, &have),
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

/// THE RUN. `source`: [`Source::from_env`]. Traces one `self-update` line,
/// whatever the end.
pub fn run(source: Option<&Source>, job: &Job<'_>) -> Ran {
    let mut to = None;
    let (outcome, state_error) = run_untraced(source, job, &mut to);
    trace(job, to, &outcome, state_error.as_deref());
    Ran {
        outcome,
        state_error,
    }
}

fn run_untraced(
    source: Option<&Source>,
    job: &Job<'_>,
    to: &mut Option<Version>,
) -> (Outcome, Option<String>) {
    let Some(source) = source else {
        return (Outcome::NotConfigured, None);
    };
    let Some(running) = job.running else {
        return (Outcome::DevBuild, None);
    };
    // The Mac: a swap a killed run left half done is put right first, under the lock (no other run is
    // mid-swap then), so the unlocked look below finds a stranded app (no app at the path reads as not
    // installed). Busy: skipped; the recover under the install lock below is the one the swap relies on.
    // `--check` changes nothing.
    #[cfg(target_os = "macos")]
    if source.platform == Platform::Macos
        && job.install
        && let Ok(_lock) = update::install_lock(job.paths)
    {
        super::mac_bundle::recover(job.dir);
    }
    let installed = match installed_version(source.platform, job.dir) {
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
                // Not worth 20 MB when this version is already given up on, or when the app cannot be replaced
                // here; both re-checked under the lock.
                Ok((m, Offer::Update { .. }))
                    if job.install
                        && !before.gave_up(m.version)
                        && replaceable(source.platform, job.dir) =>
                {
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
    // The Mac: put right what a dead run left, under the lock held through the swap and before anything locked
    // looks, whether or not the early recover ran: `mac_app::apply` never swaps beside a dead run's leftovers, so
    // at most one dead run's swap is ever left (`mac_bundle::recover`).
    #[cfg(target_os = "macos")]
    if source.platform == Platform::Macos && job.install {
        super::mac_bundle::recover(job.dir);
    }
    let (mut state, seen) = match State::read(job.paths) {
        Ok(read) => read,
        Err(why) => return (Outcome::Failed(why), None),
    };
    let installed = match installed_version(source.platform, job.dir) {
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
                    settle(
                        offer,
                        &m,
                        downloads.as_ref(),
                        source,
                        job,
                        &lock,
                        &mut state,
                    )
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
    source: &Source,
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
    if !replaceable(source.platform, job.dir) {
        return Outcome::ByHand { version: m.version };
    }
    if state.gave_up(m.version) {
        return Outcome::GaveUp { version: m.version };
    }
    let files = match downloads.map(|d| &d.files) {
        Some(Ok(files)) => files,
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
    let applied = install(source, m, files, job, lock);
    state.after_apply(m.version, &applied);
    match applied {
        Ok(desktop) => Outcome::Updated {
            version: m.version,
            desktop,
        },
        Err(why) => Outcome::Failed(why.to_string()),
    }
}

/// Install what was downloaded: Windows' two programs into the install folder (`update::apply`, the stamp the
/// signed `<version> <build>`), or the Mac app swapped in whole (`mac_app::apply`).
fn install(
    source: &Source,
    m: &Manifest,
    files: &Files,
    job: &Job<'_>,
    lock: &update::InstallLock,
) -> Result<DesktopStart, ApplyError> {
    match (source.platform, &files.engine) {
        (Platform::Windows, Some(engine)) => update::apply(
            lock,
            job.dir,
            Checked {
                path: engine,
                sha256: &m.engine.sha256,
            },
            Checked {
                path: &files.desktop,
                sha256: &m.desktop.sha256,
            },
            &format!("{} {}", m.version, m.build),
            job.paths,
            job.skip_start,
        )
        .map(|(_, started)| started),
        #[cfg(target_os = "macos")]
        (Platform::Macos, _) => super::mac_app::apply(
            lock,
            job.dir,
            &files.desktop,
            m,
            &source.app,
            job.paths,
            job.skip_start,
        ),
        _ => Err(ApplyError::Install(io::Error::other(
            "this computer has no install step for that update",
        ))),
    }
}

/// Can this run replace what is installed without more rights? Always on Windows (a per-user folder); on the
/// Mac only a Nomo Desktop (`mac_bundle::is_ours`) this account owns and may move (`mac_bundle::can_replace`).
#[cfg_attr(
    not(target_os = "macos"),
    expect(
        unused_variables,
        reason = "only the Mac app can sit where it cannot be replaced"
    )
)]
fn replaceable(platform: Platform, dir: &Path) -> bool {
    match platform {
        Platform::Windows => true,
        #[cfg(target_os = "macos")]
        Platform::Macos => super::mac_bundle::can_replace(dir) && super::mac_bundle::is_ours(dir),
        #[cfg(not(target_os = "macos"))]
        Platform::Macos => false,
    }
}

/// What is installed, by its version (`None`: not plain, or unreadable).
///
/// Windows: the install folder's stamp. No stamp: not installed, or a folder that needs repair (an install or
/// roll-back that did not finish), which is never installed over (as `update::decide`: an uninstall that
/// stopped half way is not undone either). macOS: the app bundle's `Info.plist`; no bundle, not installed.
///
/// # Errors
///
/// [`Outcome::NotInstalled`] or [`Outcome::NeedsRepair`].
fn installed_version(platform: Platform, dir: &Path) -> Result<Option<Version>, Outcome> {
    if platform == Platform::Macos {
        #[cfg(target_os = "macos")]
        if dir.is_dir() {
            return Ok(super::mac_app::bundle_version(dir));
        }
        return Err(Outcome::NotInstalled);
    }
    match install::installed_build(dir) {
        Some(stamp) => Ok(Version::parse(
            stamp.split_once(' ').map_or(stamp.as_str(), |(v, _)| v),
        )),
        None if dir.is_dir() => Err(Outcome::NeedsRepair),
        None => Err(Outcome::NotInstalled),
    }
}

/// [`Outcome::ByHand`]'s line.
fn by_hand_line(version: Version, have: &str) -> String {
    format!(
        "Nomo {version} is available (you have {have}), but Nomo Desktop is in a folder this account can't \
         change, so it was not updated (Nomo never asks for an administrator password). Download it from \
         {}.",
        super::mac_bundle::DOWNLOAD_PAGE
    )
}

/// The running build's version, raised to the installed one's when that is newer.
fn floor(running: Version, installed: Option<Version>) -> Version {
    installed.map_or(running, |i| i.max(running))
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

    /// [`Net::get`], following a redirect only to a URL `follow` accepts (the Mac app's zip).
    #[expect(
        clippy::too_many_arguments,
        reason = "Net::get's six plus the redirect rule; a struct for one call site would only rename them"
    )]
    fn get_following(
        &self,
        source: &Source,
        url: &str,
        follow: impl Fn(&reqwest::Url) -> bool + Sync,
        out: &mut impl io::Write,
        max: u64,
        total: Duration,
        stall: Duration,
    ) -> Result<u64, DownloadError> {
        if !source.allow_http && !url.starts_with("https://") {
            return Err(DownloadError::Setup);
        }
        self.runtime.block_on(
            self.client
                .download_following(url, follow, out, max, total, stall),
        )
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
        let decided = manifest::open(&body, source.keys, source.platform)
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
    /// The files, each exactly the signed one; or why not.
    files: Result<Files, String>,
}

/// What one run downloaded.
struct Files {
    /// Windows' engine; `None` on the Mac, whose engine is inside the app (its hash is checked there).
    engine: Option<PathBuf>,
    /// Windows' Nomo Desktop, or the Mac app's zip.
    desktop: PathBuf,
}

impl Downloads {
    /// Make this run's folder (and delete what killed runs left), then download and check what `m` names.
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
        let engine = (m.platform == Platform::Windows)
            .then(|| download_path(&dir, m.platform, FileKind::Engine));
        let desktop = download_path(&dir, m.platform, FileKind::Desktop);
        let files = engine
            .as_deref()
            .map_or(Ok(()), |path| {
                download_checked(net, source, m, FileKind::Engine, path)
            })
            .and_then(|()| download_checked(net, source, m, FileKind::Desktop, &desktop))
            .map(|()| Files { engine, desktop });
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

fn download_path(dir: &Path, platform: Platform, kind: FileKind) -> PathBuf {
    dir.join(format!("{}{DOWNLOAD_MARK}", platform.published_name(kind)))
}

/// Delete a run folder's downloads, then the folder (left when anything else is in it: nothing is deleted that
/// this module did not name).
fn remove_run_dir(dir: &Path) {
    for platform in [Platform::Windows, Platform::Macos] {
        for kind in [FileKind::Engine, FileKind::Desktop] {
            fsx::remove_if_present(&download_path(dir, platform, kind));
        }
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

/// Download one file to `path` (a new file, never through a link), at most its signed size, hashed while it
/// streams; anything but exactly the signed size and SHA-256 deletes it. The Mac app's zip alone follows a
/// redirect ([`Source::may_follow`], `RelayClient::download_following`): a redirect answers before any body
/// byte, so nothing is written for one.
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
    let name = m.platform.published_name(kind);
    let spec = m.file(kind);
    let follows = m.platform == Platform::Macos && kind == FileKind::Desktop;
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
        let url = source.file_url(m, kind);
        let got = if follows {
            let follow = |next: &reqwest::Url| source.may_follow(next);
            net.get_following(
                source,
                &url,
                follow,
                &mut sink,
                spec.size,
                FILE_WAIT,
                source.file_stall,
            )
        } else {
            net.get(
                source,
                &url,
                &mut sink,
                spec.size,
                FILE_WAIT,
                source.file_stall,
            )
        }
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

/// A file that hashes what is written to it (also `setup::macos_app`'s download).
pub(crate) struct Hashing {
    pub(crate) file: std::fs::File,
    pub(crate) hash: Sha256,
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

/// `update-state.json`. Every field optional on read; unknown ones are kept (see the module docs).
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
    /// `last_ok` again, as epoch milliseconds: what Nomo Desktop's schedule reads ([`last_ok_at`]), so the
    /// companion parses one integer instead of linking a date parser (NOM-371: `jiff` and this whole struct's
    /// parse cost it 150 KB). Written together with `last_ok`; `nomo status` reads the text.
    last_ok_ms: Option<i64>,
    /// When the last install succeeded (the version is `highest_version`), for `nomo status`.
    last_update: Option<String>,
    /// macOS: the newest version offered that this account cannot install ([`Outcome::ByHand`]); gone once a
    /// run finds the app up to date or updates it. Nomo Desktop's menu reads it ([`update_by_hand`]).
    by_hand: Option<String>,
    fails: u32,
    last_result: Option<String>,
    /// A newer engine's fields, written back as they were (dropped only if keeping them would push the file
    /// past [`STATE_LIMIT`], which no read would accept).
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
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

    fn finish(&mut self, at: Timestamp, outcome: &Outcome) {
        let now = at.to_string();
        if matches!(outcome, Outcome::Failed(_) | Outcome::GaveUp { .. }) {
            self.fails = self.fails.saturating_add(1);
        } else {
            self.fails = 0;
            self.last_ok = Some(now.clone());
            self.last_ok_ms = Some(at.as_millisecond());
        }
        match outcome {
            Outcome::Updated { .. } => {
                self.last_update = Some(now.clone());
                self.by_hand = None;
            }
            Outcome::UpToDate { .. } => self.by_hand = None,
            Outcome::ByHand { version } => self.by_hand = Some(version.to_string()),
            _ => {}
        }
        self.last_check = Some(now);
        self.last_result = Some(result_text(outcome));
    }

    fn write(&mut self, paths: &StatePaths) -> io::Result<()> {
        let mut text = serde_json::to_vec(self).map_err(io::Error::other)?;
        if text.len() > STATE_LIMIT {
            self.extra.clear();
            text = serde_json::to_vec(self).map_err(io::Error::other)?;
        }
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

/// `{event:"self-update",result,from,to?,stale?,desktop?,why?,state?,background?}`: one line per run, no ids.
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
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        background: bool,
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
            background: job.background,
        },
    );
}

/// `%LOCALAPPDATA%\Programs\Nomo Desktop`, the Mac's app bundle (`mac_app::installed_bundle`); none on Linux.
#[cfg_attr(
    not(any(windows, target_os = "macos")),
    expect(unused_variables, reason = "Linux has no Nomo Desktop install")
)]
fn install_dir(env: &impl EnvLookup) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        install::windows_install_dir(env)
    }
    #[cfg(target_os = "macos")]
    {
        super::mac_app::installed_bundle(env)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// When a check last ended well (`last_ok_ms`): the anchor of Nomo Desktop's next daily check, so a `nomo update`
/// run by hand moves it too. `None` when there is none, the file cannot be read, or it was written before
/// `last_ok_ms` existed (a 2.5.8 test build's): the schedule then plans as if no check had ended well yet, a
/// first check soon after the start and daily from its own checks, which is what it does on a fresh install.
///
/// Nomo Desktop calls this, so it reads the one field and nothing else: no [`State::read`] (its version and
/// date checks) and no date parser (NOM-371).
pub fn last_ok_at(paths: &StatePaths) -> Option<SystemTime> {
    #[derive(Deserialize)]
    struct Anchor {
        last_ok_ms: Option<i64>,
    }
    let text = fsx::read_limited(&paths.root().join(STATE_FILE), STATE_LIMIT).ok()?;
    let ms = serde_json::from_str::<Anchor>(&text).ok()?.last_ok_ms?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(u64::try_from(ms).ok()?))
}

/// macOS, Nomo Desktop's menu: a newer version this account cannot install ([`Outcome::ByHand`]), when it is
/// still newer than the running build (a person who downloaded it by hand runs it now). One field, as
/// [`last_ok_at`].
pub fn update_by_hand(paths: &StatePaths) -> Option<Version> {
    #[derive(Deserialize)]
    struct ByHand<'a> {
        by_hand: Option<&'a str>,
    }
    let text = fsx::read_limited(&paths.root().join(STATE_FILE), STATE_LIMIT).ok()?;
    let offered = Version::parse(serde_json::from_str::<ByHand<'_>>(&text).ok()?.by_hand?)?;
    Version::running()
        .is_none_or(|running| offered > running)
        .then_some(offered)
}

/// `nomo update --off` / `--on`: the `no-auto-update` flag. The line to print.
///
/// # Errors
///
/// `--off` when the flag cannot be written: nothing is claimed then.
fn switch(paths: &StatePaths, on: bool, env: &impl EnvLookup) -> io::Result<String> {
    let flag = paths.no_auto_update();
    if !on {
        fsx::atomic_write(&flag, b"", Some(fsx::MODE_OWNER_ONLY))?;
        return Ok("Automatic updates are off: Nomo Desktop will not check for updates. `nomo update` still \
                   checks when you run it; `nomo update --on` turns them back on."
            .to_owned());
    }
    fsx::remove_if_present(&flag);
    let mut line = "Automatic updates are on: Nomo Desktop checks about once a day.".to_owned();
    if auto_update_off(paths, env) == Some(Off::Env) {
        let _ = write!(
            line,
            " But {OFF_VAR} is set here: Nomo Desktop reads it when it starts, so while it is set for your \
             account they stay off, and removing it takes effect from the next sign-in."
        );
    }
    Ok(line)
}

/// `nomo status`'s Updates row where Nomo Desktop is installed (Windows): what was last verified and
/// installed, then the problem, if any. `None` elsewhere.
pub fn status(paths: &StatePaths, env: &impl EnvLookup) -> Option<(String, Option<String>)> {
    let installed = installed_version(Platform::THIS, &install_dir(env)?);
    if installed == Err(Outcome::NotInstalled) {
        return None;
    }
    let state = State::read(paths).map(|(state, _)| state);
    Some(describe(
        state.as_ref().map_err(String::as_str),
        installed.is_err(),
        auto_update_off(paths, env),
        Source::from_env(env).is_some(),
    ))
}

/// [`status`]'s two parts: one line of facts, and one of problems. Dates are UTC days.
fn describe(
    state: Result<&State, &str>,
    needs_repair: bool,
    off: Option<Off>,
    configured: bool,
) -> (String, Option<String>) {
    fn day(at: Option<&str>) -> Option<&str> {
        at.and_then(|t| t.get(..10))
    }
    let fresh = State::default();
    let s = state.unwrap_or(&fresh);
    let mut facts = if !configured {
        "automatic updates are not set up in this build yet (`npx nomo-ai` updates Nomo)".to_owned()
    } else if let Some(verified) = day(s.last_ok.as_deref()).filter(|_| s.highest_issued.is_some())
    {
        // `last_ok` with a verified file on record: only a run that verified one ends well then.
        format!("update info verified {verified}")
    } else {
        "no update info verified yet".to_owned()
    };
    if let (Some(version), Some(on)) = (&s.highest_version, day(s.last_update.as_deref())) {
        let _ = write!(facts, " · updated to {version} on {on}");
    }
    let mut problems = Vec::new();
    match off {
        Some(Off::Flag) => problems
            .push("automatic updates are off (`nomo update --on` turns them back on)".to_owned()),
        Some(Off::Env) => problems.push(format!(
            "automatic updates are off ({OFF_VAR} is set; a change to it takes effect from the next sign-in)"
        )),
        None => {}
    }
    if needs_repair {
        problems.push("the install folder needs repair: run `npx nomo-ai`".to_owned());
    }
    if let Err(why) = state {
        problems.push(why.to_owned());
    }
    let by_hand = s
        .by_hand
        .as_deref()
        .and_then(Version::parse)
        .filter(|v| Version::running().is_none_or(|running| *v > running));
    if let Some(version) = by_hand {
        problems.push(format!(
            "Nomo {version} is out, but this account can't replace Nomo Desktop where it is: download it from \
             {}",
            super::mac_bundle::DOWNLOAD_PAGE
        ));
    }
    if let Some(bad) = &s.bad_version {
        problems.push(format!(
            "{bad} did not start after installing, so it is skipped"
        ));
    }
    match &s.tried_version {
        Some(version) if s.tries >= MAX_ATTEMPTS => problems.push(format!(
            "gave up on {version} after {MAX_ATTEMPTS} tries (a newer version will be tried)"
        )),
        _ if s.fails > 0 => problems.push(format!(
            "the last {} failed (`nomo update --check` shows why)",
            if s.fails == 1 {
                "check".to_owned()
            } else {
                format!("{} checks", s.fails)
            }
        )),
        _ => {}
    }
    (facts, (!problems.is_empty()).then(|| problems.join("; ")))
}

/// `nomo update [--check|--off|--on|--background]`.
pub fn main(args: &[String]) -> i32 {
    use crate::base::paths::process_env;
    let paths = StatePaths::from_env(&process_env);
    let (install, background) = match args {
        [] => (true, false),
        [only] if only == "--check" => (false, false),
        [only] if only == BACKGROUND => (true, true),
        [flag, envelope] if flag == "--verify-file" => return verify_file_command(envelope),
        [only] if only == "--off" || only == "--on" => {
            return match switch(&paths, only == "--on", &process_env) {
                Ok(line) => {
                    crate::commands::print(&line);
                    0
                }
                Err(e) => {
                    crate::commands::print(&format!("Could not turn automatic updates off: {e}"));
                    1
                }
            };
        }
        [only] if only == "-h" || only == "--help" => {
            crate::commands::print(USAGE);
            return 0;
        }
        _ => {
            crate::commands::print(USAGE);
            return 2;
        }
    };
    // `--background`: Nomo Desktop reads only the exit code (and the trace line).
    let print = |line: &str| {
        if !background {
            crate::commands::print(line);
        }
    };
    let running = Version::running();
    let Some(dir) = install_dir(&process_env) else {
        print(&Outcome::NotInstalled.line(running));
        return 0;
    };
    let job = Job {
        dir: &dir,
        paths: &paths,
        running,
        install,
        skip_start: crate::base::seams::Seams::from_env(&process_env).skip_helper,
        elevated: install::starts_elevated(&process_env),
        background,
        now: Timestamp::now(),
    };
    let off = auto_update_off(&paths, &process_env);
    let ran = if background && off.is_some() {
        let outcome = Outcome::Off;
        trace(&job, None, &outcome, None);
        Ran {
            outcome,
            state_error: None,
        }
    } else {
        run(Source::from_env(&process_env).as_ref(), &job)
    };
    print(&ran.outcome.line(running));
    if let Some(e) = &ran.state_error {
        print(&format!("Note: {e}; the next check may repeat this one."));
    }
    match off {
        Some(Off::Flag) => print(
            "Automatic updates are off; this check ran because you asked (`nomo update --on` turns them back on).",
        ),
        Some(Off::Env) => print(&format!(
            "Automatic updates are off ({OFF_VAR} is set; a change to it takes effect from the next sign-in); \
             this check ran because you asked."
        )),
        None => {}
    }
    ran.outcome.exit_code()
}

/// `nomo update --verify-file <envelope>`: tools/sign-update.sh's self-check (NOM-368 H2, step 6). A file the
/// owner just signed is opened by the engine's own [`manifest::open`], the parser installed copies run (not
/// only the Swift tool's `verify`), and what it says is printed for the script to compare with what it meant
/// to sign. Exit 0 verified, 1 refused, 2 a release build.
///
/// A developer's build only: it also trusts the test key (the script's own test signs with it, and prints
/// which key signed, so the script can insist on `main`). The `DEV_BUILD` constant decides, as in
/// [`Source::from_env`], so a release binary holds neither this code nor the test key (L8).
fn verify_file_command(envelope: &str) -> i32 {
    let print = crate::commands::print;
    if !crate::hook::shim_upkeep::DEV_BUILD {
        print(VERIFY_FILE_REFUSED);
        return 2;
    }
    match verify_file(Path::new(envelope)) {
        Ok(text) => {
            print(&text);
            0
        }
        Err(why) => {
            print(&format!("refused: {why}"));
            1
        }
    }
}

/// Open `path` with the owner's keys and the test key, and say what it holds, one `<field> <value>` line each.
///
/// # Errors
///
/// Why it does not verify (unreadable, or a [`manifest::Refusal`]).
fn verify_file(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_ENVELOPE + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let keys = [manifest::release_keys(), &[manifest::DEV_TEST_KEY]].concat();
    // Either platform's file (the product decides which): the script signs both.
    let m = match manifest::open(&bytes, &keys, Platform::Windows) {
        Err(manifest::Refusal::BadField("product")) => {
            manifest::open(&bytes, &keys, Platform::Macos)
        }
        opened => opened,
    }
    .map_err(|r| r.to_string())?;
    let host = match m.files_host {
        manifest::FilesHost::GitHub => "github",
        manifest::FilesHost::NomoGg => "nomo.gg",
    };
    let file = |kind: FileKind| {
        let spec = m.file(kind);
        format!("{} {} {}", spec.sha256, spec.size, m.file_url(kind))
    };
    Ok(format!(
        "ok: signed by {}\nversion {}\nbuild {}\nissued {}\nexpires {}\nfiles_host {host}\nengine {}\ndesktop {}",
        m.signed_by,
        m.version,
        m.build,
        m.issued,
        m.expires,
        file(FileKind::Engine),
        file(FileKind::Desktop)
    ))
}

#[cfg(test)]
mod tests;
