//! `nomo setup` on macOS (NOM-341 slice 7): `npx nomo-ai` installs Nomo Desktop.app, the same signed and
//! notarised app the .dmg carries, so npx users get the one start-at-login path (`SMAppService` inside the
//! app, which registers its own login item at its first start while paired). `uninstall` takes it out again.
//!
//! THE ORDER IS THE SECURITY:
//! 1. The SHA-256 is the release's committed `plugin/bin/nomo-desktop-macos.sha256`, which ships in the npm
//!    package; the npx bootstrap reads it and passes the zip's line on ([`HASH_VAR`]). An empty value (that
//!    release committed no sums: its app was not attested) refuses the app before any download. No variable at
//!    all (an older bootstrap, a developer running the engine by hand, Nomo Desktop's own `--agents-only` runs)
//!    leaves the app out: only `npx nomo-ai` installs it.
//! 2. The zip comes from the GitHub release of THIS engine's version (`v<version>`, never "latest"), into a
//!    new owner-only folder beside the install location (same volume, so the last step is a rename), hashed
//!    while it streams. A hash that is not the release's deletes it before anything unpacks it.
//! 3. `/usr/bin/ditto -x -k` unpacks it, and exactly `Nomo Desktop.app` must come out. `/usr/bin/codesign
//!    --verify --deep --strict` checks it against a requirement naming Apple's Developer ID chain, the team
//!    [`TEAM_ID`] and the identifier `gg.nomo.desktop`; `/usr/sbin/spctl --assess --type execute` then asks
//!    Gatekeeper (notarised). spctl only reads: assessing needs no root and never prompts (`man spctl`: only
//!    the rule changes need root).
//! 4. Only then does an older copy go: one rename swap (`setup::exchange`), so the location always holds a
//!    whole app, and the old one is deleted with the temp folder.
//! 5. Started through Launch Services (`/usr/bin/open -n -g`), not as a child of this terminal: launched by
//!    hand, macOS would hold the terminal responsible for the app (its privacy prompts, its login item), and an
//!    app launched outside Launch Services may not be registered with it. `-n` starts the new copy even while an
//!    older one runs, which then hands over (`desktop::claim_companion`: an older build is asked to quit).
//!
//! WHERE: `~/Applications/Nomo Desktop.app`, unless `/Applications/Nomo Desktop.app` is already there (a .dmg
//! install): replaced there when this user may, else left as it is. Never a second copy, never sudo.
//!
//! WHAT IS ALREADY THERE is trusted only as far as it proves: a symbolic link is never followed, replaced or
//! removed; a bundle whose `CFBundleIdentifier` is not Nomo Desktop's is another app and is never replaced,
//! removed or started; what a copy says about itself (this build, a newer version) counts only when it passes the
//! signature requirement; and nothing is started (`open`) that does not pass it. The identifier alone (unsigned)
//! decides only what `uninstall` and a replace may delete, so a developer's own build still goes.
//!
//! Compiled on every system so the flow and its tests build everywhere; only macOS runs it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::ctx::Ctx;
use crate::base::fsx;
use crate::base::paths::EnvLookup;
use crate::desktop::ids;

/// The release asset (`tools/sign-macos.sh`: `ditto -c -k --keepParent "Nomo Desktop.app"`).
pub const ZIP: &str = "nomo-desktop-macos.zip";
/// The sums file the release commits beside the engines, and the npm package carries.
pub const SUMS: &str = "nomo-desktop-macos.sha256";
/// What the npx bootstrap passes: the zip's SHA-256 from [`SUMS`], or empty when its package has none.
pub const HASH_VAR: &str = "NOMO_AI_APP_SHA256";
/// Nomo's Apple Developer team: the only signer whose Nomo Desktop is installed.
pub const TEAM_ID: &str = "H79Y35YW74";
/// Where releases keep their assets: `<this>/v<version>/<asset>`.
const RELEASES: &str = "https://github.com/KarrixLee/nomo/releases/download";
/// The download page, for an install this run leaves alone.
pub const DOWNLOAD_PAGE: &str = "https://nomo.gg/download/mac";

/// The zip is ~11 MB; anything near this is not one of ours.
const MAX_ZIP: u64 = 64 * 1024 * 1024;
/// The whole download, and the longest wait for the answer or between two chunks.
const DOWNLOAD_WAIT: Duration = Duration::from_secs(600);
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);

/// Test seams, dev and test builds only (as `NOMO_TEST_INSTALL_DIRS`): the release host (a local stand-in
/// server, plain http), the system Applications folder (so a case never reads the real one), and an ad-hoc
/// signed stand-in app (no Developer ID in a test): the requirement drops the chain and the team, and spctl is
/// not asked. A release build reads none of them.
const RELEASES_SEAM: &str = "NOMO_TEST_APP_RELEASES";
const SYSTEM_APPS_SEAM: &str = "NOMO_TEST_SYSTEM_APPS";
const ADHOC_SEAM: &str = "NOMO_TEST_APP_ADHOC";
/// A smaller download cap, so a case can send a body over it.
const MAX_ZIP_SEAM: &str = "NOMO_TEST_APP_MAX_ZIP";

