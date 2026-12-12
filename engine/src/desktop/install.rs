//! The one install location on Windows (NOM-328): `%LOCALAPPDATA%\Programs\Nomo Desktop` holds `nomo.exe`
//! and `nomo-desktop.exe`, and the helper only ever runs from there.
//!
//! Why a copy and not the plugin's own file: Windows cannot overwrite or delete a running `.exe`, and the
//! helper runs for days. The plugin folder is replaced on every update (`~/.nomo` by a pull or a download,
//! Claude Code's cache by a new version folder), which would fail, or delete the file the helper runs from.
//! The Run key (`bin/nomo-desktop/run_key.rs`) points at the companion here, so its path never changes.
//!
//! Update-safe: Windows CAN rename a running `.exe` within its folder (the loader opens it with delete
//! sharing), so a file in use is renamed aside to `<name>.old-<pid>-<nanos>` and the new copy put in its
//! place. Old copies are deleted whenever nothing runs them any more: at each install and each start of the
//! installed Nomo Desktop (one in use stays until the next). The same code runs on Unix only in tests.

use std::io;
use std::path::{Path, PathBuf};

use super::ids;
use crate::base::fsx::{retry_while_in_use, retry_while_shared};

/// What is installed, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// `%LOCALAPPDATA%\Programs\Nomo Desktop`.
    pub dir: PathBuf,
    /// `<dir>\nomo.exe`: the engine, which the companion finds beside itself ([`super::engine_beside`]).
    pub engine: PathBuf,
    /// `<dir>\nomo-desktop.exe`: the companion, the program the Run key starts.
    pub companion: PathBuf,
}

impl Installed {
    /// The two file paths in `dir` (nothing is read or checked).
    pub fn at(dir: &Path) -> Self {
        let exe = |name: &str| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        Installed {
            dir: dir.to_owned(),
            engine: exe(ids::ENGINE_BINARY),
            companion: exe(ids::BINARY_NAME),
        }
    }
}

/// `%LOCALAPPDATA%\Programs\Nomo Desktop` ([`ids::WINDOWS_INSTALL_DIR`]). `None` when `LOCALAPPDATA` is unset or
/// not absolute (a relative value would resolve against whatever folder the caller runs in).
#[cfg(windows)]
pub fn windows_install_dir(env: &impl crate::base::paths::EnvLookup) -> Option<PathBuf> {
    let base = PathBuf::from(env("LOCALAPPDATA").filter(|v| !v.is_empty())?);
    base.is_absolute()
        .then(|| base.join(ids::WINDOWS_INSTALL_DIR))
}

/// The installed copy, when both files are there.
#[cfg(windows)]
pub fn installed(env: &impl crate::base::paths::EnvLookup) -> Option<Installed> {
    let installed = Installed::at(&windows_install_dir(env)?);
    (installed.engine.is_file() && installed.companion.is_file()).then_some(installed)
}

/// Install `engine_src` (a `nomo.exe`) and `companion_src` (a `nomo-desktop.exe`) of THIS build (the caller's
/// own executable and the companion shipped beside it) into `dir` under their fixed names, making `dir` if
/// needed, and record this build's stamp beside them ([`is_this_build`]). A file whose bytes are already the same is left alone (a second `nomo setup`
/// renames nothing); a different one is replaced even while it runs (see the module comment). Then every old
/// copy nothing runs any more is deleted. Running processes keep running their old copy: the caller starts
/// the new companion ([`start_companion`]), which takes over from an older one and replaces an older helper.
///
/// # Errors
///
/// The first copy or rename that failed. A failed replace puts the old file back, so the folder always holds
/// a complete pair (one may then be the old version).
pub fn install(dir: &Path, engine_src: &Path, companion_src: &Path) -> io::Result<Installed> {
    install_checked(
        dir,
        Source::unchecked(engine_src),
        Source::unchecked(companion_src),
    )
}

/// A file to install, and the SHA-256 (lowercase hex) its copy in the install folder must have.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub path: &'a Path,
    /// `None`: not checked (a developer's build, the tests). `nomo setup` passes what the npx bootstrap checked
    /// its download against (NOM-331).
    pub sha256: Option<&'a str>,
}

impl<'a> Source<'a> {
    pub const fn unchecked(path: &'a Path) -> Self {
        Source { path, sha256: None }
    }
}

/// [`install`], with each copy checked against its [`Source::sha256`] INSIDE the install folder, after the copy
/// and before it is renamed in: the source folder is not trusted to still hold what was checked (a file swapped
/// after the bootstrap's check is refused, not installed). A file already in place with that hash is kept.
///
/// # Errors
///
/// As [`install`], and `InvalidData` for a copy whose hash is not the one asked for (it is removed, and the
/// folder keeps its old pair).
pub fn install_checked(
    dir: &Path,
    engine: Source<'_>,
    companion: Source<'_>,
) -> io::Result<Installed> {
    let stamp = this_build();
    install_staged(dir, engine, companion, &stamp)?.commit(&stamp)
}

