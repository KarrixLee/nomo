//! The Mac app's swap against stand-in apps, ad-hoc signed (`codesign -s -`) in a temp folder: every check that
//! fails must leave the installed app exactly as it was, and a swap cut off half way must come back.

use super::*;
use crate::base::fsx::testdir::TestDir;
use crate::desktop::mac_bundle::{recover, stranded};
use crate::desktop::update;
use crate::desktop::update_manifest::{FileSpec, FilesHost, Platform};
use std::process::{Command, Stdio};

/// The tests' [`Checks`]: ad-hoc-signed stand-ins (the requirement asks the identifier alone, no Gatekeeper; the
/// production one refuses them, [`the_production_requirement_refuses_an_ad_hoc_app`]), `/usr/bin/false` as `open`
/// (a test that reaches it by mistake launches nothing), a short health wait.
pub(crate) fn test_checks() -> Checks {
    Checks {
        adhoc: true,
        open: "/usr/bin/false".to_owned(),
        health_wait: Duration::from_millis(200),
        two_renames: false,
    }
}

/// The stand-in engine's bytes for `version`: a script that prints it, as `nomo --version` does.
pub(crate) fn engine_script(version: &str) -> String {
    format!("#!/bin/sh\necho {version}\n")
}

/// A stand-in `Nomo.app` in `dir`: `nomo-desktop` a copy of `/usr/bin/true` (any Mach-O), `nomo` the
/// script, an XML `Info.plist` with `version`, ad-hoc signed inside out with `identifier`.
pub(crate) fn stand_in_app(dir: &Path, version: &str, identifier: &str) -> PathBuf {
    stand_in_app_running(dir, version, identifier, None)
}

