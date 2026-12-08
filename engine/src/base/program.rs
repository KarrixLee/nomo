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
use std::path::{Path, PathBuf};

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
    search(name, env, true)
}

/// [`find_program`] through `PATH` alone, as the user's shell resolves `name`: for `nomo setup`, which runs
/// from that shell, so it detects and runs exactly the `git`, `npm` or agent the user would (the install
/// folders are for a helper started with launchd's `PATH`, which setup never is).
///
/// # Errors
///
/// As [`find_program`].
#[cfg(unix)]
pub fn find_on_path(name: &str, env: &impl EnvLookup) -> io::Result<PathBuf> {
    search(name, env, false)
}

#[cfg(unix)]
fn search(name: &str, env: &impl EnvLookup, install_dirs: bool) -> io::Result<PathBuf> {
    let not_found = || io::Error::from_raw_os_error(libc::ENOENT);
    if name.is_empty() || name.contains('/') {
        return Err(not_found());
    }
    let path = env("PATH").unwrap_or_default();
    let home = env("HOME")
        .map(PathBuf::from)
        .filter(|h| install_dirs && h.is_absolute());
    let installs = home
        .iter()
        .flat_map(|h| HOME_INSTALL_DIRS.iter().map(move |d| h.join(d)))
        .chain(
            INSTALL_DIRS
                .iter()
                .filter(|_| install_dirs)
                .map(PathBuf::from),
        );
    path.split(':')
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .chain(installs)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
        .ok_or_else(not_found)
}

/// [`find_program`] on Windows: `PATH` is `;`-separated there (a quoted entry may hold a `;`, as
/// `std::env::split_paths` reads it) and only ABSOLUTE entries count (a drive-relative `C:bin` or a
/// root-relative `\bin` resolves against the current drive or folder, like a relative one). The name gets
/// each of `PATHEXT`'s extensions in turn, but only those `CreateProcess` runs itself ([`DIRECT_EXTS`]): a
/// `.cmd` or `.bat` needs `cmd.exe` and its own quoting rules (CVE-2024-24576), so a batch file is never
/// chosen, and a shim-only install reads as not installed.
///
/// # Errors
///
/// `NotFound` when there is none, or for a `name` that is not a bare program name (no folder, drive or
/// extension of its own).
#[cfg(windows)]
pub fn find_program(name: &str, env: &impl EnvLookup) -> io::Result<PathBuf> {
    let not_found = || io::Error::from(io::ErrorKind::NotFound);
    if name.is_empty() || name.contains(['/', '\\', ':', '.']) {
        return Err(not_found());
    }
    let exts = program_exts(env);
    let path = env("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| exts.iter().map(move |ext| dir.join(format!("{name}{ext}"))))
        .find(|candidate| is_executable_file(candidate))
        .ok_or_else(not_found)
}

/// [`find_program`]: Windows searches no install folders, so `PATH` alone either way.
///
/// # Errors
///
/// As [`find_program`].
#[cfg(windows)]
pub fn find_on_path(name: &str, env: &impl EnvLookup) -> io::Result<PathBuf> {
    find_program(name, env)
}

/// The extensions `CreateProcess` starts directly, without `cmd.exe`.
#[cfg(windows)]
const DIRECT_EXTS: [&str; 2] = [".com", ".exe"];

/// `PATHEXT`'s extensions in its order, kept only when in [`DIRECT_EXTS`] (lower-cased); Windows' own
/// default order when it names none of them.
#[cfg(windows)]
fn program_exts(env: &impl EnvLookup) -> Vec<&'static str> {
    let pathext = env("PATHEXT").unwrap_or_default();
    let mut exts: Vec<&'static str> = Vec::new();
    for ext in pathext.split(';') {
        if let Some(direct) = DIRECT_EXTS
            .iter()
            .find(|d| d.eq_ignore_ascii_case(ext.trim()))
            && !exts.contains(direct)
        {
            exts.push(direct);
        }
    }
    if exts.is_empty() {
        exts.extend(DIRECT_EXTS);
    }
    exts
}

/// A regular file (after links, as `CreateProcess` follows them) with an extension `CreateProcess` starts
/// itself ([`DIRECT_EXTS`]). Windows has no execute bit to check.
#[cfg(windows)]
pub fn is_executable_file(path: &Path) -> bool {
    let direct = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| DIRECT_EXTS.iter().any(|d| d[1..].eq_ignore_ascii_case(e)));
    direct && std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// A regular file (after links, as `execve` follows them) that this user may execute (`access(X_OK)`, the
