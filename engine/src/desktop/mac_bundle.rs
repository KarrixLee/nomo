//! `Nomo Desktop.app` on the Mac: the ONE copy of its rules, for both changers of the bundle. `nomo setup`
//! installs it from the release (`setup::macos_app`, NOM-341 slice 7); the app replaces itself from a signed
//! update (`desktop::mac_app`, slice 8). Both:
//! - download the release's zip only from GitHub ([`may_follow`], exact hosts, HTTPS, no port, no userinfo);
//! - unpack it with `/usr/bin/ditto` to exactly one plain `Nomo Desktop.app` ([`unpack`]);
//! - require Apple's Developer ID chain, the team [`TEAM_ID`] and the identifier `gg.nomo.desktop`
//!   ([`requirement`], [`verify`]), then Gatekeeper (`spctl --assess`: it only reads, never prompts);
//! - replace or remove only a copy whose identifier is Nomo Desktop's ([`is_ours`]), and only where this
//!   account may ([`can_replace`]); never start a copy whose signature fails ([`signature`]);
//! - start it through Launch Services ([`open_app`], `/usr/bin/open -n -g`).
//!
//! Compiled on every system so both flows and their tests build everywhere; only macOS runs it.

use std::path::{Path, PathBuf};

use super::ids;
use crate::base::fsx;
use crate::base::paths::EnvLookup;

/// The release asset (`tools/sign-macos.sh`: `ditto -c -k --keepParent "Nomo Desktop.app"`).
pub const ZIP: &str = "nomo-desktop-macos.zip";
/// Nomo's Apple Developer team: the only signer whose Nomo Desktop is installed or started.
pub const TEAM_ID: &str = "H79Y35YW74";
/// The download page, for an app this account cannot replace.
pub const DOWNLOAD_PAGE: &str = "https://nomo.gg/download/mac";
/// Where the release's zip may come from: `github.com` (the tag's asset URL) and the storage hosts it redirects
/// to. Exact names, nothing that merely ends like them.
pub const REDIRECT_HOSTS: [&str; 3] = [
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];
/// Stands in for `/Applications`: a developer's build and the tests only (see [`system_apps`]).
pub const SYSTEM_APPS_SEAM: &str = "NOMO_TEST_SYSTEM_APPS";

const CODESIGN: &str = "/usr/bin/codesign";
const SPCTL: &str = "/usr/sbin/spctl";
const DITTO: &str = "/usr/bin/ditto";
/// What opens an app: Launch Services.
pub const OPEN: &str = "/usr/bin/open";

/// The code-signing requirement Nomo Desktop must meet: Apple's Developer ID Application chain (the Developer ID
/// CA, a Developer ID Application leaf), Nomo's team, the app's identifier. `adhoc` (the seams and tests only:
/// an ad-hoc-signed stand-in carries no team) asks the identifier alone.
pub fn requirement(adhoc: bool) -> String {
    // A release build never weakens it, whoever asks.
    if adhoc && (crate::hook::shim_upkeep::DEV_BUILD || cfg!(test)) {
        return format!("identifier \"{}\"", ids::BUNDLE_ID);
    }
    format!(
        "anchor apple generic and identifier \"{}\" and certificate leaf[subject.OU] = \"{TEAM_ID}\" and \
         certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] \
         exists",
        ids::BUNDLE_ID
    )
}

/// May the zip's download go to `url` (the first request, or a redirect)? HTTPS, no port, no userinfo, one of
/// [`REDIRECT_HOSTS`].
pub fn may_follow(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|h| REDIRECT_HOSTS.contains(&h))
}

/// `/Applications`, or [`SYSTEM_APPS_SEAM`]'s folder when `seams` (a developer's build, the tests) and it is set:
/// no case ever finds, recovers or replaces the developer's own app.
pub fn system_apps(env: &impl EnvLookup, seams: bool) -> PathBuf {
    env(SYSTEM_APPS_SEAM)
        .filter(|v| seams && !v.is_empty())
        .map_or_else(|| PathBuf::from("/Applications"), PathBuf::from)
}

/// Is the bundle at `app` (a plain folder, not a link) Nomo Desktop by its `CFBundleIdentifier`? Unsigned: it
/// only keeps another app safe from us, never makes a copy trusted.
pub fn is_ours(app: &Path) -> bool {
    plain_dir(app)
        && crate::base::version::bundle_string(app, "CFBundleIdentifier").as_deref()
            == Some(ids::BUNDLE_ID)
}

fn plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !fsx::is_link(&m))
}