/// [`stand_in_app`] whose `nomo-desktop` is `desktop` (a script) when given.
fn stand_in_app_running(
    dir: &Path,
    version: &str,
    identifier: &str,
    desktop: Option<&str>,
) -> PathBuf {
    let app = dir.join(ids::MACOS_APP_BUNDLE);
    let macos = app.join("Contents").join("MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    let companion = macos.join(ids::BINARY_NAME);
    match desktop {
        Some(script) => executable(&companion, script),
        None => drop(std::fs::copy("/usr/bin/true", &companion).unwrap()),
    }
    let engine = macos.join(ids::ENGINE_BINARY);
    executable(&engine, &engine_script(version));
    std::fs::write(
        app.join("Contents").join("Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleExecutable</key>\n\
             \t<string>nomo-desktop</string>\n\t<key>CFBundleIdentifier</key>\n\t<string>{identifier}</string>\n\
             \t<key>CFBundlePackageType</key>\n\t<string>APPL</string>\n\t<key>CFBundleShortVersionString</key>\n\
             \t<string>{version}</string>\n</dict>\n</plist>\n"
        ),
    )
    .unwrap();
    let sign = |args: &[&str], path: &Path| {
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--timestamp=none"])
            .args(args)
            .arg(path)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "codesign {path:?}");
    };
    sign(&["--identifier", "gg.nomo.engine"], &engine);
    sign(&["--identifier", identifier], &app);
    app
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// `app` as the release's zip (`ditto -c -k --keepParent`, as tools/sign-macos.sh makes it).
pub(crate) fn zip_of(app: &Path, zip: &Path) {
    let status = Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--keepParent"])
        .arg(app)
        .arg(zip)
        .status()
        .unwrap();
    assert!(status.success());
}

fn sha(bytes: &[u8]) -> String {
    crate::crypto::hex(&crate::crypto::kdf::sha256(bytes))
}

/// A Mac manifest for `version` whose engine hash is the stand-in engine's (the zip's own hash is checked
/// before `apply`, by the download).
fn manifest(version: &str, engine_sha: String) -> Manifest {
    Manifest {
        platform: Platform::Macos,
        version: Version::parse(version).unwrap(),
        build: "1a2b3c".to_owned(),
        issued: "2026-12-20T03:00:00Z".parse().unwrap(),
        expires: "2027-06-18T03:00:00Z".parse().unwrap(),
        files_host: FilesHost::GitHub,
        engine: FileSpec {
            sha256: engine_sha,
            size: 1,
        },
        desktop: FileSpec {
            sha256: "0".repeat(64),
            size: 1,
        },
        signed_by: "dev-test",
    }
}

/// An `Applications` folder holding the 2.5.9 stand-in, and a state folder.
struct Mac {
    tmp: TestDir,
    paths: StatePaths,
    bundle: PathBuf,
}

fn mac(tag: &str) -> Mac {
    let tmp = TestDir::new(tag);
    let paths = StatePaths::at(tmp.path().join("state"));
    std::fs::create_dir_all(paths.root()).unwrap();
    let apps = tmp.path().join("Applications");
    std::fs::create_dir_all(&apps).unwrap();
    let bundle = stand_in_app(&apps, "2.5.9", "gg.nomo.desktop");
    Mac { tmp, paths, bundle }
}

impl Mac {
    /// A 2.5.10 app (signed with `identifier`, then `spoil` run on it) zipped; its path and the manifest.
    fn zip(&self, identifier: &str, spoil: impl FnOnce(&Path)) -> (PathBuf, Manifest) {
        self.zip_running(identifier, None, spoil)
    }

    /// [`Mac::zip`] whose app's `nomo-desktop` is `desktop` (a script) when given.
    fn zip_running(
        &self,
        identifier: &str,
        desktop: Option<&str>,
        spoil: impl FnOnce(&Path),
    ) -> (PathBuf, Manifest) {
        let n = std::fs::read_dir(self.tmp.path()).unwrap().count();
        let build = self.tmp.path().join(format!("build-{n}"));
        std::fs::create_dir_all(&build).unwrap();
        let app = stand_in_app_running(&build, "2.5.10", identifier, desktop);
        spoil(&app);
        let zip = self.tmp.path().join(format!("app-{n}.zip"));
        zip_of(&app, &zip);
        (
            zip,
            manifest("2.5.10", sha(engine_script("2.5.10").as_bytes())),
        )
    }

    fn apply(&self, zip: &Path, m: &Manifest, checks: &Checks) -> Result<DesktopStart, ApplyError> {
        self.apply_starting(zip, m, checks, true)
    }

    fn apply_starting(
        &self,
        zip: &Path,
        m: &Manifest,
        checks: &Checks,
        skip_start: bool,
    ) -> Result<DesktopStart, ApplyError> {
        let lock = update::install_lock(&self.paths).unwrap();
        super::apply(&lock, &self.bundle, zip, m, checks, &self.paths, skip_start)
    }

    /// The installed app's version, and what else sits beside it (work folders left behind).
    fn installed(&self) -> (Option<Version>, Vec<String>) {
        let beside = std::fs::read_dir(self.bundle.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != ids::MACOS_APP_BUNDLE)
            .collect();
        (bundle_version(&self.bundle), beside)
    }

    fn assert_untouched(&self) {
        assert_eq!(self.installed(), (Version::parse("2.5.9"), Vec::new()));
        mac_bundle::verify(&self.bundle, true).unwrap();
    }
}

#[test]
fn a_good_app_is_swapped_in_whole_and_nothing_is_left_beside_it() {
    let mac = mac("macapp-good");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    assert!(matches!(
        mac.apply(&zip, &m, &test_checks()),
        Ok(DesktopStart::Skipped)
    ));
    assert_eq!(mac.installed(), (Version::parse("2.5.10"), Vec::new()));
    // Still a valid signature: the bundle moved whole, nothing in it was edited.
    mac_bundle::verify(&mac.bundle, true).unwrap();
}

#[test]
fn every_failed_check_leaves_the_old_app_untouched() {
    let mac = mac("macapp-refused");
    // Edited after signing: the seal breaks.
    let (zip, m) = mac.zip("gg.nomo.desktop", |app| {
        std::fs::write(app.join("Contents").join("MacOS").join("extra"), "x").unwrap();
    });
    let why = mac.apply(&zip, &m, &test_checks()).unwrap_err().to_string();
    assert!(why.contains("its signature is not Nomo's"), "{why}");
    mac.assert_untouched();
    // Another app's identifier.
    let (zip, m) = mac.zip("gg.someone.else", |_| {});
    let why = mac.apply(&zip, &m, &test_checks()).unwrap_err().to_string();
    assert!(why.contains("its signature is not Nomo's"), "{why}");
    mac.assert_untouched();
    // Signed and sealed, but its engine is not the one the update file signed.
    let (zip, mut m) = mac.zip("gg.nomo.desktop", |_| {});
    m.engine.sha256 = "1".repeat(64);
    let why = mac.apply(&zip, &m, &test_checks()).unwrap_err().to_string();
    assert!(why.contains("not the signed engine"), "{why}");
    mac.assert_untouched();
    // Its engine says another version than the update file.
    let (zip, mut m) = mac.zip("gg.nomo.desktop", |_| {});
    m.version = Version::parse("2.5.11").unwrap();
    assert!(matches!(
        mac.apply(&zip, &m, &test_checks()),
        Err(ApplyError::NotRunnable {
            roll_back: None,
            ..
        })
    ));
    mac.assert_untouched();
    // Not a zip at all.
    let junk = mac.tmp.path().join("junk.zip");
    std::fs::write(&junk, "not a zip").unwrap();
    let why = mac
        .apply(&junk, &m, &test_checks())
        .unwrap_err()
        .to_string();
    assert!(why.contains("/usr/bin/ditto"), "{why}");
    mac.assert_untouched();
}

/// Production asks for Nomo's Developer ID team: an ad-hoc app (any build anyone can make) never passes it.
#[test]
fn the_production_requirement_refuses_an_ad_hoc_app() {
    let mac = mac("macapp-team");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let why = mac
        .apply(&zip, &m, &Checks::production())
        .unwrap_err()
        .to_string();
    assert!(why.contains("its signature is not Nomo's"), "{why}");
    mac.assert_untouched();
    let production = Checks::production();
    assert!(!production.adhoc, "the team and Gatekeeper are asked");
    assert_eq!(production.open, "/usr/bin/open");
    assert_eq!(production.health_wait, HEALTH_WAIT);
}

/// The two-rename forward swap (a volume that cannot exchange) killed half way: the app is missing and the old one
/// is parked as `<app>.<pid>.swap`. The next run puts it back (the Stranded case), deletes a parked copy once the
/// app is in place and the work folders of dead runs, and never touches what only looks similar or is a link.
#[test]
fn an_interrupted_swap_recovers() {
    let mac = mac("macapp-recover");
    let parent = mac.bundle.parent().unwrap().to_owned();
    let me = std::process::id(); // under the lock a folder of this pid is a dead run's (setup::leftovers)
    let at = |suffix: String| {
        let mut p = mac.bundle.clone().into_os_string();
        p.push(suffix);
        PathBuf::from(p)
    };
    std::fs::rename(&mac.bundle, at(format!(".{me}.swap"))).unwrap();
    // Cut off in the FORWARD swap: the work folder holds only the unpacked new app (no `old.app`).
    let work = parent.join(format!(".{}.{me}.tmp", ids::MACOS_APP_BUNDLE));
    stand_in_app(&work.join("new"), "2.5.10", "gg.nomo.desktop");
    std::fs::create_dir_all(parent.join("nomo-update-notes")).unwrap();
    assert!(
        stranded(&mac.bundle),
        "the parked copy is still this install"
    );
    recover(&mac.bundle);
    assert!(!stranded(&mac.bundle));
    assert_eq!(
        mac.installed(),
        (
            Version::parse("2.5.9"),
            vec!["nomo-update-notes".to_owned()]
        )
    );
    std::fs::remove_dir(parent.join("nomo-update-notes")).unwrap();
    // The app in place and a parked copy left after the swap: the copy goes.
    std::fs::create_dir_all(at(format!(".{me}.swap")).join("Contents")).unwrap();
    recover(&mac.bundle);
    mac.assert_untouched();
    // A link named like a parked copy is never followed or deleted through.
    let elsewhere = mac.tmp.path().join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("Contents")).unwrap();
    let link = at(format!(".{me}.swap"));
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    recover(&mac.bundle);
    assert!(elsewhere.join("Contents").is_dir());
    std::fs::remove_file(link).unwrap();
}

