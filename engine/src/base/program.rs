//! Every program the engine runs by name (`codex`, `osascript`, `herdr`, `git`, `xdg-open`, `agy`) is
//! resolved here to an absolute path, through ABSOLUTE `PATH` entries only (security review F3, plan D86).
//!
//! WHY: `execvp` reads an empty or relative `PATH` entry (`PATH=:/usr/bin`, `PATH=.:…`, `PATH=bin:…`)
//! against the current directory, and a hook or the helper it spawns starts in the agent's project folder:
//! a cloned repository could plant `./codex` and have it run by the long-lived helper. TypeScript's
//! `execFile`/`spawn` do exactly that lookup. Here a relative entry is never consulted, and the helper
//! also leaves the project folder at start-up (`helper::run::main`).
//!
//! AFTER `PATH`, the folders installers put these programs in ([`INSTALL_DIRS`], [`HOME_INSTALL_DIRS`]): a
//! helper Nomo Desktop starts from a login item or Finder inherits launchd's `PATH`
//! (`/usr/bin:/bin:/usr/sbin:/sbin`), where Homebrew's `codex` or agy's own installer's `~/.local/bin/agy`
//! are not (NOM-338). Every folder there is the system's or this user's own, as a `PATH` entry would be.

use std::io;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

use super::paths::EnvLookup;

/// The install folders searched after `PATH` and [`HOME_INSTALL_DIRS`], in this order: Homebrew (Apple silicon, then Intel, which is also
/// the usual Linux `/usr/local`).
#[cfg(unix)]
const INSTALL_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
/// The install folders under `HOME` (absolute only), searched first after `PATH`: the XDG user bin (agy's and pipx's installers), bun's, and npm's
/// documented user-level global prefix.
#[cfg(unix)]
const HOME_INSTALL_DIRS: [&str; 3] = [".local/bin", ".bun/bin", ".npm-global/bin"];