/// May this account write `path` (`access(W_OK)`)?
pub fn writable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::WRITE_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

/// A plain folder (not a link) this account owns.
pub fn owned_dir(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let me = rustix::process::geteuid().as_raw();
        std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && !fsx::is_link(&m) && m.uid() == me)
    }
    #[cfg(not(unix))]
    {
        plain_dir(path)
    }
}

/// Can this account replace (or remove) the bundle at `app` without asking for more rights: a plain folder it
/// owns and may write, in a folder it may write? Never elevated: `false` leaves it as it is.
pub fn can_replace(app: &Path) -> bool {
    owned_dir(app) && writable(app) && app.parent().is_some_and(writable)
}

/// The temp folders' common name beside `app` (`.Nomo Desktop.app`): each is `<this>.<pid>.tmp`, the
/// `<name>.<pid>.<what>` pattern of every leftover (`setup::leftovers`), hidden in Finder.
pub fn temp_base(app: &Path) -> PathBuf {
    let name = app
        .file_name()
        .map_or_else(|| ids::MACOS_APP_BUNDLE.into(), |n| n.to_string_lossy());
    app.with_file_name(format!(".{name}"))
}

/// Where `nomo update` keeps the app it replaced, inside its work folder (`<`[`temp_base`]`>.<pid>.tmp/old.app`),
/// once the forward swap finished (`mac_app::Work::take_in`): beside that run's own `.swap`, what [`recover`] reads
/// as "its swap back was cut off" ([`restorable`]).
pub const OLD_APP: &str = "old.app";

/// Is there no app at `app`, but a copy of ours a killed run left that [`recover`] brings back ([`restorable`])?
pub fn stranded(app: &Path) -> bool {
    std::fs::symlink_metadata(app).is_err() && restorable(app).is_some()
}

/// The copy [`recover`] puts back at an empty `app`, from a dead run's parked `<app>.<pid>.swap`: ours (by
/// identifier), a plain folder this account owns.
/// - When that same run's work folder (`<`[`temp_base`]`>.<pid>.tmp`, the same pid) holds an [`OLD_APP`]: that
///   copy, not the `.swap`. `old.app` exists only once the run's forward swap finished, so its own `.swap` beside
///   it can only be its swap BACK cut off after the first rename (or failed half way), which parked the NEW app,
///   the one that failed its health check; `old.app` is the app that was installed and working (NOM-380).
/// - Otherwise the `.swap` itself: a forward swap (`nomo update`'s, or `nomo setup`'s replace) cut off after its
///   first rename parked the installed app there, its only copy. Another run's `old.app` never beats it: that
///   run's leftovers were simply never put right, and its `old.app` is an older app (the #169 review).
///
/// No tie-break: every changer calls [`recover`] under `setup.lock` before it swaps (`nomo setup`'s install and
/// uninstall, `mac_app::apply`), so at most one dead run's swap is ever left; the first by name is taken.
fn restorable(app: &Path) -> Option<PathBuf> {
    crate::setup::leftovers(&app.to_string_lossy())
        .into_iter()
        .filter_map(|(parked, left)| parked.then_some(left))
        .find_map(|left| {
            let pid = left.strip_suffix(".swap")?.rsplit_once('.')?.1;
            let mut work = temp_base(app).into_os_string();
            work.push(format!(".{pid}.tmp"));
            let work = PathBuf::from(work);
            let old = work.join(OLD_APP);
            if owned_dir(&work) && owned_dir(&old) && is_ours(&old) {
                return Some(old);
            }
            let swap = PathBuf::from(left);
            (owned_dir(&swap) && is_ours(&swap)).then_some(swap)
        })
}

/// Put right what a killed run left beside `app` (every changer calls it, under `setup.lock`, before it looks at
/// `app`: `nomo setup`'s install and uninstall, `nomo update`), only where this account may change things: never
/// elevated, never a folder of another account's, never beside a bundle that is not Nomo Desktop. With no app at
/// `app`, the [`restorable`] copy goes back; with the app there, parked copies (`<app>.<pid>.swap`) are deleted.
/// Dead runs' temp folders ([`temp_base`]) are deleted, except one holding a copy that could not be moved back.
/// Never by a dry run or `--check`.
pub fn recover(app: &Path) {
    let present = std::fs::symlink_metadata(app).is_ok();
    let mayfix = if present {
        can_replace(app) && is_ours(app)
    } else {
        app.parent().is_some_and(writable)
    };
    if !mayfix {
        return;
    }
    // Nothing else can be done here if the move fails: the copy stays where the next run finds it.
    let mut stuck = None;
    if !present
        && let Some(back) = restorable(app)
        && std::fs::rename(&back, app).is_err()
    {
        stuck = Some(back);
    }
    if std::fs::symlink_metadata(app).is_ok() {
        for (parked, left) in crate::setup::leftovers(&app.to_string_lossy()) {
            if parked && owned_dir(Path::new(&left)) {
                let _ = std::fs::remove_dir_all(&left);
            }
        }
    }
    for (_, left) in crate::setup::leftovers(&temp_base(app).to_string_lossy()) {
        let left = Path::new(&left);
        if owned_dir(left) && !stuck.as_deref().is_some_and(|s| s.starts_with(left)) {
            let _ = std::fs::remove_dir_all(left);
        }
    }
}