/// The code-signing requirement a downloaded Nomo Desktop must meet: Apple's Developer ID Application chain,
/// Nomo's team, the app's identifier.
pub fn requirement() -> String {
    format!(
        "anchor apple generic and identifier \"{}\" and certificate leaf[subject.OU] = \"{TEAM_ID}\" and \
         certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] \
         exists",
        ids::BUNDLE_ID
    )
}

/// The release asset `name` of `version`: pinned to that tag, never "latest".
pub fn asset_url(base: &str, version: &str, name: &str) -> String {
    format!("{}/v{version}/{name}", base.trim_end_matches('/'))
}

/// What the npx bootstrap said about the zip's SHA-256 ([`HASH_VAR`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    /// No variable: not run through a bootstrap that installs the app.
    NotAsked,
    /// Empty: the package carries no sums (that release shipped no attested app).
    Missing,
    /// Not one SHA-256: refused, never read as "unchecked".
    Bad,
    Sha256(String),
}

pub fn checksum(value: Option<&str>) -> Checksum {
    match value.map(str::trim) {
        None => Checksum::NotAsked,
        Some("") => Checksum::Missing,
        Some(v) if v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => {
            Checksum::Sha256(v.to_ascii_lowercase())
        }
        Some(_) => Checksum::Bad,
    }
}

/// Where this run looks and installs, and how it checks. Read once from the environment.
#[derive(Debug, Clone)]
pub struct Source {
    releases: String,
    /// `/Applications/Nomo Desktop.app` (or the seam's).
    pub system_app: PathBuf,
    /// `~/Applications/Nomo Desktop.app`.
    pub user_app: PathBuf,
    /// A local stand-in release host (the seam): plain http to it, redirects only within it.
    stand_in: bool,
    adhoc: bool,
    max_zip: u64,
}

impl Source {
    pub fn from_env(env: &impl EnvLookup, home: &str) -> Self {
        Self::read(env, home, crate::hook::shim_upkeep::DEV_BUILD || cfg!(test))
    }

    fn read(env: &impl EnvLookup, home: &str, seams: bool) -> Self {
        let seam = |name: &str| env(name).filter(|v| seams && !v.is_empty());
        let releases = seam(RELEASES_SEAM);
        let system =
            seam(SYSTEM_APPS_SEAM).map_or_else(|| PathBuf::from("/Applications"), PathBuf::from);
        Source {
            stand_in: releases.is_some(),
            releases: releases.unwrap_or_else(|| RELEASES.to_owned()),
            system_app: system.join(ids::MACOS_APP_BUNDLE),
            user_app: Path::new(home)
                .join("Applications")
                .join(ids::MACOS_APP_BUNDLE),
            adhoc: seam(ADHOC_SEAM).as_deref() == Some("1"),
            max_zip: seam(MAX_ZIP_SEAM)
                .and_then(|v| v.parse().ok())
                .unwrap_or(MAX_ZIP),
        }
    }

    /// The zip of `version`.
    pub fn zip_url(&self, version: &str) -> String {
        asset_url(&self.releases, version, ZIP)
    }

    /// May the download go to `url` (the first request, or a redirect)? HTTPS to GitHub and its asset storage
    /// only; a stand-in host only to itself.
    fn may_fetch(&self, url: &reqwest::Url) -> bool {
        if self.stand_in {
            return reqwest::Url::parse(&self.releases)
                .is_ok_and(|base| base.origin() == url.origin());
        }
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h == "github.com" || h.ends_with(".githubusercontent.com"))
    }

    fn requirement(&self) -> String {
        if self.adhoc {
            format!("identifier \"{}\"", ids::BUNDLE_ID)
        } else {
            requirement()
        }
    }
}

/// What is at the install location now.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "five separate facts about one bundle, each read on its own by `decide` and `left`; no state machine"
)]
pub struct Found {
    pub app: PathBuf,
    pub exists: bool,
    /// A symbolic link (to this): never followed, replaced or removed. Every field below is false or `None`.
    pub link: Option<PathBuf>,
    /// Its `CFBundleIdentifier` is Nomo Desktop's. Unsigned: it only keeps another app safe from us.
    pub ours: bool,
    /// This user may replace it (rename it away and another in: the folder and the bundle are writable).
    pub writable: bool,
    /// It passes the signature requirement ([`Source::requirement`]); not asked by `uninstall`.
    pub signed: bool,
    /// Its `Contents/MacOS/nomo` is byte for byte the engine running this (the release puts the very
    /// `nomo-darwin` inside the app), so it is this release's app. Not asked by `uninstall`.
    pub this_build: bool,
    /// Its `CFBundleShortVersionString`.
    pub version: Option<String>,
}

impl Found {
    /// Why `uninstall` leaves it: a link, another app, or only an administrator may remove it.
    fn left(&self) -> Option<Kept> {
        if let Some(target) = &self.link {
            Some(Kept::Link(target.clone()))
        } else if !self.ours {
            Some(Kept::NotOurs)
        } else if !self.writable {
            Some(Kept::Locked)
        } else {
            None
        }
    }
}

/// Why an installed copy is left as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    ThisBuild,
    Newer(String),
    /// In `/Applications`, and only an administrator may replace it.
    Locked,
    /// Another app named Nomo Desktop (its identifier is not ours).
    NotOurs,
    /// The location is a symbolic link (to this).
    Link(PathBuf),
}

/// What to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Download, check and put it at `app` (`replace`: over the copy there).
    Install {
        app: PathBuf,
        replace: bool,
    },
    Keep {
        app: PathBuf,
        why: Kept,
    },
}