/// NOM-380: the two-rename swap BACK (the new app failed its health check) killed after its first rename: no app
/// at the path, the failed NEW app parked as `<app>.<pid>.swap`, and the old app in the dead work folder as
/// `old.app` (where `Work::take_in` put it once the forward swap finished). The next run restores `old.app`, not
/// the parked copy, and then deletes the parked copy and the work folder.
#[test]
fn a_killed_swap_back_restores_the_old_app() {
    let mac = mac("macapp-killed-back");
    let parent = mac.bundle.parent().unwrap().to_owned();
    let me = std::process::id(); // under the lock a folder of this pid is a dead run's (setup::leftovers)
    let work = parent.join(format!(".{}.{me}.tmp", ids::MACOS_APP_BUNDLE));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::rename(&mac.bundle, work.join("old.app")).unwrap();
    let build = mac.tmp.path().join("build-new");
    std::fs::create_dir_all(&build).unwrap();
    let new = stand_in_app(&build, "2.5.10", "gg.nomo.desktop");
    let mut parked = mac.bundle.clone().into_os_string();
    parked.push(format!(".{me}.swap"));
    std::fs::rename(&new, &parked).unwrap();
    assert!(stranded(&mac.bundle), "still this install");
    recover(&mac.bundle);
    mac.assert_untouched();
}