/// The first `name` on an absolute `PATH` entry, then in the install folders, that is a regular file this
/// user may execute.
///
/// # Errors
///
/// `ENOENT` when there is none (what `execvp` reports, so a spawn failure reads the same as before), or for a
/// `name` that is not a bare program name.
#[cfg(unix)]
pub fn find_program(name: &str, env: &impl EnvLookup) -> io::Result<PathBuf> {
    let not_found = || io::Error::from_raw_os_error(libc::ENOENT);
    if name.is_empty() || name.contains('/') {
        return Err(not_found());
    }
    let path = env("PATH").unwrap_or_default();
    let home = env("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    let installs = home
        .iter()
        .flat_map(|h| HOME_INSTALL_DIRS.iter().map(move |d| h.join(d)))
        .chain(INSTALL_DIRS.iter().map(PathBuf::from));
    path.split(':')
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .chain(installs)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
        .ok_or_else(not_found)
}

/// [`find_program`] on Windows, not built yet (NOM-330): `PATH` is `;`-separated there, a program may be a
/// `.exe`, `.cmd` or `.bat` (`PATHEXT`), and a batch file needs `cmd.exe` and its own quoting rules
/// (CVE-2024-24576), so no program is run until that lookup is written and reviewed.
///
/// # Errors
///
/// Always: [`super::fsx::not_on_windows_yet`].
#[cfg(windows)]
pub fn find_program(name: &str, _env: &impl EnvLookup) -> io::Result<PathBuf> {
    Err(super::fsx::not_on_windows_yet(&format!(
        "finding the program {name:?} (NOM-330)"
    )))
}

/// A regular file (after links, as `execve` follows them) that this user may execute (`access(X_OK)`, the
/// uid-aware answer, as `execvp` checks).
#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    // `PATH` came through `process_env` (valid UTF-8) and names are ASCII, so `to_str` never drops one.
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
        && path
            .to_str()
            .is_some_and(|p| rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    use std::os::unix::fs::PermissionsExt;

    fn plant(dir: &Path, name: &str, mode: u32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    fn env_with_path(path: String) -> impl Fn(&str) -> Option<String> {
        move |k: &str| (k == "PATH").then(|| path.clone())
    }

    /// A planted executable reachable only through an empty or relative entry is never chosen, wherever
    /// the process happens to be: those entries are skipped before any file is looked at.
    #[test]
    fn relative_and_empty_path_entries_are_never_searched() {
        // A name no install folder has: those are real system folders, searched after `PATH`.
        const PROG: &str = "nomo-test-no-such-program";
        let dir = TestDir::new("program");
        let good = dir.path().join("good");
        let found = plant(&good, PROG, 0o755);
        // A RELATIVE entry that really reaches the planted program from this process's working folder
        // (`../../…/good`), as `bin` reaches `./bin/codex` in a cloned repository.
        let cwd = std::env::current_dir().unwrap();
        let up = "../".repeat(cwd.components().count().saturating_sub(1));
        let reaching = format!("{up}{}", good.strip_prefix("/").unwrap().display());
        assert!(Path::new(&reaching).join(PROG).is_file(), "{reaching}");
        let rel = format!(":.:{reaching}:{}", good.display());
        assert_eq!(find_program(PROG, &env_with_path(rel)).unwrap(), found);
        let only = [
            String::new(),
            ":".into(),
            ".".into(),
            "bin".into(),
            ".:bin:".into(),
            reaching,
        ];
        for only_relative in &only {
            let err = find_program(PROG, &env_with_path(only_relative.to_owned())).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::ENOENT), "{only_relative:?}");
        }
        assert_eq!(
            find_program(PROG, &|_: &str| None)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENOENT)
        );
    }

    #[test]
    fn only_an_executable_regular_file_counts_and_names_must_be_bare() {
        let dir = TestDir::new("program-x");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        plant(&a, "git", 0o644); // not executable
        std::fs::create_dir_all(b.join("git")).unwrap(); // a directory
        let c = dir.path().join("c");
        let real = plant(&c, "git", 0o700);
        let path = format!("{}:{}:{}", a.display(), b.display(), c.display());
        assert_eq!(
            find_program("git", &env_with_path(path.clone())).unwrap(),
            real
        );
        for bad in ["", "c/git", "/usr/bin/git", "../git"] {
            assert!(
                find_program(bad, &env_with_path(path.clone())).is_err(),
                "{bad}"
            );
        }
    }

    /// A helper started from a login item has launchd's `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`): `codex` and
    /// `agy` in this user's install folders are still found (NOM-338 review), `PATH` first, and a relative
    /// `HOME` is never searched.
    #[test]
    fn install_folders_are_searched_after_path() {
        const PROG: &str = "nomo-test-codex";
        let dir = TestDir::new("program-installs");
        let home = dir.path().join("home");
        let installed = plant(&home.join(".local/bin"), PROG, 0o755);
        let bun = plant(&home.join(".bun/bin"), "nomo-test-bun-only", 0o755);
        let launchd = |home: String| {
            move |k: &str| match k {
                "PATH" => Some("/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
                "HOME" => Some(home.clone()),
                _ => None,
            }
        };
        let env = launchd(home.display().to_string());
        assert_eq!(find_program(PROG, &env).unwrap(), installed);
        assert_eq!(find_program("nomo-test-bun-only", &env).unwrap(), bun);
        // PATH still wins.
        let first = plant(&dir.path().join("first"), PROG, 0o755);
        let path = format!("{}:/usr/bin", first.parent().unwrap().display());
        let with_path = |k: &str| match k {
            "PATH" => Some(path.clone()),
            "HOME" => Some(home.display().to_string()),
            _ => None,
        };
        assert_eq!(find_program(PROG, &with_path).unwrap(), first);
        // A relative HOME names no folder.
        assert!(find_program(PROG, &launchd("home".to_owned())).is_err());
    }
}
