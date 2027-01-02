//! Every program the engine runs by name (`codex`, `osascript`, `herdr`, `git`, `xdg-open`, `agy`, `muse`) is
//! resolved here to an absolute path, through ABSOLUTE `PATH` entries only (security review F3, plan D86).
//!
//! WHY: `execvp` reads an empty or relative `PATH` entry (`PATH=:/usr/bin`, `PATH=.:…`, `PATH=bin:…`)
//! against the current directory, and a hook or the helper it spawns starts in the agent's project folder:
//! a cloned repository could plant `./codex` and have it run by the long-lived helper. TypeScript's
//! `execFile`/`spawn` do exactly that lookup. Here a relative entry is never consulted, and the helper
//! also leaves the project folder at start-up (`helper::run::main`).
//!
//! AFTER `PATH`, the folders installers put these programs in ([`search_dirs`]): a helper Nomo Desktop starts
//! from a login item or Finder inherits launchd's `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`), where Homebrew's
//! `codex` or agy's own installer's `~/.local/bin/agy` are not (NOM-338), and so does the `nomo setup --json`
//! the Nomo app's first launch or the Windows installer runs (NOM-341). Every folder there is the system's or
//! this user's own, as a `PATH` entry would be. This is the one list: nothing else keeps its own.

use std::io;
use std::path::{Path, PathBuf};

use super::paths::EnvLookup;

/// The install folders under a folder the environment names, searched first after `PATH`, in this order (an
/// unset or relative base names none). Unix: the XDG user bin (agy's, pipx's and Claude Code's own installers),
/// bun's, and npm's documented user-level global prefix.
#[cfg(unix)]
const USER_INSTALL_DIRS: [(&str, &str); 3] = [
    ("HOME", ".local/bin"),
    ("HOME", ".bun/bin"),
    ("HOME", ".npm-global/bin"),
];
/// Windows: Claude Code's own installer (`%USERPROFILE%\.local\bin\claude.exe`), bun's global `.exe` shims,
/// Google's agy installer (`%LOCALAPPDATA%\agy\bin`, measured on the owner's PC), and npm's global prefix
/// (`%APPDATA%\npm`: only `.cmd` shims, never chosen here, but setup finds the native `claude.exe` npm puts
/// behind its `claude.cmd` there, `setup::agents::npm_native_claude`). Each installer adds its folder to the
/// user's `PATH`, but a process started before the install, or by an installer, has the old one.
#[cfg(windows)]
const USER_INSTALL_DIRS: [(&str, &str); 4] = [
    ("USERPROFILE", r".local\bin"),
    ("USERPROFILE", r".bun\bin"),
    ("LOCALAPPDATA", r"agy\bin"),
    ("APPDATA", "npm"),
];

/// Windows, searched last and for `git` ONLY (no other name resolves from them): Git for Windows' `git.exe`
/// (NOM-400: Claude Code clones its marketplace with it), installed for everyone (`%ProgramFiles%\Git\cmd`,
/// writable only by an administrator) or for this user (`%LOCALAPPDATA%\Programs\Git\cmd`). Its installer adds
/// the folder to `PATH` only for programs started after it: Nomo Desktop runs from sign-in, and "Try again"
/// after installing Git must find it.
#[cfg(windows)]
const GIT_INSTALL_DIRS: [(&str, &str); 2] = [
    ("ProgramFiles", r"Git\cmd"),
    ("LOCALAPPDATA", r"Programs\Git\cmd"),
];

/// The fixed install folders searched last: Homebrew (Apple silicon, then Intel, which is also the usual Linux
/// `/usr/local`). Windows has none outside the user's own folders.
#[cfg(unix)]
const SYSTEM_INSTALL_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];
#[cfg(windows)]
const SYSTEM_INSTALL_DIRS: [&str; 0] = [];

/// Test seam (dev and test builds only, as `NOMO_AGY_BIN`): replaces [`SYSTEM_INSTALL_DIRS`], a `PATH`-style
/// list (absolute entries only; empty for none), so a hermetic spec never finds the developer's or the CI
/// runner's own Homebrew `codex` or `claude`, and can plant one there. The user folders need no seam: the
/// suite's `HOME`, `USERPROFILE`, `APPDATA` and `LOCALAPPDATA` are the sandbox's.
const INSTALL_DIRS_SEAM: &str = "NOMO_TEST_INSTALL_DIRS";