/// The location: the system Applications folder's copy when there is one, else the user's own folder.
pub fn location(src: &Source) -> PathBuf {
    if std::fs::symlink_metadata(&src.system_app).is_ok() {
        src.system_app.clone()
    } else {
        src.user_app.clone()
    }
}

/// THE DECISION. Nothing there: install. A link or another app: left alone. Nomo's signed copy of this release:
/// keep it; of a newer version: never taken back down (unsigned, neither claim counts). One this user cannot
/// replace: left (never sudo, never a second copy). Any other copy of Nomo Desktop is replaced.
pub fn decide(found: &Found, mine: &str) -> Plan {
    let keep = |why| Plan::Keep {
        app: found.app.clone(),
        why,
    };
    if !found.exists {
        return Plan::Install {
            app: found.app.clone(),
            replace: false,
        };
    }
    if let Some(target) = &found.link {
        return keep(Kept::Link(target.clone()));
    }
    if !found.ours {
        return keep(Kept::NotOurs);
    }
    if found.signed && found.this_build {
        return keep(Kept::ThisBuild);
    }
    if found.signed
        && let Some(v) = &found.version
        && crate::base::version::version_outranks(v, Some(mine))
    {
        return keep(Kept::Newer(v.clone()));
    }
    if !found.writable {
        return keep(Kept::Locked);
    }
    Plan::Install {
        app: found.app.clone(),
        replace: true,
    }
}

/// Look at `app`; `check`: also its signature and whether it is this build (an install asks, `uninstall` not).
pub fn look(app: &Path, check: Option<&Source>) -> Found {
    let meta = std::fs::symlink_metadata(app);
    let exists = meta.is_ok();
    let link = meta.as_ref().is_ok_and(fsx::is_link).then(|| {
        std::fs::read_link(app).unwrap_or_else(|_| PathBuf::from("a target it does not show"))
    });
    let real = exists && link.is_none();
    let ours = real
        && crate::base::version::bundle_string(app, "CFBundleIdentifier").as_deref()
            == Some(ids::BUNDLE_ID);
    let signed = ours && check.is_some_and(|src| signature(src, app, false).is_ok());
    Found {
        app: app.to_owned(),
        exists,
        link,
        ours,
        writable: real && writable(app) && app.parent().is_some_and(writable),
        signed,
        this_build: signed && same_engine(app),
        version: real
            .then(|| crate::base::version::bundle_version(app))
            .flatten(),
    }
}

/// May this user write `path` (`access(W_OK)`)?
fn writable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::WRITE_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

/// Is `<app>/Contents/MacOS/nomo` the running engine, byte for byte? Sizes first, so another build costs one
/// `stat`; then both in 64 KiB pieces, never two whole ~15 MB files in memory.
fn same_engine(app: &Path) -> bool {
    use std::io::Read as _;
    const PIECE: usize = 64 * 1024;
    let inner = app.join("Contents").join("MacOS").join(ids::ENGINE_BINARY);
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    let open = |p: &Path| {
        let file = std::fs::File::open(p).ok()?;
        let size = file.metadata().ok()?.len();
        Some((file, size))
    };
    let (Some((mut theirs, size)), Some((mut mine, my_size))) = (open(&inner), open(&me)) else {
        return false;
    };
    if size != my_size {
        return false;
    }
    let (mut their_piece, mut my_piece) = (vec![0_u8; PIECE], vec![0_u8; PIECE]);
    let mut left = size;
    while left > 0 {
        let len = usize::try_from(left).map_or(PIECE, |l| l.min(PIECE));
        let (Some(their_piece), Some(my_piece)) =
            (their_piece.get_mut(..len), my_piece.get_mut(..len))
        else {
            return false;
        };
        if theirs.read_exact(their_piece).is_err()
            || mine.read_exact(my_piece).is_err()
            || their_piece != my_piece
        {
            return false;
        }
        left = left.saturating_sub(u64::try_from(len).unwrap_or(u64::MAX));
    }
    true
}

/// The temp folder name prefix beside the location: `.<app>.<pid>.tmp` (hidden in Finder), the
/// `<name>.<pid>.<what>` pattern of every leftover ([`super::leftovers`]).
fn temp_base(app: &Path) -> PathBuf {
    app.with_file_name(format!(".{}", ids::MACOS_APP_BUNDLE))
}

/// Delete what killed runs left beside `app`: their temp folders, and a `.swap` the two-rename swap parked.
fn clear_leftovers(app: &Path) {
    for base in [temp_base(app), app.to_owned()] {
        for (_, left) in super::leftovers(&base.to_string_lossy()) {
            // A folder that cannot go now goes at the next run.
            let _ = super::remove_tree(&left);
        }
    }
}

/// This run's temp folder: removed however the install ends.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = super::remove_tree(&self.0.to_string_lossy());
    }
}