/// The #169 review's case: update A was killed in its health wait (its work folder keeps `old.app`, an OLDER app)
/// and its leftovers were never put right; update B's forward two-rename swap was then killed after its first
/// rename, parking the installed app (B's only copy) as `<app>.<B>.swap`. A's `old.app` pairs only with A's own
/// `.swap` (a swap back), so B's `.swap` goes back, and A's stale folder goes.
#[test]
fn a_stale_old_app_never_beats_another_runs_parked_copy() {
    let mac = mac("macapp-stale-old");
    let parent = mac.bundle.parent().unwrap().to_owned();
    let me = std::process::id(); // run B (under the lock a folder of this pid is a dead run's)
    let stale = parent.join(format!(".{}.99999.tmp", ids::MACOS_APP_BUNDLE)); // run A: pid 99999 is dead
    std::fs::create_dir_all(&stale).unwrap();
    let older = stand_in_app(
        &mac.tmp.path().join("build-older"),
        "2.5.8",
        "gg.nomo.desktop",
    );
    std::fs::rename(older, stale.join("old.app")).unwrap();
    let mut parked = mac.bundle.clone().into_os_string();
    parked.push(format!(".{me}.swap"));
    std::fs::rename(&mac.bundle, &parked).unwrap();
    let work = parent.join(format!(".{}.{me}.tmp", ids::MACOS_APP_BUNDLE));
    stand_in_app(&work.join("new"), "2.5.10", "gg.nomo.desktop");
    recover(&mac.bundle);
    mac.assert_untouched();
}

/// What `recover` never restores, pinned: a paired `old.app` that is not Nomo Desktop gives way to its run's own
/// `.swap`; an `old.app` with no `.swap` of its run (an orphan, no app at the path) is never put back, and its dead
/// work folder goes.
#[test]
fn only_a_paired_old_app_of_ours_goes_back() {
    let mac = mac("macapp-old-app-rules");
    let parent = mac.bundle.parent().unwrap().to_owned();
    let work = parent.join(format!(".{}.99999.tmp", ids::MACOS_APP_BUNDLE)); // pid 99999: a dead run's
    std::fs::create_dir_all(&work).unwrap();
    let other = stand_in_app(
        &mac.tmp.path().join("build-other"),
        "2.5.8",
        "com.example.other",
    );
    std::fs::rename(other, work.join("old.app")).unwrap();
    let mut parked = mac.bundle.clone().into_os_string();
    parked.push(".99999.swap");
    std::fs::rename(&mac.bundle, &parked).unwrap();
    recover(&mac.bundle);
    mac.assert_untouched();

    let ours = stand_in_app(
        &mac.tmp.path().join("build-orphan"),
        "2.5.8",
        "gg.nomo.desktop",
    );
    std::fs::create_dir_all(&work).unwrap();
    std::fs::rename(ours, work.join("old.app")).unwrap();
    std::fs::remove_dir_all(&mac.bundle).unwrap();
    assert!(!stranded(&mac.bundle), "an orphan old.app is no install");
    recover(&mac.bundle);
    assert!(!mac.bundle.exists() && !work.exists());
}