/// Every folder [`find_program`] searches, in order: the ABSOLUTE `PATH` entries, then [`USER_INSTALL_DIRS`],
/// then [`SYSTEM_INSTALL_DIRS`] (or [`INSTALL_DIRS_SEAM`]'s). Only absolute folders: an empty or relative one
/// (a relative `HOME`, `PATH=.:bin`, Windows' drive-relative `C:bin` or root-relative `\bin`) would resolve
/// against the current folder. `PATH` is split as the platform does (`;` on Windows, where a quoted entry may
/// hold one).
pub fn search_dirs(env: &impl EnvLookup) -> Vec<PathBuf> {
    search_dirs_in(env, crate::base::paths::SEAMS_HONOURED)
}

fn search_dirs_in(env: &impl EnvLookup, seam_honoured: bool) -> Vec<PathBuf> {
    let path = env("PATH").unwrap_or_default();
    let users = USER_INSTALL_DIRS
        .iter()
        .filter_map(|(base, sub)| env(base).map(|b| Path::new(&b).join(sub)));
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).chain(users).collect();
    match env(INSTALL_DIRS_SEAM).filter(|_| seam_honoured) {
        Some(seam) => dirs.extend(std::env::split_paths(&seam)),
        None => dirs.extend(SYSTEM_INSTALL_DIRS.iter().map(PathBuf::from)),
    }
    dirs.retain(|dir| dir.is_absolute());
    dirs
}

/// The first `name` in [`search_dirs`] that is a regular file this user may execute. Every part of the engine
/// that runs a program by name uses this, `nomo setup` included (NOM-341): the Nomo app's first launch and the
/// Windows installer run setup with a minimal `PATH` that lacks where the agents are.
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
    search_dirs(env)
        .into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
        .ok_or_else(not_found)
}

/// [`find_program`] on Windows: the name gets each of `PATHEXT`'s extensions in turn, but only those
/// `CreateProcess` runs itself ([`DIRECT_EXTS`]): a `.cmd` or `.bat` needs `cmd.exe` and its own quoting rules
/// (CVE-2024-24576), so a batch file is never chosen, and a shim-only install reads as not installed.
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
    let mut dirs = search_dirs(env);
    if name.eq_ignore_ascii_case("git") {
        dirs.extend(
            GIT_INSTALL_DIRS
                .iter()
                .filter_map(|(base, sub)| env(base).map(|b| Path::new(&b).join(sub)))
                .filter(|dir| dir.is_absolute()),
        );
    }
    dirs.iter()
        .flat_map(|dir| exts.iter().map(move |ext| dir.join(format!("{name}{ext}"))))
        .find(|candidate| is_executable_file(candidate))
        .ok_or_else(not_found)
}