/// The first half of an install: both files in place, with the files they replaced still kept aside, so the
/// caller can check that the new pair runs, then [`Staged::commit`] (which writes `stamp`) or
/// [`Staged::roll_back`]. `stamp`: `<version> <build stamp>` of the build being installed, which is not always
/// the build doing the copy (the downloading self-updater installs a newer one).
///
/// The old stamp stays until the commit, so a pair half replaced reads as the OLD build, which the next
/// install replaces; only when it already names the build being installed is it removed first, so a pair half
/// replaced never reads as that build. A failure part way puts back everything already replaced: the folder
/// then holds exactly its old pair under its old stamp.
///
/// # Errors
///
/// As [`install_checked`]; a roll-back that failed too is named in the message.
pub fn install_staged(
    dir: &Path,
    engine: Source<'_>,
    companion: Source<'_>,
    stamp: &str,
) -> io::Result<Staged> {
    std::fs::create_dir_all(dir).map_err(|e| failed("making the install folder", &e, false))?;
    let old_stamp = installed_build(dir);
    if old_stamp.as_deref() == Some(stamp) {
        match std::fs::remove_file(dir.join(STAMP_FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(failed(&format!("removing the old {STAMP_FILE}"), &e, false));
            }
            _ => {}
        }
    }
    let mut staged = Staged {
        installed: Installed::at(dir),
        replaced: Vec::new(),
        old_stamp,
    };
    for which in [Which::Engine, Which::Companion] {
        let (src, dest) = match which {
            Which::Engine => (engine, &staged.installed.engine),
            Which::Companion => (companion, &staged.installed.companion),
        };
        match place(src, dest) {
            Ok(Placed::Unchanged) => {}
            Ok(Placed::Replaced(aside)) => staged.replaced.push((which, aside)),
            Err(e) => {
                return Err(match staged.roll_back() {
                    Ok(()) => e,
                    Err(back) => with_roll_back(&e, &back),
                });
            }
        }
    }
    Ok(staged)
}

/// One of the pair.
#[derive(Debug, Clone, Copy)]
enum Which {
    Engine,
    Companion,
}

/// A [`install_staged`] pair, not yet committed.
#[derive(Debug)]
#[must_use = "commit it, or roll it back"]
pub struct Staged {
    pub installed: Installed,
    /// Each file replaced, and where its old copy was renamed (`None`: there was none).
    replaced: Vec<(Which, Option<PathBuf>)>,
    /// The stamp before the install.
    old_stamp: Option<String>,
}

impl Staged {
    fn path(&self, which: Which) -> &Path {
        match which {
            Which::Engine => &self.installed.engine,
            Which::Companion => &self.installed.companion,
        }
    }

    /// Keep the new pair: write `stamp`, then delete every old copy nothing runs any more (one in use stays
    /// until the next install or Nomo Desktop start).
    ///
    /// # Errors
    ///
    /// The stamp could not be written: the old pair is put back (and a failed roll-back named).
    pub fn commit(mut self, stamp: &str) -> io::Result<Installed> {
        if let Err(e) = crate::base::fsx::atomic_write(
            &self.installed.dir.join(STAMP_FILE),
            stamp.as_bytes(),
            None,
        ) {
            let e = failed(&format!("writing {STAMP_FILE}"), &e, false);
            return Err(match self.roll_back() {
                Ok(()) => e,
                Err(back) => with_roll_back(&e, &back),
            });
        }
        prune_old_copies(&self.installed.dir);
        Ok(self.installed)
    }