/// The two-rename swap end to end (forced: APFS always exchanges): a good app goes in whole with nothing left
/// beside it; one that never comes up is swapped back with two renames too, the old app opened again.
#[test]
fn the_two_rename_swap_installs_and_swaps_back_whole() {
    let two = Checks {
        two_renames: true,
        ..test_checks()
    };
    let mac = mac("macapp-two-good");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    assert!(matches!(
        mac.apply(&zip, &m, &two),
        Ok(DesktopStart::Skipped)
    ));
    assert_eq!(mac.installed(), (Version::parse("2.5.10"), Vec::new()));
    mac_bundle::verify(&mac.bundle, true).unwrap();

    let mac = self::mac("macapp-two-back");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let _old = OldCompanion::start(&mac);
    let state = mac.paths.root().display().to_string();
    let (checks, log) = stand_in_open(
        &mac,
        &format!("kill $(cut -d' ' -f1 '{state}/companion.pid'); exit 1"),
    );
    let ran = mac.apply_starting(
        &zip,
        &m,
        &Checks {
            two_renames: true,
            ..checks
        },
        false,
    );
    assert!(
        matches!(
            ran,
            Err(ApplyError::DesktopNotUp {
                roll_back: None,
                ..
            })
        ),
        "{ran:?}"
    );
    mac.assert_untouched();
    assert_eq!(opened(&log), ["2.5.10", "2.5.9"]);
}

/// Only where this account may change things: in a folder it cannot write, nothing is renamed or deleted.
#[test]
fn recovery_never_touches_a_folder_it_cannot_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let mac = mac("macapp-recover-ro");
    let parent = mac.bundle.parent().unwrap().to_owned();
    let mut parked = mac.bundle.clone().into_os_string();
    parked.push(format!(".{}.swap", std::process::id()));
    std::fs::rename(&mac.bundle, &parked).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    recover(&mac.bundle);
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Path::new(&parked).is_dir() && !mac.bundle.exists());
}

/// A zip holding the app and something beside it, or the app as a link: refused before anything is checked.
#[test]
fn a_zip_must_hold_exactly_one_plain_app() {
    let mac = mac("macapp-shape");
    let (_, m) = mac.zip("gg.nomo.desktop", |_| {});
    let zip_dir = |dir: &Path, name: &str| {
        let zip = mac.tmp.path().join(name);
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k"])
            .arg(dir)
            .arg(&zip)
            .status()
            .unwrap();
        assert!(status.success());
        zip
    };
    let two = mac.tmp.path().join("two");
    stand_in_app(&two, "2.5.10", "gg.nomo.desktop");
    std::fs::write(two.join("README"), "x").unwrap();
    let linked = mac.tmp.path().join("linked");
    std::fs::create_dir_all(&linked).unwrap();
    std::os::unix::fs::symlink(
        two.join(ids::MACOS_APP_BUNDLE),
        linked.join(ids::MACOS_APP_BUNDLE),
    )
    .unwrap();
    for zip in [zip_dir(&two, "two.zip"), zip_dir(&linked, "linked.zip")] {
        let why = mac.apply(&zip, &m, &test_checks()).unwrap_err().to_string();
        assert!(
            why.contains("not just Nomo.app") || why.contains("is not a folder"),
            "{zip:?}: {why}"
        );
        mac.assert_untouched();
    }
}

/// An installed bundle that is not Nomo Desktop is never replaced, even when asked directly.
#[test]
fn a_bundle_that_is_not_nomo_desktop_is_never_replaced() {
    let mac = mac("macapp-notnomo");
    let plist = mac.bundle.join("Contents").join("Info.plist");
    let text = std::fs::read_to_string(&plist).unwrap();
    std::fs::write(&plist, text.replace("gg.nomo.desktop", "com.example.other")).unwrap();
    assert!(!is_ours(&mac.bundle));
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let why = mac.apply(&zip, &m, &test_checks()).unwrap_err().to_string();
    assert!(why.contains("not a Nomo app"), "{why}");
    assert_eq!(mac.installed(), (Version::parse("2.5.9"), Vec::new()));
}

/// A stand-in Nomo Desktop that holds the slot as `<pid> 2.5.9 old` until stopped (perl: `flock`, as the
/// companion's lock): the one running as the update begins. Its command line names `nomo-desktop`.
struct OldCompanion(std::process::Child);

impl OldCompanion {
    fn start(mac: &Mac) -> Self {
        let script = mac.tmp.path().join("old").join(ids::BINARY_NAME);
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        executable(&script, &claimer(&mac.paths, "2.5.9 old", 0.0, false));
        let child = Command::new(&script).stdin(Stdio::null()).spawn().unwrap();
        assert!(crate::desktop::within(100, || {
            crate::desktop::companion_alive(&mac.paths)
        }));
        OldCompanion(child)
    }
}