/// Download the zip of `version` to `to` (a new file, never through a link), hashed while it streams; anything
/// but the release's SHA-256 deletes it.
fn download(src: &Source, version: &str, to: &Path, want: &str) -> Result<(), String> {
    use sha2::Digest as _;
    let url = src.zip_url(version);
    let checked = (|| {
        let first = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
        if !src.may_fetch(&first) {
            return Err(format!("{url} is not a release host"));
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        fsx::refuse_links(
            fsx::new_file_mode(&mut options, fsx::MODE_OWNER_ONLY).map_err(|e| e.to_string())?,
        );
        let mut sink = crate::desktop::self_update::Hashing {
            file: options.open(to).map_err(|e| e.to_string())?,
            hash: sha2::Sha256::new(),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("no runtime: {e}"))?;
        let client = crate::wire::relay::RelayClient::new().map_err(|e| e.to_string())?;
        runtime
            .block_on(client.download_following(
                &url,
                |next| src.may_fetch(next),
                &mut sink,
                src.max_zip,
                DOWNLOAD_WAIT,
                DOWNLOAD_STALL,
            ))
            .map_err(|e| format!("could not download {url}: {e}"))?;
        sink.file.sync_all().map_err(|e| e.to_string())?;
        let got = crate::crypto::hex(&sink.hash.finalize());
        if got != want {
            return Err(format!(
                "the downloaded {ZIP} does not match the release's SHA-256 (expected {want}, got {got}), so it \
                 was deleted unopened"
            ));
        }
        Ok(())
    })();
    checked.inspect_err(|_| {
        fsx::remove_if_present(to);
    })
}

/// Run a fixed system program (an absolute path: RUST-STYLE 6) and wait; its error output on failure.
fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.trim();
    Err(format!(
        "{program} {}{}",
        super::ctx::exit_text(out.status),
        if said.is_empty() {
            String::new()
        } else {
            format!(": {}", said.lines().take(4).collect::<Vec<_>>().join(" / "))
        }
    ))
}

/// Unpack `zip` into `dir` (new) and return the app in it: exactly `Nomo Desktop.app`, nothing beside it.
fn unpack(zip: &Path, dir: &Path) -> Result<PathBuf, String> {
    run(
        "/usr/bin/ditto",
        &[
            "-x".as_ref(),
            "-k".as_ref(),
            zip.as_os_str(),
            dir.as_os_str(),
        ],
    )?;
    let names = super::dir_names(&dir.to_string_lossy());
    if names != [ids::MACOS_APP_BUNDLE] {
        return Err(format!(
            "{ZIP} holds {names:?}, not just {}",
            ids::MACOS_APP_BUNDLE
        ));
    }
    let app = dir.join(ids::MACOS_APP_BUNDLE);
    if std::fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir() && !fsx::is_link(&m)) {
        Ok(app)
    } else {
        Err(format!("{ZIP}'s {} is not a folder", ids::MACOS_APP_BUNDLE))
    }
}

/// `codesign --verify --strict` of `app` against [`Source::requirement`]; `deep`: every nested program too.
fn signature(src: &Source, app: &Path, deep: bool) -> Result<(), String> {
    let requirement = format!("={}", src.requirement());
    let mut args: Vec<&std::ffi::OsStr> = vec!["--verify".as_ref(), "--strict".as_ref()];
    if deep {
        args.push("--deep".as_ref());
    }
    args.extend::<[&std::ffi::OsStr; 3]>(["-R".as_ref(), requirement.as_ref(), app.as_os_str()]);
    run("/usr/bin/codesign", &args)
        .map_err(|e| format!("its signature is not Nomo's (Developer ID, team {TEAM_ID}): {e}"))
}

/// The signature checks (see the module comment): every file sealed, signed by Nomo's team as Nomo Desktop,
/// accepted by Gatekeeper.
fn verify(src: &Source, app: &Path) -> Result<(), String> {
    signature(src, app, true)?;
    if src.adhoc {
        return Ok(());
    }
    run(
        "/usr/sbin/spctl",
        &[
            "--assess".as_ref(),
            "--type".as_ref(),
            "execute".as_ref(),
            app.as_os_str(),
        ],
    )
    .map_err(|e| format!("Gatekeeper does not accept it: {e}"))
}