/// The most characters [`run`] keeps of each line a program printed: a program that prints one huge line (a
/// path list, a dump) never floods the message.
pub const RUN_LINE_MAX: usize = 200;

/// Run a fixed system program (an absolute path: RUST-STYLE 6) and wait; its error output on failure.
///
/// # Errors
///
/// How it ended, and up to 4 lines it printed, each cut at [`RUN_LINE_MAX`] characters.
pub fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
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
        crate::setup::ctx::exit_text(out.status),
        if said.is_empty() {
            String::new()
        } else {
            let lines: Vec<_> = said
                .lines()
                .take(4)
                .map(|l| crate::hold::questions::cap_wire_text(l, RUN_LINE_MAX))
                .collect();
            format!(": {}", lines.join(" / "))
        }
    ))
}

/// Unpack `zip` into `dir` (new) and return the app in it: exactly `Nomo Desktop.app`, a plain folder, nothing
/// beside it.
///
/// # Errors
///
/// ditto's complaint, or what the zip holds instead.
pub fn unpack(zip: &Path, dir: &Path) -> Result<PathBuf, String> {
    run(
        DITTO,
        &[
            "-x".as_ref(),
            "-k".as_ref(),
            zip.as_os_str(),
            dir.as_os_str(),
        ],
    )?;
    let names = crate::setup::dir_names(&dir.to_string_lossy());
    if names != [ids::MACOS_APP_BUNDLE] {
        return Err(format!(
            "{ZIP} holds {names:?}, not just {}",
            ids::MACOS_APP_BUNDLE
        ));
    }
    let app = dir.join(ids::MACOS_APP_BUNDLE);
    if plain_dir(&app) {
        Ok(app)
    } else {
        Err(format!("{ZIP}'s {} is not a folder", ids::MACOS_APP_BUNDLE))
    }
}

/// `codesign --verify --strict` of `app` against [`requirement`]; `deep`: every nested program too.
///
/// # Errors
///
/// codesign's complaint.
pub fn signature(app: &Path, adhoc: bool, deep: bool) -> Result<(), String> {
    let requirement = format!("={}", requirement(adhoc));
    let mut args: Vec<&std::ffi::OsStr> = vec!["--verify".as_ref(), "--strict".as_ref()];
    if deep {
        args.push("--deep".as_ref());
    }
    args.extend::<[&std::ffi::OsStr; 3]>(["-R".as_ref(), requirement.as_ref(), app.as_os_str()]);
    run(CODESIGN, &args)
        .map_err(|e| format!("its signature is not Nomo's (Developer ID, team {TEAM_ID}): {e}"))
}

/// The checks before a new app is put in place: every file sealed, signed by Nomo's team as Nomo Desktop, and
/// (not `adhoc`) accepted by Gatekeeper.
///
/// # Errors
///
/// Which check refused it, and why.
pub fn verify(app: &Path, adhoc: bool) -> Result<(), String> {
    signature(app, adhoc, true)?;
    if adhoc {
        return Ok(());
    }
    run(
        SPCTL,
        &[
            "--assess".as_ref(),
            "--type".as_ref(),
            "execute".as_ref(),
            app.as_os_str(),
        ],
    )
    .map_err(|e| format!("Gatekeeper does not accept it: {e}"))
}

/// Start `app` through Launch Services (`open`: [`OPEN`] outside the tests), in the background, as a new
/// instance even while an older one runs (which then hands over): never as a child of this process, so macOS
/// never holds the caller responsible for the app.
///
/// # Errors
///
/// open's complaint.
pub fn open_app(open: &str, app: &Path) -> Result<(), String> {
    run(open, &["-n".as_ref(), "-g".as_ref(), app.as_os_str()])
}

#[cfg(test)]
mod tests;