    /// Put the old pair and its stamp back (the stamp is removed instead when a file could not be put back). Each new file is renamed aside (one may be running: Windows allows
    /// the rename) to an `.old-…` name, which a later install prunes, then its old copy renamed back in; when
    /// that fails the new file goes back in its place, so the folder is never left without it (as [`place`]).
    ///
    /// # Errors
    ///
    /// Every file that could not be put back, by name (the others are still done); "MISSING" when even the new
    /// file could not go back (the folder then lacks it until the next install).
    pub fn roll_back(&mut self) -> io::Result<()> {
        let rename = |from: &Path, to: &Path| retry_while_in_use(|| std::fs::rename(from, to));
        let mut failed = Vec::new();
        let replaced = std::mem::take(&mut self.replaced);
        for (which, old) in replaced.into_iter().rev() {
            let dest = self.path(which);
            let name = dest
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let bad = aside_name(dest);
            if let Err(e) = rename(dest, &bad) {
                failed.push(format!("{name}: the new copy stays ({e})"));
                continue;
            }
            // There was none before: the new one stays aside, for the prune.
            let Some(old) = old else { continue };
            if let Err(e) = rename(&old, dest) {
                failed.push(match rename(&bad, dest) {
                    Ok(()) => format!("{name}: the new copy stays ({e})"),
                    Err(again) => format!("{name}: MISSING ({e}; {again})"),
                });
            }
        }
        let stamp = self.installed.dir.join(STAMP_FILE);
        // A file not put back: the folder holds a mixed pair, which no stamp may name. Without one it waits for
        // `nomo setup` or a retry of the build that tried (`update::decide`).
        let restored = match (&self.old_stamp, failed.is_empty()) {
            (Some(old), true) => crate::base::fsx::atomic_write(&stamp, old.as_bytes(), None),
            (None, true) => Ok(()),
            (_, false) => match std::fs::remove_file(&stamp) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        };
        if let Err(e) = restored {
            failed.push(format!("{STAMP_FILE}: {e}"));
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "putting the old pair back failed: {}",
                failed.join("; ")
            )))
        }
    }
}

/// `build-stamp` in the install folder: `<version> <build stamp>` of the build installed there.
pub(crate) const STAMP_FILE: &str = "build-stamp";

/// Is `name` a file an install puts in the folder: the two programs, the stamp and an update's count of its
/// tries (`desktop::update`), or what they leave behind
/// (a renamed-aside `.old-…` copy, a cut-off `.new` copy, an `atomic_write` temp `.<pid>.<seq>.tmp`)?
/// `uninstall` removes these and nothing else (NOM-331).
pub fn is_ours(name: &str) -> bool {
    let exe = std::env::consts::EXE_SUFFIX;
    let own = [
        format!("{}{exe}", ids::ENGINE_BINARY),
        format!("{}{exe}", ids::BINARY_NAME),
        STAMP_FILE.to_owned(),
        super::update::TRIED_FILE.to_owned(),
    ];
    own.iter().any(|own| {
        name.strip_prefix(own.as_str()).is_some_and(|rest| {
            rest.is_empty()
                || rest == NEW_MARK
                || rest.starts_with(OLD_MARK)
                || (rest.starts_with('.')
                    && Path::new(rest)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp")))
        })
    })
}

/// This build: `<version> <build stamp>` (`base::version`).
pub(crate) fn this_build() -> String {
    use crate::base::version::{BUILD_STAMP, PLUGIN_VERSION};
    format!("{PLUGIN_VERSION} {BUILD_STAMP}")
}

/// Does `dir` hold THIS build (its stamp file says so)? One read of a few bytes, never the executables: the
/// hook path asks it before it starts a helper (`ownership::helper_program`), and `pair` before it starts the
/// companion. A missing or unreadable stamp is another build.
pub fn is_this_build(dir: &Path) -> bool {
    installed_build(dir).is_some_and(|t| t == this_build())
}

/// The build `dir` holds, by its stamp (`<version> <build stamp>`, trimmed): `None` when missing or
/// unreadable. One read of a few bytes.
pub fn installed_build(dir: &Path) -> Option<String> {
    crate::base::fsx::read_limited(&dir.join(STAMP_FILE), 128)
        .ok()
        .map(|t| t.trim().to_owned())
}

/// Start the companion (a GUI program: no window, no console), detached. A second companion exits at once, and
/// a newer one takes over from an older one (`claim_companion`), so calling this when one runs is fine.
///
/// # Errors
///
/// The spawn's I/O error.
pub fn start_companion(companion: &Path) -> io::Result<()> {
    crate::helper::ownership::spawn_detached(companion, &[]).map(drop)
}

/// How many times [`start_companion_checked`] looks for the lock, [`super::SETTLE_POLL`] apart: ~5 s, room for
/// an antivirus to check a fresh `.exe` on its first start.
pub(crate) const START_TRIES: u32 = 100;

/// [`start_companion`], then whether a Nomo Desktop holds its lock within ~5 s (the one just started, or an
/// older one still handing over to it), so the caller says only what is true.
///
/// # Errors
///
/// The spawn's I/O error.
pub fn start_companion_checked(
    companion: &Path,
    paths: &crate::base::paths::StatePaths,
) -> io::Result<bool> {
    start_companion(companion)?;
    Ok(super::within(START_TRIES, || super::companion_alive(paths)))
}

/// The override for an account that always runs as administrator: `NOMO_ALLOW_ELEVATED=1`.
pub const ALLOW_ELEVATED_VAR: &str = "NOMO_ALLOW_ELEVATED";

/// What `reset` and `pair` say when they do not start Nomo Desktop from an elevated terminal.
pub const NOT_STARTED_ELEVATED: &str = "Nomo Desktop was not started: this terminal runs as Administrator, where \
     Nomo Desktop and the helper would run elevated. Run reset (or pair) from a normal terminal to start Nomo \
     Desktop (or, if this account always runs as administrator, set NOMO_ALLOW_ELEVATED=1).";

/// Would this process start Nomo Desktop and the helper elevated, where a normal terminal could have started
/// them unelevated, with no override? A normal `uninstall` can then neither see nor stop them. `elevated`: our
/// own token is elevated (an administrator's full token, or SYSTEM's).
/// `enable_lua`: the UAC policy (`Some(0)`: UAC off, every administrator always runs elevated, there is no
/// normal terminal to ask for). `over_ssh`: an administrator signed in over SSH always gets an elevated token
/// (the owner's test PC), so there is none there either. `allowed`: [`ALLOW_ELEVATED_VAR`], for the other
/// sessions that are always elevated: the built-in Administrator (RID 500, Admin Approval Mode off by
/// default: EC2, Azure, Windows Server) and Windows Remote Management (PowerShell remoting), which this probe cannot tell apart.
#[cfg(any(windows, test))]
pub fn refuses_elevated(
    elevated: bool,
    enable_lua: Option<u32>,
    over_ssh: bool,
    allowed: bool,
) -> bool {
    elevated && enable_lua != Some(0) && !over_ssh && !allowed
}

/// [`refuses_elevated`] on this computer, with no shell: our own token's elevation (`base::procs`, the audited
/// token read, which opens nothing) and one read-only registry open through winreg for the UAC policy. Never a
/// write-access open of `HKLM\SOFTWARE` (the probe before the AV audit of 2026-12-12: behaviour engines score it,
/// and it ran at every setup, pair, reset, desktop update and daily update check). A token that cannot be read
/// counts as not elevated, as a refused open did. Setup refuses then; `reset` and `pair` start no Nomo Desktop.
#[cfg(windows)]
pub fn starts_elevated(env: &impl crate::base::paths::EnvLookup) -> bool {
    use winreg::RegKey;
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE};
    let elevated = crate::base::procs::own_token_elevated().unwrap_or(false);
    let enable_lua = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            KEY_QUERY_VALUE,
        )
        .and_then(|k| k.get_value::<u32, _>("EnableLUA"))
        .ok();
    let over_ssh = env("SSH_CONNECTION").is_some() || env("SSH_CLIENT").is_some();
    let allowed = env(ALLOW_ELEVATED_VAR).as_deref() == Some("1");
    refuses_elevated(elevated, enable_lua, over_ssh, allowed)
}