impl Drop for OldCompanion {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A perl companion stand-in: after `delay` s, stop the holder `companion.pid` names (when `take_over`), take
/// `companion.lock` and write `companion.pid` as `<pid> <stamp>`, then stay up to 20 s.
fn claimer(paths: &StatePaths, stamp: &str, delay: f64, take_over: bool) -> String {
    let state = paths.root().display();
    let stop = if take_over {
        "if (open my $p, '<', \"$s/companion.pid\") { my ($pid) = split ' ', scalar <$p>; kill 'TERM', $pid if $pid; }"
    } else {
        ""
    };
    format!(
        "#!/usr/bin/perl\nuse Fcntl qw(:flock);\nmy $s = '{state}';\nselect(undef, undef, undef, {delay});\n{stop}\n\
         open my $l, '>>', \"$s/companion.lock\" or die;\nflock($l, LOCK_EX) or die;\n\
         open my $o, '>', \"$s/companion.pid.t\" or die;\nprint $o \"$$ {stamp}\\n\";\nclose $o;\n\
         rename \"$s/companion.pid.t\", \"$s/companion.pid\" or die;\nsleep 20;\n"
    )
}

/// A stand-in `open`: logs the version of the app it opens, runs `first` on its first call, then starts the
/// app's `nomo-desktop` in the background.
fn stand_in_open(mac: &Mac, first: &str) -> (Checks, PathBuf) {
    let log = mac.tmp.path().join("opened");
    let open = mac.tmp.path().join("open");
    executable(
        &open,
        &format!(
            "#!/bin/sh\nfor a; do app=$a; done\n\
             /usr/bin/sed -n 's:.*<string>\\([0-9][0-9.]*\\)</string>.*:\\1:p' \"$app/Contents/Info.plist\" >> '{log}'\n\
             if [ \"$(wc -l < '{log}')\" -eq 1 ]; then {first}\nfi\n\
             \"$app/Contents/MacOS/nomo-desktop\" </dev/null >/dev/null 2>&1 &\nexit 0\n",
            log = log.display()
        ),
    );
    (
        Checks {
            open: open.to_string_lossy().into_owned(),
            ..test_checks()
        },
        log,
    )
}

fn opened(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The new app does not come up (its `open` fails after the old companion was already stopped): the old app is
/// swapped back and opened again. When the old companion still runs, nothing is opened.
#[test]
fn a_new_app_that_never_comes_up_is_swapped_back_and_the_old_one_reopened() {
    let mac = mac("macapp-rollback");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let _old = OldCompanion::start(&mac);
    let state = mac.paths.root().display().to_string();
    let (checks, log) = stand_in_open(
        &mac,
        &format!("kill $(cut -d' ' -f1 '{state}/companion.pid'); exit 1"),
    );
    let ran = mac.apply_starting(&zip, &m, &checks, false);
    assert!(
        matches!(
            ran,
            Err(ApplyError::DesktopNotUp {
                roll_back: None,
                ..
            })
        ),
        "{ran:?}"
    );
    mac.assert_untouched();
    assert_eq!(
        opened(&log),
        ["2.5.10", "2.5.9"],
        "the old app opened again"
    );
    // The old companion still holds the slot: the old app is back, and nothing more is opened.
    let mac = self::mac("macapp-rollback-kept");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let _old = OldCompanion::start(&mac);
    let (checks, log) = stand_in_open(&mac, "exit 1");
    assert!(matches!(
        mac.apply_starting(&zip, &m, &checks, false),
        Err(ApplyError::DesktopNotUp {
            roll_back: None,
            ..
        })
    ));
    mac.assert_untouched();
    assert_eq!(opened(&log), ["2.5.10"]);
}

/// The review's race: the new companion is still taking over at the health check's deadline and claims the slot
/// after it (having stopped the old one). It is stopped, and waited for, before the swap back; then the old app
/// is opened again, and no companion of the new build is left.
#[test]
fn a_new_companion_that_claims_late_is_stopped_and_the_old_app_reopened() {
    let mac = mac("macapp-late");
    let late = claimer(&mac.paths, "2.5.10 1a2b3c", 0.6, true);
    let (zip, m) = mac.zip_running("gg.nomo.desktop", Some(&late), |_| {});
    let _old = OldCompanion::start(&mac);
    let (checks, log) = stand_in_open(&mac, ":");
    let ran = mac.apply_starting(&zip, &m, &checks, false);
    assert!(
        matches!(
            ran,
            Err(ApplyError::DesktopNotUp {
                roll_back: None,
                ..
            })
        ),
        "{ran:?}"
    );
    mac.assert_untouched();
    assert_eq!(opened(&log), ["2.5.10", "2.5.9"]);
    let left = ownership::read_pidfile(&mac.paths.companion_pid()).unwrap();
    assert_eq!(left.version.as_deref(), Some("2.5.10"), "it did claim");
    assert!(
        !crate::desktop::is_live_companion(left.pid),
        "and was stopped"
    );
    assert!(!crate::desktop::companion_alive(&mac.paths));
}

#[test]
fn only_an_app_this_account_owns_in_a_folder_it_can_write_is_replaced() {
    use std::os::unix::fs::PermissionsExt as _;
    let mac = mac("macapp-writable");
    assert!(can_replace(&mac.bundle));
    let parent = mac.bundle.parent().unwrap();
    // A folder this account cannot write (as /Applications for a standard user).
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(!can_replace(&mac.bundle));
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A bundle it cannot write.
    std::fs::set_permissions(&mac.bundle, std::fs::Permissions::from_mode(0o555)).unwrap();
    assert!(!can_replace(&mac.bundle));
    std::fs::set_permissions(&mac.bundle, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A link to an app elsewhere, and no app at all.
    let link = mac.tmp.path().join("Linked.app");
    std::os::unix::fs::symlink(&mac.bundle, &link).unwrap();
    assert!(!can_replace(&link));
    assert!(!can_replace(&mac.tmp.path().join("Gone.app")));
    // A bundle owned by root (one another account installed): not this account's. Read-only, nothing written.
    if rustix::process::geteuid().as_raw() != 0 {
        assert!(!can_replace(Path::new(
            "/System/Applications/Calculator.app"
        )));
    }
}

#[test]
fn the_bundle_version_comes_from_its_info_plist() {
    let mac = mac("macapp-version");
    assert_eq!(bundle_version(&mac.bundle), Version::parse("2.5.9"));
    let plist = mac.bundle.join("Contents").join("Info.plist");
    for (text, want) in [
        (
            "<key>CFBundleShortVersionString</key>\n  <string>2.10.0</string>",
            Version::parse("2.10.0"),
        ),
        (
            "<key>CFBundleShortVersionString</key><string>2.5.9-dev</string>",
            None,
        ),
        ("<key>CFBundleVersion</key><string>2.5.9</string>", None),
        ("bplist00", None),
    ] {
        std::fs::write(&plist, text).unwrap();
        assert_eq!(bundle_version(&mac.bundle), want, "{text}");
    }
    assert_eq!(bundle_version(&mac.tmp.path().join("Gone.app")), None);
}

/// `nomo update`'s app (this test runs from no bundle, so the two folders decide): `~/Applications` first, then
/// `/Applications`, and only a copy of Nomo's. Another app at `/Applications/Nomo.app` (the iPhone app on an
/// Apple silicon Mac) is not the installed app.
#[test]
fn the_installed_bundle_is_only_ever_nomos() {
    let dir = TestDir::new("macapp-installed-bundle");
    let home = dir.path().join("home");
    let system = dir.path().join("sys");
    let env = |k: &str| match k {
        "HOME" => Some(home.to_string_lossy().into_owned()),
        "NOMO_TEST_SYSTEM_APPS" => Some(system.to_string_lossy().into_owned()),
        _ => None,
    };
    assert_eq!(installed_bundle(&env), None);
    let other = stand_in_app(&system, "2.5.6", "gg.nomo.ios");
    assert_eq!(
        installed_bundle(&env),
        None,
        "another app is not installed Nomo"
    );
    std::fs::remove_dir_all(&other).unwrap();
    let ours = stand_in_app(&system, "2.5.8", ids::BUNDLE_ID);
    assert_eq!(installed_bundle(&env), Some(ours));
    let user = stand_in_app(&home.join("Applications"), "2.5.8", ids::BUNDLE_ID);
    assert_eq!(installed_bundle(&env), Some(user.clone()));
    // Another app in ~/Applications does not hide Nomo's in /Applications.
    std::fs::remove_dir_all(&user).unwrap();
    stand_in_app(&home.join("Applications"), "1.0", "com.example.other");
    assert_eq!(
        installed_bundle(&env),
        Some(system.join(ids::MACOS_APP_BUNDLE))
    );
}

#[test]
fn only_an_installed_bundles_own_engine_names_its_bundle() {
    let named = |p: &str| bundle_of(Path::new(p));
    assert_eq!(
        named("/Applications/Nomo.app/Contents/MacOS/nomo"),
        Some(PathBuf::from("/Applications/Nomo.app"))
    );
    assert_eq!(
        named("/Users/me/Applications/Renamed.app/Contents/MacOS/nomo"),
        Some(PathBuf::from("/Users/me/Applications/Renamed.app"))
    );
    for not in [
        "/Volumes/Nomo/Nomo.app/Contents/MacOS/nomo",
        "/private/var/folders/x/AppTranslocation/y/d/Nomo.app/Contents/MacOS/nomo",
        "/Users/me/.nomo/plugin/bin/nomo-darwin",
        "/Applications/Nomo.app/Contents/MacOS/nomo-desktop",
        "/Applications/Nomo.app/Contents/Resources/nomo",
        "/Applications/Nomo/Contents/MacOS/nomo",
    ] {
        assert_eq!(named(not), None, "{not}");
    }
}

/// The swap back failing (here: the work folder made unwritable while the new app was being opened) never deletes
/// the old app, which may be the only good copy: it stays in the kept work folder, and the error says where.
#[test]
fn a_failed_swap_back_keeps_the_old_app() {
    use std::os::unix::fs::PermissionsExt as _;
    let mac = mac("macapp-rollback-fails");
    let (zip, m) = mac.zip("gg.nomo.desktop", |_| {});
    let _old = OldCompanion::start(&mac);
    let (checks, _log) = stand_in_open(
        &mac,
        "chmod 555 \"$(dirname \"$app\")\"/'.Nomo.app.'*'.tmp'; exit 1",
    );
    let ran = mac.apply_starting(&zip, &m, &checks, false);
    let parent = mac.bundle.parent().unwrap().to_owned();
    let work = parent.join(format!(
        ".{}.{}.tmp",
        ids::MACOS_APP_BUNDLE,
        std::process::id()
    ));
    let kept = work.join(mac_bundle::OLD_APP);
    let _ = std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700));
    let Err(ApplyError::DesktopNotUp {
        roll_back: Some(why),
        ..
    }) = ran
    else {
        panic!("{ran:?}");
    };
    assert!(
        why.contains(&format!(
            "the new app stays, and the previous app is at {} until Nomo next changes the app",
            kept.display()
        )),
        "{why}"
    );
    assert_eq!(
        bundle_version(&kept),
        Version::parse("2.5.9"),
        "kept: {why}"
    );
    assert_eq!(bundle_version(&mac.bundle), Version::parse("2.5.10"));
    // As the message says: the next run, with an app at the path, deletes the kept folder.
    recover(&mac.bundle);
    assert_eq!(mac.installed(), (Version::parse("2.5.10"), Vec::new()));
}

/// After a two-rename swap that left the old app parked as `<app>.<pid>.swap`, it moves into the work folder, so
/// a swap back (which parks under that very name) cannot collide with it.
#[test]
fn a_parked_old_app_moves_into_the_work_folder() {
    let mac = mac("macapp-take-in");
    let mut work = Work::new(&mac.bundle).unwrap();
    let mut parked = mac.bundle.clone().into_os_string();
    parked.push(format!(".{}.swap", std::process::id()));
    let parked = PathBuf::from(parked);
    std::fs::rename(&mac.bundle, &parked).unwrap();
    let old = work.take_in(parked.clone());
    assert_eq!(old, work.dir.join(mac_bundle::OLD_APP));
    assert!(!parked.exists());
    assert_eq!(bundle_version(&old), Version::parse("2.5.9"));
    assert!(work.also.is_none());
    // Already there: left as it is.
    assert_eq!(work.take_in(old.clone()), old);
    // The exchange's case: the old app where the new one was unpacked moves to `old.app` too, the name the next
    // run's `recover` reads as "the forward swap finished".
    drop(work);
    let mut work = Work::new(&mac.bundle).unwrap();
    let unpacked = stand_in_app(&work.dir.join("new"), "2.5.10", "gg.nomo.desktop");
    let old = work.take_in(unpacked.clone());
    assert_eq!(old, work.dir.join(mac_bundle::OLD_APP));
    assert!(!unpacked.exists() && work.also.is_none());
}