/// uid-aware answer, as `execvp` checks).
#[cfg(unix)]
pub fn is_executable_file(path: &Path) -> bool {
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
        // `nomo setup`'s lookup is the shell's: PATH only, never the install folders.
        assert!(find_on_path(PROG, &env).is_err());
        assert_eq!(find_on_path(PROG, &with_path).unwrap(), first);
    }
}

#[cfg(test)]
#[cfg(windows)]
mod windows_tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    fn plant(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, "MZ").unwrap();
        p
    }

    fn env_of(path: String, pathext: Option<&str>) -> impl Fn(&str) -> Option<String> {
        let pathext = pathext.map(str::to_owned);
        move |k: &str| match k {
            "PATH" => Some(path.clone()),
            "PATHEXT" => pathext.clone(),
            _ => None,
        }
    }

    /// The Unix case's rule on Windows: a planted program reachable only through an empty, relative,
    /// drive-relative (`C:bin`) or root-relative (`\bin`) entry is never chosen. Planted under the working
    /// folder (`target\`, git-ignored), so the relative entries really reach it: the temp folder may be on
    /// another drive.
    #[test]
    fn relative_and_empty_path_entries_are_never_searched() {
        let rel = format!(r"target\program-win-{}", std::process::id());
        let cwd = std::env::current_dir().unwrap();
        let good = cwd.join(&rel);
        let found = plant(&good, "agy.exe");
        let cwd_text = cwd.display().to_string();
        let drive_relative = format!("{}{rel}", &cwd_text[..2]);
        let root_relative = format!(r"{}\{rel}", &cwd_text[2..]);
        for reaching in [&rel, &drive_relative, &root_relative] {
            assert!(Path::new(reaching).join("agy.exe").is_file(), "{reaching}");
        }
        let all = format!(
            ";.;{rel};{drive_relative};{root_relative};{}",
            good.display()
        );
        let chosen = find_program("agy", &env_of(all, None));
        let refused: Vec<io::Result<PathBuf>> = [
            String::new(),
            ";".into(),
            ".".into(),
            rel,
            drive_relative,
            root_relative,
        ]
        .into_iter()
        .map(|only| find_program("agy", &env_of(only, None)))
        .collect();
        std::fs::remove_dir_all(&good).unwrap();
        assert_eq!(chosen.unwrap(), found);
        for err in refused {
            assert_eq!(err.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }

    /// Only `.exe`/`.com` regular files count, in `PATHEXT`'s order: a batch file or a folder named like the
    /// program never does, and a name must be bare.
    #[test]
    fn only_a_directly_runnable_file_counts_in_pathext_order() {
        let dir = TestDir::new("program-win-x");
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let c = dir.path().join("c");
        plant(&a, "agy.cmd");
        plant(&a, "agy.bat");
        plant(&a, "agy");
        std::fs::create_dir_all(b.join("agy.exe")).unwrap();
        let com = plant(&c, "agy.com");
        let exe = plant(&c, "agy.exe");
        let path = format!("{};{};\"{}\"", a.display(), b.display(), c.display());
        let stock = ".COM;.EXE;.BAT;.CMD;.VBS;.JS";
        assert_eq!(
            find_program("agy", &env_of(path.clone(), Some(stock))).unwrap(),
            com
        );
        assert_eq!(
            find_program("agy", &env_of(path.clone(), Some(".BAT;.CMD;.EXE"))).unwrap(),
            exe
        );
        // Only batch extensions (or none): Windows' own default order, never a batch file.
        assert_eq!(
            find_program("agy", &env_of(path.clone(), Some(".CMD"))).unwrap(),
            com
        );
        assert_eq!(
            find_program("agy", &env_of(path.clone(), None)).unwrap(),
            com
        );
        let only_batch = a.display().to_string();
        assert!(find_program("agy", &env_of(only_batch, Some(stock))).is_err());
        for bad in [
            "", "c\\agy", "c/agy", "C:agy", "agy.exe", "agy.cmd", "..\\agy",
        ] {
            assert!(
                find_program(bad, &env_of(path.clone(), Some(stock))).is_err(),
                "{bad}"
            );
        }
        assert!(is_executable_file(&exe));
        assert!(!is_executable_file(&a.join("agy.cmd")));
        assert!(!is_executable_file(&b.join("agy.exe")));
    }
}