/// Nothing runs elevated off Windows in this sense (the companion is started there by the app or `launchd`).
#[cfg(not(windows))]
pub fn starts_elevated(_env: &impl crate::base::paths::EnvLookup) -> bool {
    false
}

/// The rename-aside suffix: `<name>.old-<pid>-<nanos>`, unique across processes and calls.
const OLD_MARK: &str = ".old-";
/// The copy being written: `<name>.new`, renamed into place once whole.
const NEW_MARK: &str = ".new";

/// What [`place`] did.
enum Placed {
    /// `dest` already held the file.
    Unchanged,
    /// The copy is in; the old `dest` was renamed here (`None`: there was none).
    Replaced(Option<PathBuf>),
}

/// `<dest>.old-<pid>-<nanos>`: a rename-aside name no other process or call uses.
fn aside_name(dest: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut old = dest.as_os_str().to_owned();
    old.push(format!("{OLD_MARK}{}-{nanos}", std::process::id()));
    PathBuf::from(old)
}

/// What an install that failed with `ACCESS_DENIED` writing one of the programs adds on Windows: on the owner's PC
/// (2026-12-13) it was the antivirus refusing the copy, which took an hour to find from the bare error.
const ACCESS_DENIED_HINT: &str =
    ". An antivirus may be blocking Nomo's files. Check its notifications.";

/// `e` with the install `step` that failed in front (`copying nomo.exe into place as nomo.exe.new: Access is
/// denied. (os error 5)`), its kind kept and its OS code in the text. `exe`: the step writes one of the programs,
/// where `ACCESS_DENIED` on Windows gets [`ACCESS_DENIED_HINT`].
fn failed(step: &str, e: &io::Error, exe: bool) -> io::Error {
    io::Error::new(e.kind(), format!("{step}: {e}{}", hint(e, exe)))
}