/// Muse Code's own program, for everything that runs it (usage limits, messages, answers, setup). On Windows
/// Meta's installer puts only `muse.cmd` on `PATH`, a batch file [`find_program`] never chooses; the program it
/// starts in the end is looked up as Muse's launcher does ([`meta_muse`]), after any `muse.exe` on `PATH`.
///
/// # Errors
///
/// As [`find_program`].
pub fn find_muse(env: &impl EnvLookup) -> io::Result<PathBuf> {
    let found = find_program("muse", env);
    #[cfg(windows)]
    let found = found.or_else(|none| {
        env("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|base| base.is_absolute())
            .and_then(|base| meta_muse(&base.join(r"Programs\muse")))
            .ok_or(none)
    });
    found
}

/// The file in Muse's install folder that names the version in use.
pub const MUSE_VERSION_FILE: &str = ".muse-version";

/// `muse-bin-<version>.exe` in Muse's install folder, for the version [`MUSE_VERSION_FILE`] names. That file is
/// read as untrusted text: what it says can only be part of a file name, and the file must be a real one there.
#[cfg(any(windows, test))]
fn meta_muse(dir: &Path) -> Option<PathBuf> {
    const VERSION_MAX: usize = 64;
    let text = super::fsx::read_limited(&dir.join(MUSE_VERSION_FILE), 256).ok()?;
    let version = text.trim_start_matches('\u{feff}').trim();
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    if version.is_empty()
        || version.len() > VERSION_MAX
        || !version.bytes().all(plain)
        || version.contains("..")
    {
        return None;
    }
    let program = dir.join(format!("muse-bin-{version}.exe"));
    // Not through a link: it could lead out of the folder.
    std::fs::symlink_metadata(&program)
        .is_ok_and(|m| m.is_file())
        .then_some(program)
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
mod muse_tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// The version file is only ever a part of one file name in that folder.
    #[test]
    fn muses_version_file_names_a_program_beside_it_or_nothing() {
        let dir = TestDir::new("program-muse");
        let muse = dir.path().join("muse");
        std::fs::create_dir_all(muse.join("muse-bin-x")).unwrap();
        assert_eq!(meta_muse(&muse), None, "no version file");
        let program = muse.join("muse-bin-1.5.5-R1.2.exe");
        let long = "1".repeat(65);
        std::fs::write(dir.path().join("evil.exe"), "MZ").unwrap();
        for planted in ["", "1 2", "1..2", &long] {
            std::fs::write(muse.join(format!("muse-bin-{planted}.exe")), "MZ").unwrap();
        }
        let set = |text: &str| std::fs::write(muse.join(MUSE_VERSION_FILE), text).unwrap();
        set("1.5.5-R1.2\r\n");
        assert_eq!(meta_muse(&muse), None, "the program is not there");
        std::fs::write(&program, "MZ").unwrap();
        for good in ["1.5.5-R1.2", "1.5.5-R1.2\r\n", "\u{feff}1.5.5-R1.2\n"] {
            set(good);
            assert_eq!(meta_muse(&muse), Some(program.clone()), "{good:?}");
        }
        for bad in [
            "",
            " \n",
            "x/../../evil",
            r"x\..\..\evil",
            "/../../evil",
            "1..2",
            "1 2",
            "1.5.5-R1.2.exe:stream",
            "1.5.5-R1.2\nmore",
            "1.5.5\u{2011}R1",
            &long,
            &"9".repeat(300),
        ] {
            set(bad);
            assert_eq!(meta_muse(&muse), None, "{bad:?}");
        }
        set("folder");
        std::fs::create_dir(muse.join("muse-bin-folder.exe")).unwrap();
        assert_eq!(meta_muse(&muse), None, "a folder is no program");
        #[cfg(unix)]
        {
            set("link");
            std::os::unix::fs::symlink(&program, muse.join("muse-bin-link.exe")).unwrap();
            assert_eq!(meta_muse(&muse), None, "a link is not followed");
        }
    }

    /// Meta's standard install on Windows: `muse.cmd` is on `PATH` and never chosen; a `muse.exe` there wins.
    #[cfg(windows)]
    #[test]
    fn a_standard_windows_install_is_found_behind_its_batch_file() {
        let dir = TestDir::new("program-muse-win");
        let muse = dir.path().join(r"Programs\muse");
        let own = dir.path().join("own");
        std::fs::create_dir_all(&muse).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        let path = format!("{};{}", muse.display(), own.display());
        let env = |k: &str| match k {
            "PATH" => Some(path.clone()),
            "PATHEXT" => Some(".COM;.EXE;.BAT;.CMD".to_owned()),
            "LOCALAPPDATA" => Some(dir.path().display().to_string()),
            _ => None,
        };
        std::fs::write(muse.join("muse.cmd"), "@exit /b 9").unwrap();
        assert_eq!(find_muse(&env).unwrap_err().kind(), io::ErrorKind::NotFound);
        let program = muse.join("muse-bin-1.5.5-R1.exe");
        std::fs::write(&program, "MZ").unwrap();
        std::fs::write(muse.join(MUSE_VERSION_FILE), "1.5.5-R1\n").unwrap();
        assert_eq!(find_muse(&env).unwrap(), program);
        let relative = |k: &str| (k == "LOCALAPPDATA").then(|| "AppData".to_owned());
        assert!(find_muse(&relative).is_err());
        let exe = own.join("muse.exe");
        std::fs::write(&exe, "MZ").unwrap();
        assert_eq!(find_muse(&env).unwrap(), exe);
    }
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

    /// The whole order (NOM-341): absolute `PATH` entries, then the folders under `HOME`, then the fixed system
    /// folders, which the seam replaces (absolute entries only, empty for none) in dev and test builds alone.
    #[test]
    fn search_order_is_path_then_home_then_system_and_the_seam_replaces_system() {
        const PROG: &str = "nomo-test-brew-only";
        let dir = TestDir::new("program-order");
        let home = dir.path().join("home");
        let planted = dir.path().join("planted");
        let env_of = |seam: Option<String>| {
            let home = home.display().to_string();
            move |k: &str| match k {
                "PATH" => Some("/usr/bin::bin:/bin".to_owned()),
                "HOME" => Some(home.clone()),
                INSTALL_DIRS_SEAM => seam.clone(),
                _ => None,
            }
        };
        let head = [
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            home.join(".local/bin"),
            home.join(".bun/bin"),
            home.join(".npm-global/bin"),
        ];
        let with = |tail: &[PathBuf]| [head.as_slice(), tail].concat();
        let system = SYSTEM_INSTALL_DIRS.map(PathBuf::from);
        assert_eq!(search_dirs_in(&env_of(None), true), with(&system));
        let seam = format!("{}:relative::/nomo-test-other", planted.display());
        let seamed = [planted.clone(), PathBuf::from("/nomo-test-other")];
        assert_eq!(
            search_dirs_in(&env_of(Some(seam.clone())), true),
            with(&seamed)
        );
        assert_eq!(
            search_dirs_in(&env_of(Some(String::new())), true),
            with(&[])
        );
        // A release build ignores it.
        assert_eq!(
            search_dirs_in(&env_of(Some(seam.clone())), false),
            with(&system)
        );
        // A program only in a seam folder is found; one under HOME wins over it.
        let brew = plant(&planted, PROG, 0o755);
        assert_eq!(
            find_program(PROG, &env_of(Some(seam.clone()))).unwrap(),
            brew
        );
        assert!(find_program(PROG, &env_of(Some(String::new()))).is_err());
        let user = plant(&home.join(".npm-global/bin"), PROG, 0o755);
        assert_eq!(find_program(PROG, &env_of(Some(seam))).unwrap(), user);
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

    /// A minimal `PATH` (what an app started from Start, or an installer, may hold, NOM-341): `claude.exe`
    /// from Claude Code's own installer (`%USERPROFILE%\.local\bin`) and agy from Google's
    /// (`%LOCALAPPDATA%\agy\bin`) are still found, `PATH` first, in [`USER_INSTALL_DIRS`]' order; npm's
    /// `claude.cmd` in `%APPDATA%\npm` never is, and a drive-relative base names no folder.
    #[test]
    fn install_folders_are_searched_after_path() {
        let dir = TestDir::new("program-win-installs");
        let profile = dir.path().join("profile");
        let local = dir.path().join("local");
        let roaming = dir.path().join("roaming");
        let program_files = dir.path().join("program files");
        let claude = plant(&profile.join(r".local\bin"), "claude.exe");
        let agy = plant(&local.join(r"agy\bin"), "agy.exe");
        let user_git = plant(&local.join(r"Programs\Git\cmd"), "git.exe");
        plant(&roaming.join("npm"), "codex.cmd");
        let sys = crate::base::paths::process_env("SystemRoot")
            .unwrap_or_else(|| r"C:\Windows".to_owned());
        let env_of = |path: String, profile: String| {
            let local = local.display().to_string();
            let roaming = roaming.display().to_string();
            let program_files = program_files.display().to_string();
            move |k: &str| match k {
                "PATH" => Some(path.clone()),
                "USERPROFILE" => Some(profile.clone()),
                "LOCALAPPDATA" => Some(local.clone()),
                "APPDATA" => Some(roaming.clone()),
                "ProgramFiles" => Some(program_files.clone()),
                _ => None,
            }
        };
        let minimal = format!(r"{sys}\System32;{sys}");
        let env = env_of(minimal.clone(), profile.display().to_string());
        assert_eq!(
            search_dirs(&env)[2..],
            [
                profile.join(r".local\bin"),
                profile.join(r".bun\bin"),
                local.join(r"agy\bin"),
                roaming.join("npm"),
            ]
        );
        assert_eq!(find_program("claude", &env).unwrap(), claude);
        // NOM-400: Git installed for this user, after this process started; one for everyone comes first. Only
        // `git` resolves from Git's folders: its other programs (and anything planted beside them) never do.
        assert_eq!(find_program("git", &env).unwrap(), user_git);
        let machine_git = plant(&program_files.join(r"Git\cmd"), "git.exe");
        assert_eq!(find_program("git", &env).unwrap(), machine_git);
        plant(&program_files.join(r"Git\cmd"), "scalar.exe");
        plant(&local.join(r"Programs\Git\cmd"), "codex.exe");
        assert!(find_program("scalar", &env).is_err());
        assert!(find_program("codex", &env).is_err());
        assert_eq!(find_program("agy", &env).unwrap(), agy);
        assert!(find_program("codex", &env).is_err());
        let first = plant(&dir.path().join("first"), "claude.exe");
        let path = format!("{};{minimal}", dir.path().join("first").display());
        assert_eq!(
            find_program("claude", &env_of(path, profile.display().to_string())).unwrap(),
            first
        );
        assert!(find_program("claude", &env_of(minimal, "C:profile".to_owned())).is_err());
    }
}