/// Download, unpack and check the app for `app` in a new temp folder beside it (same volume); the temp folder
/// (dropped: deleted) and the checked app in it.
///
/// # Errors
///
/// What failed, in a line for the user. Nothing at `app` has changed then.
fn fetch(src: &Source, version: &str, app: &Path, want: &str) -> Result<(Temp, PathBuf), String> {
    let dir = app
        .parent()
        .ok_or_else(|| format!("{} has no folder", app.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    clear_leftovers(app);
    let mut tmp = temp_base(app).into_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = Temp(PathBuf::from(tmp));
    fsx::create_dir_mode(&tmp.0, 0o700)
        .map_err(|e| format!("could not create {}: {e}", tmp.0.display()))?;
    let zip = tmp.0.join(ZIP);
    download(src, version, &zip, want)?;
    let new = unpack(&zip, &tmp.0.join("app"))?;
    verify(src, &new)?;
    Ok((tmp, new))
}

/// Put the checked app `new` at `app`: renamed in, or (`replace`) swapped with the copy there in one step, the
/// old copy landing where the new one was (inside the temp folder, deleted with it).
///
/// # Errors
///
/// What failed, in a line for the user.
fn swap_in(new: &Path, app: &Path, replace: bool) -> Result<(), String> {
    if !replace {
        return std::fs::rename(new, app)
            .map_err(|e| format!("could not move it to {}: {e}", app.display()));
    }
    let swapped = super::exchange(&new.to_string_lossy(), &app.to_string_lossy()).map_err(|e| {
        format!(
            "could not replace {}: {}",
            app.display(),
            io::Error::from(e)
        )
    })?;
    if let super::Swapped::OldAt(parked) = swapped {
        let _ = super::remove_tree(&parked);
    }
    Ok(())
}

/// How [`Ctx::install_mac_app`] went: the `--json` action, and the reason when it is a skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    Installed,
    Updated,
    AlreadyInstalled,
    Skipped(&'static str),
    WouldInstall,
}

impl Done {
    pub const fn action(self) -> &'static str {
        match self {
            Done::Installed => "installed",
            Done::Updated => "updated",
            Done::AlreadyInstalled => "already-installed",
            Done::Skipped(_) => "skipped",
            Done::WouldInstall => "would-install",
        }
    }
}

/// Why the app was not installed although asked: the package carries no sums.
pub const NO_SUMS: &str = "this nomo-ai package carries no checksum for Nomo Desktop";

impl Ctx {
    /// Nomo Desktop.app for this release, at its location, then started. `want`: the zip's SHA-256.
    ///
    /// # Errors
    ///
    /// What failed, in a line for the user.
    pub fn install_mac_app(&self, want: &Checksum) -> Result<Done, String> {
        let want = match want {
            Checksum::NotAsked => return Ok(Done::Skipped("not run through npx nomo-ai")),
            Checksum::Missing => {
                self.say(&format!(
                    "  not installed: {NO_SUMS} ({SUMS}), so nothing was downloaded.\n  Download it from {DOWNLOAD_PAGE}"
                ));
                return Ok(Done::Skipped(NO_SUMS));
            }
            Checksum::Bad => {
                return Err(format!(
                    "{HASH_VAR} is not a SHA-256, so Nomo Desktop cannot be checked. Run `{}` again.",
                    self.runner
                ));
            }
            Checksum::Sha256(h) => h.as_str(),
        };
        let src = Source::from_env(&crate::base::paths::process_env, &self.home);
        // One changer of the location at a time, from the look to the swap: two `npx nomo-ai` at once, or one
        // and Nomo Desktop's own update (`desktop::update::install_lock`: the same `setup.lock`). None in a dry run.
        let lock = self
            .setup_lock(super::checkout::LOCK_WAIT)
            .map_err(|f| format!("{} {}", f.error, f.hint))?;
        let found = look(&location(&src), Some(&src));
        let done = match decide(&found, self.version) {
            Plan::Keep { app, why } => {
                self.say(&format!("  {}", kept_line(&app, &why)));
                match why {
                    Kept::ThisBuild => Done::AlreadyInstalled,
                    Kept::Newer(_) => Done::Skipped("a newer Nomo Desktop is installed"),
                    Kept::Locked => Done::Skipped(
                        "only an administrator can replace the installed Nomo Desktop",
                    ),
                    // Not Nomo's: never started either.
                    Kept::NotOurs => {
                        return Ok(Done::Skipped("a different app is named Nomo Desktop"));
                    }
                    Kept::Link(_) => {
                        return Ok(Done::Skipped("the Nomo Desktop location is a link"));
                    }
                }
            }
            Plan::Install { app, replace } => {
                let url = src.zip_url(self.version);
                if self.dry {
                    self.say(&format!("  {} download {url}", self.dim("would")));
                    self.say(&format!(
                        "  {} check it and install {}",
                        self.dim("would"),
                        app.display()
                    ));
                    self.say(&format!("  {} start Nomo Desktop", self.dim("would")));
                    return Ok(Done::WouldInstall);
                }
                self.say(&format!("  {} download {url}", self.dim("$")));
                self.say(&format!(
                    "  {} check its SHA-256 and its signature (Developer ID, team {TEAM_ID})",
                    self.dim("$")
                ));
                let (tmp, new) = fetch(&src, self.version, &app, want)?;
                {
                    // Never cut in half by a Ctrl-C (the two-rename fallback is two steps).
                    let _swap = self.sigint.defer();
                    swap_in(&new, &app, replace)?;
                }
                drop(tmp);
                self.say(&format!(
                    "  {} {} {}",
                    self.dim("$"),
                    if replace { "replaced" } else { "installed" },
                    app.display()
                ));
                if replace {
                    Done::Updated
                } else {
                    Done::Installed
                }
            }
        };
        // Free before the start: the app's own first run takes it too.
        drop(lock);
        self.start_mac_app(&src, &found.app)?;
        Ok(done)
    }

    /// Start `app` through Launch Services unless this release's Nomo Desktop already runs; a test run starts
    /// nothing (`NOMO_SKIP_WATCHDOG=1`, as on Windows). Never a copy that is not signed as Nomo Desktop.
    fn start_mac_app(&self, src: &Source, app: &Path) -> Result<(), String> {
        if self.dry {
            return Ok(());
        }
        if signature(src, app, false).is_err() {
            self.say(&format!(
                "  {}: not Nomo's signature; left alone and not started",
                app.display()
            ));
            return Ok(());
        }
        let seams = crate::base::seams::Seams::from_env(&crate::base::paths::process_env);
        if seams.skip_helper {
            self.say(&self.dim("  not starting Nomo Desktop (NOMO_SKIP_WATCHDOG=1)"));
            return Ok(());
        }
        let paths = crate::base::paths::StatePaths::at(self.cc_dir());
        if let Some(Some(running)) = crate::desktop::running(&paths)
            && crate::helper::ownership::keeps_slot(&running, false)
        {
            self.say("  Nomo Desktop is running (in the menu bar).");
            return Ok(());
        }
        run(
            "/usr/bin/open",
            &["-n".as_ref(), "-g".as_ref(), app.as_os_str()],
        )
        .map_err(|e| format!("could not start {}: {e}", app.display()))?;
        if crate::desktop::within(crate::desktop::install::START_TRIES, || {
            crate::desktop::companion_alive(&paths)
        }) {
            self.say(
                "  Nomo Desktop started: it is in the menu bar, and keeps Nomo running while this computer is paired.",
            );
        } else {
            self.say("  Nomo Desktop was started but is not running after 5 s; open it from Applications.");
        }
        Ok(())
    }

    /// `uninstall` on macOS: Nomo Desktop quit, then every copy of it at the two locations this user may remove,
    /// deleted; Nomo's record that it added the login item forgotten, so a reinstall adds it again. A link, or
    /// another app by that name, is left alone. The login item itself is the app's own (`SMAppService.mainApp`,
    /// registered by the app, never by `nomo`), which macOS ties to the app bundle; whether Login Items drops its
    /// row at once is for the device pass. `None`: nothing at either location. `Ok`: its lines, and whether a
    /// copy was (would be) removed.
    pub fn remove_mac_app(&self) -> Option<Result<(Vec<String>, bool), String>> {
        let src = Source::from_env(&crate::base::paths::process_env, &self.home);
        // From the look to the last removal, as an install (None in a dry run).
        let lock = match self.setup_lock(super::checkout::LOCK_WAIT) {
            Ok(lock) => lock,
            Err(f) => return Some(Err(format!("{} {}", f.error, f.hint))),
        };
        let apps: Vec<Found> = [&src.system_app, &src.user_app]
            .into_iter()
            .map(|a| look(a, None))
            .filter(|f| f.exists)
            .collect();
        if apps.is_empty() {
            return None;
        }
        if self.dry {
            let lines = apps
                .iter()
                .map(|f| match f.left() {
                    Some(why) => removal_kept_line(&f.app, &why),
                    None => format!(
                        "{} stop Nomo Desktop and remove {}",
                        self.dim("would"),
                        f.app.display()
                    ),
                })
                .collect();
            return Some(Ok((lines, apps.iter().any(|f| f.left().is_none()))));
        }
        let out = self.take_out_mac_app(&apps);
        drop(lock);
        Some(out)
    }

    fn take_out_mac_app(&self, apps: &[Found]) -> Result<(Vec<String>, bool), String> {
        let paths = crate::base::paths::StatePaths::at(self.cc_dir());
        let mut done = Vec::new();
        let mut locked = Vec::new();
        let mut removable = Vec::new();
        for found in apps {
            match found.left() {
                None => removable.push(found),
                Some(Kept::Locked) => locked.push(removal_kept_line(&found.app, &Kept::Locked)),
                Some(why) => done.push(removal_kept_line(&found.app, &why)),
            }
        }
        // Nothing of Nomo's this user may remove: Nomo Desktop keeps running, untouched.
        if removable.is_empty() && !locked.is_empty() {
            return Err(locked.join("\n  "));
        }
        if !removable.is_empty() && quit_running(&paths)? {
            done.push("$ quit Nomo Desktop".to_owned());
        }
        for found in &removable {
            let mut aside = temp_base(&found.app).into_os_string();
            aside.push(format!(".{}.tmp", std::process::id()));
            std::fs::rename(&found.app, &aside)
                .and_then(|()| super::remove_tree(&aside.to_string_lossy()))
                .map_err(|e| format!("could not remove {}: {e}", found.app.display()))?;
            done.push(format!("$ removed {}", found.app.display()));
        }
        if !locked.is_empty() {
            return Err(locked.join("\n  "));
        }
        crate::desktop::login_item::forget_added(&paths);
        Ok((done, !removable.is_empty()))
    }
}

/// The line for a copy `uninstall` leaves.
fn removal_kept_line(app: &Path, why: &Kept) -> String {
    match why {
        Kept::Locked => format!(
            "{} stays: only an administrator can remove it. Move it to the Trash in Finder.",
            app.display()
        ),
        _ => kept_line(app, why),
    }
}

/// The line for an install left as it is.
fn kept_line(app: &Path, why: &Kept) -> String {
    match why {
        Kept::ThisBuild => format!("already installed: {}", app.display()),
        Kept::Newer(v) => format!(
            "a newer Nomo Desktop ({v}) is installed at {}; left as it is",
            app.display()
        ),
        Kept::Locked => format!(
            "{} is installed, and only an administrator can replace it; left as it is.\n  The current version: {DOWNLOAD_PAGE}",
            app.display()
        ),
        Kept::NotOurs => format!(
            "a different app is named Nomo Desktop at {}; left alone",
            app.display()
        ),
        Kept::Link(target) => format!(
            "{} is a link to {}; left as it is",
            app.display(),
            target.display()
        ),
    }
}

/// Ask a running Nomo Desktop to quit (SIGTERM, what a newer one sends it too) and wait for its lock to be
/// free. `Ok(true)`: one was running and quit.
fn quit_running(paths: &crate::base::paths::StatePaths) -> Result<bool, String> {
    const STILL: &str =
        "Nomo Desktop is still running: quit it from its menu (Quit Nomo Desktop) and try again.";
    match crate::desktop::running(paths) {
        None => return Ok(false),
        Some(Some(p)) if crate::desktop::is_live_companion(p.pid) => {
            // Exited meanwhile: the wait below decides.
            let _ = crate::base::procs::terminate(p.pid);
        }
        // Its lock is held but the pidfile names no Nomo Desktop: nothing safe to signal.
        Some(_) => {}
    }
    if crate::desktop::within(crate::desktop::install::START_TRIES, || {
        !crate::desktop::companion_alive(paths)
    }) {
        Ok(true)
    } else {
        Err(STILL.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// Nomo's signed copy at the location (`this_build`, `version` as given).
    fn found(exists: bool, writable: bool, this_build: bool, version: Option<&str>) -> Found {
        Found {
            app: PathBuf::from("/Applications/Nomo Desktop.app"),
            exists,
            link: None,
            ours: exists,
            writable,
            signed: exists,
            this_build,
            version: version.map(str::to_owned),
        }
    }

    /// Nothing there: installed. This release's app: kept. A newer one is never taken back down; one this user
    /// cannot replace is left alone (never sudo, never a second copy); an older or unreadable one is replaced.
    #[test]
    fn the_decision_installs_keeps_or_replaces() {
        let app = PathBuf::from("/Applications/Nomo Desktop.app");
        let install = |replace| Plan::Install {
            app: app.clone(),
            replace,
        };
        let keep = |why| Plan::Keep {
            app: app.clone(),
            why,
        };
        assert_eq!(
            decide(&found(false, false, false, None), "2.5.8"),
            install(false)
        );
        assert_eq!(
            decide(&found(true, false, true, Some("2.5.8")), "2.5.8"),
            keep(Kept::ThisBuild)
        );
        assert_eq!(
            decide(&found(true, true, false, Some("2.5.9")), "2.5.8"),
            keep(Kept::Newer("2.5.9".to_owned()))
        );
        assert_eq!(
            decide(&found(true, false, false, Some("2.5.7")), "2.5.8"),
            keep(Kept::Locked)
        );
        for older in [Some("2.5.7"), Some("2.5.8"), None, Some("junk")] {
            assert_eq!(
                decide(&found(true, true, false, older), "2.5.8"),
                install(true),
                "{older:?}"
            );
        }
    }

    /// A link is never followed, replaced or removed; another app by that name (not our identifier) is left
    /// alone however new it says it is; an unsigned copy of ours claims nothing (not this build, not newer), so it
    /// is replaced when this user may, and left when not.
    #[test]
    fn links_other_apps_and_unsigned_claims_are_not_trusted() {
        let app = PathBuf::from("/Applications/Nomo Desktop.app");
        let keep = |why| Plan::Keep {
            app: app.clone(),
            why,
        };
        let link = Found {
            link: Some(PathBuf::from("/elsewhere")),
            ours: false,
            writable: false,
            signed: false,
            this_build: false,
            version: None,
            ..found(true, false, false, None)
        };
        assert_eq!(
            decide(&link, "2.5.8"),
            keep(Kept::Link(PathBuf::from("/elsewhere")))
        );
        assert_eq!(link.left(), Some(Kept::Link(PathBuf::from("/elsewhere"))));
        let other = Found {
            ours: false,
            signed: false,
            ..found(true, true, false, Some("99"))
        };
        assert_eq!(decide(&other, "2.5.8"), keep(Kept::NotOurs));
        assert_eq!(other.left(), Some(Kept::NotOurs));
        let unsigned = |writable, this_build| Found {
            signed: false,
            ..found(true, writable, this_build, Some("99"))
        };
        assert_eq!(
            decide(&unsigned(true, true), "2.5.8"),
            Plan::Install {
                app: app.clone(),
                replace: true
            }
        );
        assert_eq!(decide(&unsigned(false, true), "2.5.8"), keep(Kept::Locked));
        assert_eq!(
            unsigned(true, false).left(),
            None,
            "ours: uninstall removes it"
        );
        assert_eq!(unsigned(false, false).left(), Some(Kept::Locked));
    }

    /// The system Applications folder's copy wins when there is one (a .dmg install): never a second copy in
    /// `~/Applications`. Without one, the user's own folder.
    #[test]
    fn the_location_is_the_existing_system_copy_else_the_users_folder() {
        let dir = TestDir::new("macos-app-location");
        let root = dir.path().to_string_lossy().into_owned();
        let env = |k: &str| match k {
            "NOMO_TEST_SYSTEM_APPS" => Some(format!("{root}/sys")),
            _ => None,
        };
        let src = Source::read(&env, &format!("{root}/home"), true);
        assert_eq!(
            src.user_app,
            dir.path().join("home/Applications/Nomo Desktop.app")
        );
        assert_eq!(location(&src), src.user_app);
        std::fs::create_dir_all(&src.system_app).unwrap();
        assert_eq!(location(&src), src.system_app);
        let missing = look(&src.user_app, Some(&src));
        assert!(!missing.exists && !missing.writable && !missing.this_build);
        let there = look(&src.system_app, None);
        assert!(there.exists && there.writable && !there.this_build && !there.ours);
    }

    /// The release asset of THIS version, never "latest"; the bootstrap's checksum is one SHA-256, empty
    /// (no sums in the package: refused), or absent (not asked); anything else is refused.
    #[test]
    fn the_zip_is_pinned_to_the_version_and_its_checksum_is_one_sha256() {
        let src = Source::read(&|_: &str| None, "/Users/x", true);
        assert_eq!(
            src.zip_url("2.5.8"),
            "https://github.com/KarrixLee/nomo/releases/download/v2.5.8/nomo-desktop-macos.zip"
        );
        assert!(!src.zip_url("2.5.8").contains("latest"));
        let h = "A".repeat(64);
        assert_eq!(checksum(None), Checksum::NotAsked);
        assert_eq!(checksum(Some("")), Checksum::Missing);
        assert_eq!(checksum(Some(&h)), Checksum::Sha256("a".repeat(64)));
        for bad in ["a".repeat(63), "g".repeat(64), format!("{h} {h}")] {
            assert_eq!(checksum(Some(&bad)), Checksum::Bad, "{bad}");
        }
    }

    /// Only GitHub and its asset storage, over HTTPS; a stand-in host only to itself. A release build reads no
    /// seam, so it always requires Nomo's Developer ID team and asks Gatekeeper.
    #[test]
    fn downloads_go_only_to_github_and_a_release_build_requires_the_team() {
        let url = |u: &str| reqwest::Url::parse(u).unwrap();
        let real = Source::read(&|_: &str| None, "/Users/x", true);
        assert!(real.may_fetch(&url(
            "https://github.com/KarrixLee/nomo/releases/download/v2.5.8/x"
        )));
        assert!(real.may_fetch(&url(
            "https://release-assets.githubusercontent.com/github-production/x"
        )));
        assert!(real.may_fetch(&url("https://objects.githubusercontent.com/x")));
        for bad in [
            "http://github.com/x",
            "https://github.com.evil.example/x",
            "https://evilgithubusercontent.com/x",
            "http://127.0.0.1:9/x",
        ] {
            assert!(!real.may_fetch(&url(bad)), "{bad}");
        }
        let seams = |k: &str| match k {
            "NOMO_TEST_APP_RELEASES" => Some("http://127.0.0.1:4100/r".to_owned()),
            "NOMO_TEST_APP_ADHOC" => Some("1".to_owned()),
            "NOMO_TEST_SYSTEM_APPS" => Some("/tmp/sys".to_owned()),
            _ => None,
        };
        let test = Source::read(&seams, "/Users/x", true);
        assert!(test.may_fetch(&url("http://127.0.0.1:4100/storage/zip")));
        assert!(!test.may_fetch(&url("http://127.0.0.1:4101/r")));
        assert!(!test.may_fetch(&url("https://github.com/x")));
        assert_eq!(test.requirement(), "identifier \"gg.nomo.desktop\"");
        let release = Source::read(&seams, "/Users/x", false);
        assert_eq!(release.zip_url("2.5.8"), real.zip_url("2.5.8"));
        assert_eq!(
            release.system_app,
            Path::new("/Applications/Nomo Desktop.app")
        );
        assert!(!release.adhoc);
        let req = release.requirement();
        for part in [
            "anchor apple generic",
            "identifier \"gg.nomo.desktop\"",
            "certificate leaf[subject.OU] = \"H79Y35YW74\"",
            "certificate 1[field.1.2.840.113635.100.6.2.6] exists",
            "certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
        ] {
            assert!(req.contains(part), "{part}: {req}");
        }
    }

    /// A download that is not the release's SHA-256 is deleted before anything opens it, and nothing outside
    /// the temp folder appears; the request goes to the version's own tag.
    #[test]
    fn a_zip_with_another_hash_is_deleted_unopened() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let n = s.read(&mut buf).unwrap();
            let line = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .unwrap()
                .to_owned();
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello")
                .unwrap();
            line
        });
        let dir = TestDir::new("macos-app-hash");
        let base = format!("http://127.0.0.1:{port}/r");
        let env = |k: &str| (k == "NOMO_TEST_APP_RELEASES").then(|| base.clone());
        let src = Source::read(&env, "/nowhere", true);
        let zip = dir.path().join(ZIP);
        let e = download(&src, "2.5.8", &zip, &"0".repeat(64)).unwrap_err();
        assert!(e.contains("does not match the release's SHA-256"), "{e}");
        assert!(!zip.exists());
        assert_eq!(
            server.join().unwrap(),
            "GET /r/v2.5.8/nomo-desktop-macos.zip HTTP/1.1"
        );
    }

    /// The handover's half here: an app already running this release is not started a second time; an older
    /// build (another stamp, or an older version) is, and it takes over (`claim_companion`).
    #[test]
    fn only_another_build_is_started_over_a_running_one() {
        use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION};
        use crate::helper::ownership::{Pidfile, keeps_slot};
        let pf = |version: &str, build: &str| Pidfile {
            pid: crate::base::procs::Pid(1),
            version: Some(version.to_owned()),
            build: Some(build.to_owned()),
            from_desktop: false,
        };
        assert!(keeps_slot(&pf(PLUGIN_VERSION, BUILD_STAMP), false));
        assert!(!keeps_slot(&pf(PLUGIN_VERSION, "other-build"), false));
        assert!(
            !keeps_slot(&pf("0", BUILD_STAMP), false),
            "an older version"
        );
    }
}