/// `e`, then the roll-back that failed after it, with `e`'s [`ACCESS_DENIED_HINT`] (if any) moved to the very end.
fn with_roll_back(e: &io::Error, back: &io::Error) -> io::Error {
    let e_text = e.to_string();
    let (text, hint) = e_text
        .strip_suffix(ACCESS_DENIED_HINT)
        .map_or((e_text.as_str(), ""), |text| (text, ACCESS_DENIED_HINT));
    io::Error::new(e.kind(), format!("{text}; {back}{hint}"))
}

/// [`ACCESS_DENIED_HINT`] for `e` when it applies (see [`failed`]), else nothing.
fn hint(e: &io::Error, exe: bool) -> &'static str {
    if exe && cfg!(windows) && e.raw_os_error() == Some(5) {
        ACCESS_DENIED_HINT
    } else {
        ""
    }
}

/// Put `src` at `dest`: copy to `<dest>.new`, check it ([`Source::sha256`]), rename the current `dest` aside,
/// rename the copy in. Each error names its step and file ([`failed`]).
fn place(src: Source<'_>, dest: &Path) -> io::Result<Placed> {
    let name = dest
        .file_name()
        .unwrap_or(dest.as_os_str())
        .to_string_lossy();
    let in_place = match src.sha256 {
        // Checked: only the copy in the folder counts, never the source being "the same" as it.
        Some(want) => has_sha256(dest, want),
        None => same_bytes(src.path, dest).map_err(|e| {
            failed(
                &format!("comparing {name} with the copy already installed"),
                &e,
                false,
            )
        })?,
    };
    if in_place {
        return Ok(Placed::Unchanged);
    }
    let mut new = dest.as_os_str().to_owned();
    new.push(NEW_MARK);
    let new = PathBuf::from(new);
    // Tried again while a scanner holds the fresh `.new`, but never after an `ACCESS_DENIED`: on a copy that is
    // the antivirus refusing it, and each try is another notification.
    if let Err(e) = retry_while_shared(|| std::fs::copy(src.path, &new)) {
        // A copy that failed part way (a full disk) leaves no half file behind.
        let _ = std::fs::remove_file(&new);
        return Err(failed(
            &format!("copying {name} into place as {name}{NEW_MARK}"),
            &e,
            true,
        ));
    }
    if let Some(want) = src.sha256
        && !has_sha256(&new, want)
    {
        let _ = std::fs::remove_file(&new);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is not the file that was checked (its SHA-256 is not {want}); nothing was replaced",
                src.path.display()
            ),
        ));
    }
    let aside = dest.exists().then(|| aside_name(dest));
    // Each rename tried again while a scanner holds the file (Defender reads a fresh `.exe` for a moment).
    let rename = |from: &Path, to: &Path| retry_while_in_use(|| std::fs::rename(from, to));
    if let Some(aside) = &aside
        && let Err(e) = rename(dest, aside)
    {
        let _ = std::fs::remove_file(&new);
        return Err(failed(&format!("moving the old {name} aside"), &e, true));
    }
    if let Err(e) = rename(&new, dest) {
        let _ = std::fs::remove_file(&new);
        let step = format!("putting the new {name} in place");
        // Never leave the folder without this file: the old one goes back. When even that fails the error
        // says so, for the caller's trace: the folder then lacks `dest` until the next install.
        if let Some(aside) = &aside
            && let Err(restore) = rename(aside, dest)
        {
            return Err(io::Error::new(
                e.kind(),
                format!(
                    "{step}: {e}; the old copy could not be put back either: {restore}{}",
                    hint(&e, true)
                ),
            ));
        }
        return Err(failed(&step, &e, true));
    }
    Ok(Placed::Replaced(aside))
}

/// Is `file`'s SHA-256 `want` (hex, either case)? A file that cannot be read is not. Whole file in memory, as
/// [`same_bytes`]: ~10 MB, once per `nomo setup`.
fn has_sha256(file: &Path, want: &str) -> bool {
    std::fs::read(file).is_ok_and(|bytes| {
        crate::crypto::hex(&crate::crypto::kdf::sha256(&bytes)).eq_ignore_ascii_case(want)
    })
}

/// Are `a` and `b` the same bytes? A missing `b` is not. Whole files in memory: two engines of ~10 MB, once
/// per `nomo setup`, and only when their sizes match.
fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let Ok(b_meta) = std::fs::metadata(b) else {
        return Ok(false);
    };
    if std::fs::metadata(a)?.len() != b_meta.len() {
        return Ok(false);
    }
    Ok(std::fs::read(a)? == std::fs::read(b)?)
}

/// Written in the last minute (or its time cannot be read: then left alone too).
fn recently_written(entry: &std::fs::DirEntry) -> bool {
    entry
        .metadata()
        .and_then(|m| m.modified())
        // A time in the future (`elapsed` fails) counts as recent.
        .map_or(true, |at| {
            at.elapsed()
                .map_or(true, |age| age < std::time::Duration::from_secs(60))
        })
}

/// Delete every renamed-aside copy of ours in `dir` ([`is_ours`]: never a file of the user's that merely has
/// such a suffix). Runs at each install and when the installed Nomo Desktop starts
/// (`update::prune_old_copies_at_start`): the
/// install's own prune comes moments after the rename, while the old pair still runs from its copies, so those
/// go at the companion's next start. One that still runs cannot be deleted on Windows; the failure is silent and
/// the copy waits for the next start or install. Never a delete-at-reboot (`MoveFileEx`): one plain `read_dir`.
pub(super) fn prune_old_copies(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| is_ours(n)) else {
            continue;
        };
        // Old copies, and a `.new` an install that was cut off left behind (not one written in the last
        // minute: another install may be copying it right now).
        if name.contains(OLD_MARK) || (name.ends_with(NEW_MARK) && !recently_written(&entry)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn install_places_both_files_and_replaces_only_what_changed() {
        let tmp = TestDir::new("install");
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let (engine, companion) = (src.join("e"), src.join("c"));
        write(&engine, "engine v1");
        write(&companion, "companion v1");
        let dir = tmp.path().join("Programs").join("Nomo Desktop");

        let got = install(&dir, &engine, &companion).unwrap();
        assert_eq!(got, Installed::at(&dir));
        assert_eq!(std::fs::read_to_string(&got.engine).unwrap(), "engine v1");
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v1"
        );
        let first = names(&dir);
        assert_eq!(first.len(), 3, "the pair and its build stamp: {first:?}");
        assert!(is_this_build(&dir));

        // The same bytes again: nothing renamed or rewritten (an old stamp survives), nothing left behind.
        let old_stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let stamp = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&got.engine)
            .unwrap()
            .set_modified(old_stamp)
            .unwrap();
        install(&dir, &engine, &companion).unwrap();
        assert_eq!(names(&dir), first);
        assert_eq!(
            stamp(&got.engine),
            old_stamp,
            "an unchanged file was replaced"
        );

        // A new engine: replaced; the old copy is pruned (nothing runs it here).
        write(&engine, "engine v2!");
        install(&dir, &engine, &companion).unwrap();
        assert_eq!(std::fs::read_to_string(&got.engine).unwrap(), "engine v2!");
        assert_eq!(names(&dir), first, "an unused old copy is pruned");
    }

    #[test]
    fn an_old_copy_left_by_an_earlier_install_is_pruned() {
        let tmp = TestDir::new("install-prune");
        let src = tmp.path().join("e");
        write(&src, "x");
        let dir = tmp.path().join("d");
        // The pair already in place, so the install below copies nothing and only the prune can remove these.
        install(&dir, &src, &src).unwrap();
        let exe = std::env::consts::EXE_SUFFIX;
        let stale = dir.join(format!("nomo{exe}.old-1-2"));
        write(&stale, "old");
        let half = dir.join(format!("nomo{exe}.new"));
        write(&half, "cut off");
        std::fs::File::options()
            .write(true)
            .open(&half)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
            .unwrap();
        let busy = dir.join(format!("nomo-desktop{exe}.new"));
        write(&busy, "another install is copying this right now");
        // The user's own files with the same suffixes: not Nomo's names, never touched.
        let theirs = [
            dir.join(format!("notes{exe}.old-1-2")),
            dir.join("report.old-draft"),
            dir.join(format!("other{exe}.new")),
        ];
        for file in &theirs {
            write(file, "mine");
            std::fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
                .unwrap();
        }
        install(&dir, &src, &src).unwrap();
        assert!(!stale.exists());
        assert!(
            !half.exists(),
            "a half copy from a cut-off install is pruned too"
        );
        assert!(busy.exists(), "a copy written moments ago is left alone");
        for file in &theirs {
            assert!(file.exists(), "{} is the user's", file.display());
        }
    }

    /// NOM-331: each copy is checked against the hash asked for in the install folder itself. A source swapped
    /// after it was checked is refused and the old pair stays; a copy already in place with that hash is kept,
    /// and one in place with the same bytes as the source but another hash is replaced, never trusted.
    #[test]
    fn a_checked_install_refuses_a_copy_whose_hash_is_not_the_one_asked_for() {
        let tmp = TestDir::new("install-checked");
        let (engine, companion) = (tmp.path().join("e"), tmp.path().join("c"));
        write(&engine, "engine v2");
        write(&companion, "companion v2");
        let hash = |text: &str| crate::crypto::hex(&crate::crypto::kdf::sha256(text.as_bytes()));
        let (e2, c2) = (hash("engine v2"), hash("companion v2"));
        let dir = tmp.path().join("Nomo Desktop");
        let checked = |e: &str, c: &str| {
            install_checked(
                &dir,
                Source {
                    path: &engine,
                    sha256: Some(e),
                },
                Source {
                    path: &companion,
                    sha256: Some(c),
                },
            )
        };
        let got = checked(&e2, &c2.to_uppercase()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v2"
        );

        // The bootstrap checked v3, but the source was swapped since: refused, nothing replaced, no half copy.
        write(&companion, "something else");
        let err = checked(&e2, &hash("companion v3")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v2"
        );
        assert!(
            !names(&dir).iter().any(|n| n.ends_with(NEW_MARK)),
            "{:?}",
            names(&dir)
        );

        // The folder already holds the file with the hash asked for: kept, whatever the source holds now.
        assert!(checked(&e2, &c2).is_ok());
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v2"
        );

        // The folder's copy equals the source but not the hash asked for: the source is copied and refused.
        write(&got.companion, "something else");
        assert!(checked(&e2, &c2).is_err());
        let hacked = hash("something else");
        assert!(
            checked(&e2, &hacked).is_ok(),
            "the same bytes with their own hash are fine"
        );
    }

    /// The stamp says which build the folder holds; an install cut off half way leaves none.
    #[test]
    fn the_build_stamp_names_this_build_only_after_a_whole_install() {
        let tmp = TestDir::new("install-stamp");
        let src = tmp.path().join("e");
        write(&src, "x");
        let dir = tmp.path().join("d");
        assert!(!is_this_build(&dir), "nothing installed");
        install(&dir, &src, &src).unwrap();
        assert!(is_this_build(&dir));
        write(&dir.join(STAMP_FILE), "2.5.7 0ld");
        assert!(!is_this_build(&dir), "another build");
        install(&dir, &src, &src).unwrap();
        assert!(is_this_build(&dir));
        // A failed install puts the stamp that was there back: the pair is the old one.
        write(&dir.join(STAMP_FILE), "2.5.7 0ld");
        assert!(install(&dir, &tmp.path().join("missing"), &src).is_err());
        assert_eq!(installed_build(&dir).as_deref(), Some("2.5.7 0ld"));
        assert!(!is_this_build(&dir));
    }

    /// A staged install keeps the old stamp and the old pair aside until it is committed, and the commit writes
    /// the stamp it is given (the build being installed, not the one copying); rolled back, the old pair and its
    /// stamp are back, and the new files wait aside for the next install's prune.
    #[test]
    fn a_staged_install_rolls_back_to_the_old_pair_and_stamp() {
        let tmp = TestDir::new("install-staged");
        let (engine, companion) = (tmp.path().join("e"), tmp.path().join("c"));
        write(&engine, "engine v1");
        write(&companion, "companion v1");
        let dir = tmp.path().join("d");
        install(&dir, &engine, &companion).unwrap();
        write(&dir.join(STAMP_FILE), "2.5.9 one");

        write(&engine, "engine v2");
        write(&companion, "companion v2");
        let src = |path| Source::unchecked(path);
        let mut staged = install_staged(&dir, src(&engine), src(&companion), "2.5.10 two").unwrap();
        assert_eq!(
            installed_build(&dir).as_deref(),
            Some("2.5.9 one"),
            "the old stamp stays until the commit"
        );
        assert_eq!(
            std::fs::read_to_string(&staged.installed.companion).unwrap(),
            "companion v2"
        );
        staged.roll_back().unwrap();
        let got = Installed::at(&dir);
        assert_eq!(std::fs::read_to_string(&got.engine).unwrap(), "engine v1");
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v1"
        );
        assert_eq!(installed_build(&dir).as_deref(), Some("2.5.9 one"));
        assert_eq!(
            names(&dir).len(),
            5,
            "the new pair waits aside: {:?}",
            names(&dir)
        );

        // Committed this time: the stamp stays, every old copy is pruned.
        let staged = install_staged(&dir, src(&engine), src(&companion), "2.5.10 two").unwrap();
        staged.commit("2.5.10 two").unwrap();
        assert_eq!(installed_build(&dir).as_deref(), Some("2.5.10 two"));
        assert_eq!(names(&dir).len(), 3, "{:?}", names(&dir));

        // A roll-back that cannot put the old engine back (its copy aside is gone): the new one stays, and the
        // folder's mixed pair is labelled with no build at all.
        write(&engine, "engine v3");
        write(&companion, "companion v3");
        let mut staged =
            install_staged(&dir, src(&engine), src(&companion), "2.5.11 three").unwrap();
        let aside = format!(
            "{}{OLD_MARK}",
            staged
                .installed
                .engine
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
        );
        for name in names(&dir) {
            if name.starts_with(&aside) {
                std::fs::remove_file(dir.join(name)).unwrap();
            }
        }
        let why = staged.roll_back().unwrap_err().to_string();
        assert!(why.contains("the new copy stays"), "{why}");
        assert_eq!(installed_build(&dir), None, "no stamp names a mixed pair");
        let got = Installed::at(&dir);
        assert_eq!(std::fs::read_to_string(&got.engine).unwrap(), "engine v3");
        assert_eq!(
            std::fs::read_to_string(&got.companion).unwrap(),
            "companion v2"
        );
    }

    /// The point of it all: an engine that RUNS is replaced anyway (Windows cannot overwrite it, only rename
    /// it), its old copy stays while it runs and goes at the first install after it exited.
    #[cfg(windows)]
    #[test]
    fn a_running_engine_is_replaced_and_its_copy_pruned_once_it_exited() {
        let tmp = TestDir::new("install-running");
        let system = crate::base::paths::process_env("SystemRoot").unwrap();
        let ping = Path::new(&system).join(r"System32\PING.EXE");
        let other = tmp.path().join("other.exe");
        write(&other, "a new build");
        let dir = tmp.path().join("d");
        let got = install(&dir, &ping, &ping).unwrap();
        let mut running = std::process::Command::new(&got.engine)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        assert!(
            std::fs::copy(&other, &got.engine).is_err(),
            "Windows let a running exe be overwritten: the test proves nothing"
        );
        install(&dir, &other, &ping).unwrap();
        assert_eq!(std::fs::read_to_string(&got.engine).unwrap(), "a new build");
        assert_eq!(names(&dir).len(), 4, "the running copy stays aside");
        running.kill().unwrap();
        running.wait().unwrap();
        drop(running);
        install(&dir, &other, &ping).unwrap();
        assert_eq!(names(&dir).len(), 3, "pruned once nothing runs it");
    }

    #[test]
    fn same_bytes_compares_contents() {
        let tmp = TestDir::new("install-same");
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        write(&a, "abc");
        assert!(!same_bytes(&a, &b).unwrap(), "missing");
        write(&b, "abd");
        assert!(!same_bytes(&a, &b).unwrap(), "same length, other bytes");
        write(&b, "abc");
        assert!(same_bytes(&a, &b).unwrap());
    }

    /// The owner's PC, 2026-12-13: a bare "Access is denied. (os error 5)" took an hour to place. Each error names
    /// its step and file and keeps its kind; on Windows, `ACCESS_DENIED` writing a program adds the antivirus hint.
    #[test]
    fn an_install_error_names_its_step_and_file() {
        let tmp = TestDir::new("install-step");
        let dir = tmp.path().join("Nomo Desktop");
        let missing = tmp.path().join("gone");
        let err = install(&dir, &missing, &missing).unwrap_err();
        let exe = format!("nomo{}", std::env::consts::EXE_SUFFIX);
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
        assert!(
            err.to_string()
                .starts_with(&format!("copying {exe} into place as {exe}.new: ")),
            "{err}"
        );

        let denied = io::Error::from_raw_os_error(5);
        let step = "copying nomo.exe into place as nomo.exe.new";
        assert_eq!(failed(step, &denied, true).kind(), denied.kind());
        assert_eq!(
            failed("writing build-stamp", &denied, false).to_string(),
            format!("writing build-stamp: {denied}"),
            "no hint for a file that is not a program"
        );
        let busy = io::Error::from_raw_os_error(32);
        assert_eq!(
            failed(step, &busy, true).to_string(),
            format!("{step}: {busy}")
        );
        #[cfg(windows)]
        assert_eq!(
            failed(step, &denied, true).to_string(),
            "copying nomo.exe into place as nomo.exe.new: Access is denied. (os error 5). An antivirus may be \
             blocking Nomo's files. Check its notifications."
        );
        #[cfg(not(windows))]
        assert_eq!(
            failed(step, &denied, true).to_string(),
            format!("{step}: {denied}")
        );

        // A failed roll-back is named after the step, and the hint (on Windows) stays last.
        let back =
            io::Error::other("putting the old pair back failed: nomo.exe: the new copy stays");
        let both = with_roll_back(&failed(step, &denied, true), &back);
        assert_eq!(both.kind(), denied.kind());
        assert_eq!(
            both.to_string(),
            format!("{step}: {denied}; {back}{}", hint(&denied, true))
        );
        #[cfg(windows)]
        assert!(both.to_string().ends_with(ACCESS_DENIED_HINT), "{both}");
    }
}
