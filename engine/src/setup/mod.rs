//! `nomo setup`: the agent setup that `npx nomo-ai` ran in JavaScript until 2.5.8 (NOM-340), now in the
//! engine so the Mac app's first launch, the Windows installer and `npx nomo-ai` (a thin bootstrap that
//! fetches this binary and runs `nomo setup "$@"`) all run the same code, with no Node needed.
//!
//!   nomo setup [options]                        the installer (`bin/nomo-ai.mjs` before 2.5.8): flow.rs
//!   nomo setup cursor-install [flags]           one agent's leg, for the plugin folder this binary sits in
//!   nomo setup devin-install [flags]              (`<root>/bin/nomo-<platform>` → `<root>`), as the old
//!   nomo setup antigravity-install [flags]        `<root>/scripts/<agent>-install.mjs|.sh` used their own
//!   nomo setup opencode-install [flags]           location
//!
//! Not an `ENTRIES` entry (cli.rs): it never runs the state-folder guard or the hook-shim upkeep, because the
//! copy `npx` runs is a temporary download whose location must never be recorded as a plugin root.

pub mod agents;
pub mod checkout;
pub mod commands;
pub mod ctx;
pub mod engine_copy;
pub mod flow;
pub mod installed;
pub mod jsonfile;
pub mod macos_app;
pub mod muse;
pub mod out;
pub mod picker;
pub mod style;
pub mod windows;

pub mod antigravity;
pub mod cursor;
pub mod devin;
pub mod opencode;

use out::Out;

/// The names in folder `dir`, sorted (`readdirSync`, whose order the old scripts did not fix either); a folder
/// that cannot be read has none.
pub fn dir_names(dir: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |d| {
            d.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        },
    );
    names.sort();
    names
}

/// May this user execute `path` (a regular file, `access(X_OK)`)?
pub fn executable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
            && path
                .to_str()
                .is_some_and(|p| rustix::fs::access(p, rustix::fs::Access::EXEC_OK).is_ok())
    }
    #[cfg(windows)]
    {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

/// `cp -R src dest` (`cpSync(src, dest, { recursive: true })`): files keep their mode, folders are created, a
/// symbolic link is copied as a link.
///
/// # Errors
///
/// The first I/O error.
pub fn copy_tree(src: &std::path::Path, dest: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = dest.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &to)?;
            #[cfg(windows)]
            std::fs::copy(entry.path(), &to).map(|_| ())?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// A swap that happened. `OldAt(p)`: `b` holds what `a` held, but `b`'s previous content could not be moved to
/// `a` and is at `p` (the two-rename swap's parking name) instead.
#[derive(Debug)]
pub enum Swapped {
    Done,
    OldAt(String),
}

/// A swap that did not happen (`Unchanged`: both folders as they were), or stopped half way (`Stranded`: `b` is
/// gone, its previous content is at `old`, `a` is untouched).
#[derive(Debug)]
pub enum SwapFailed {
    Unchanged(std::io::Error),
    Stranded { old: String, error: std::io::Error },
}

impl From<SwapFailed> for std::io::Error {
    fn from(f: SwapFailed) -> Self {
        match f {
            SwapFailed::Unchanged(e) => e,
            SwapFailed::Stranded { old, error } => {
                Self::other(format!("{error}; the previous folder is at {old}"))
            }
        }
    }
}

/// Swap two folders in one step: `renameatx_np(RENAME_SWAP)` on macOS, `renameat2(RENAME_EXCHANGE)` on Linux
/// (rustix, no `unsafe`). A filesystem that cannot exchange (EINVAL/ENOTSUP/ENOSYS) gets the two-rename swap.
///
/// # Errors
///
/// What did not happen, and where things are (see [`SwapFailed`]).
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn exchange(a: &str, b: &str) -> Result<Swapped, SwapFailed> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;
    match renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(Swapped::Done),
        Err(e) if e == Errno::INVAL || e == Errno::NOTSUP || e == Errno::NOSYS => two_renames(a, b),
        Err(e) => Err(SwapFailed::Unchanged(e.into())),
    }
}

/// Elsewhere (Windows: no folder exchange; NOM-341 decides the Windows app's copy) the two-rename swap.
///
/// # Errors
///
/// See [`two_renames`].
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn exchange(a: &str, b: &str) -> Result<Swapped, SwapFailed> {
    two_renames(a, b)
}

/// `b` → `b.<pid>.swap`, `a` → `b`, `b.<pid>.swap` → `a`, the first rolled back when the second fails. Not
/// atomic: a kill between the first two leaves no `b`; the parking name follows the `<name>.<pid>.<what>`
/// pattern of every leftover, so the next run finds it (checkout.rs `finish_interrupted`) and it never blocks a
/// later swap.
///
/// # Errors
///
/// See [`SwapFailed`].
pub fn two_renames(a: &str, b: &str) -> Result<Swapped, SwapFailed> {
    let parked = format!("{b}.{}.swap", std::process::id());
    std::fs::rename(b, &parked).map_err(SwapFailed::Unchanged)?;
    if let Err(e) = std::fs::rename(a, b) {
        return Err(match std::fs::rename(&parked, b) {
            Ok(()) => SwapFailed::Unchanged(e),
            Err(r) => SwapFailed::Stranded {
                old: parked,
                error: std::io::Error::other(format!("{e}; and putting {b} back failed: {r}")),
            },
        });
    }
    Ok(match std::fs::rename(&parked, a) {
        Ok(()) => Swapped::Done,
        Err(_) => Swapped::OldAt(parked), // `b` is in place; the caller deals with the old one where it is
    })
}

/// What killed runs left beside `path` (`<path>.<pid>.swap` / `<path>.<pid>.tmp`, from a process that is gone,
/// or from this one: under the setup lock nothing of ours exists yet, so a folder under our own pid is a dead
/// run's that had it first), each as (is a `.swap`, its path), every `.swap` first: it may be the only copy of
/// what `path` was.
pub fn leftovers(path: &str) -> Vec<(bool, String)> {
    let at = std::path::Path::new(path);
    let (Some(dir), Some(name)) = (at.parent(), at.file_name().and_then(|n| n.to_str())) else {
        return Vec::new();
    };
    let prefix = format!("{name}.");
    let me = std::process::id();
    let dir_text = dir.to_string_lossy();
    let mut left: Vec<(bool, String)> = dir_names(&dir_text)
        .into_iter()
        .filter_map(|entry| {
            let rest = entry.strip_prefix(&prefix)?;
            let (pid, swap) = match (rest.strip_suffix(".swap"), rest.strip_suffix(".tmp")) {
                (Some(p), _) => (p, true),
                (None, Some(p)) => (p, false),
                (None, None) => return None,
            };
            let pid = pid.parse::<u32>().ok()?;
            (pid == me || !crate::base::procs::alive(crate::base::procs::Pid(pid)))
                .then(|| (swap, dir.join(&entry).to_string_lossy().into_owned()))
        })
        .collect();
    left.sort_by_key(|(swap, _)| !*swap);
    left
}

/// `rm -rf path`, where a missing `path` is no error (a leftover of a killed run, or nothing).
///
/// # Errors
///
/// Any other failure to remove it.
pub fn remove_tree(path: &str) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The text of `path` (invalid UTF-8 replaced, as Node's `readFileSync(…, "utf8")`), or `None`.
pub fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Does the engine at `engine` have `nomo setup`? A 2.5.5/2.5.6 engine does not, and an unknown entry exits 0
/// in silence, which would read as an install: so it is asked (`--entries`) before anything runs it.
pub fn engine_has_setup(engine: &std::path::Path) -> bool {
    std::process::Command::new(engine)
        .arg("--entries")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.trim() == "setup")
        })
}

/// The home folder every leg writes under, or why there is none. The rest of the engine keeps the
/// TypeScript-era `undefined` for an unset HOME (base/paths.rs `home_text`: the state folder must stay where
/// the old hooks put it); an installer must never create `./undefined/.cursor`, so `nomo setup` refuses.
fn home_problem() -> Option<&'static str> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = crate::base::paths::process_env(var).unwrap_or_default();
    if home.is_empty() {
        Some(if cfg!(windows) {
            "nomo setup: USERPROFILE is not set, so there is no home folder to install into."
        } else {
            "nomo setup: HOME is not set, so there is no home folder to install into."
        })
    } else if !std::path::Path::new(&home).is_absolute() {
        Some("nomo setup: the home folder (HOME) is not an absolute path, so nothing was written.")
    } else {
        None
    }
}

/// `nomo setup <args>`.
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let out = Out::default();
    if let Some(problem) = home_problem() {
        out.err(problem);
        return 1;
    }
    let root = crate::cli::plugin_root();
    match args.split_first() {
        Some((leg, rest)) if leg == "cursor-install" => cursor::main(out, &root, rest),
        Some((leg, rest)) if leg == "devin-install" => devin::main(out, &root, rest),
        Some((leg, rest)) if leg == "muse-install" => muse::main(out, &root, rest),
        Some((leg, rest)) if leg == "antigravity-install" => antigravity::main(out, &root, rest),
        Some((leg, rest)) if leg == "opencode-install" => opencode::main(out, &root, rest),
        _ => flow::main(&args),
    }
}

#[cfg(test)]
mod tests {
    use crate::base::fsx::testdir::TestDir;

    /// The two-rename swap parks under a per-run name: a `<b>.swap` some earlier run left (the old fixed name)
    /// never blocks it, and nothing is left parked after a clean swap.
    #[test]
    fn the_two_rename_swap_parks_under_its_own_name() {
        let dir = TestDir::new("two-renames");
        let root = dir.path().to_string_lossy().into_owned();
        let (a, b) = (format!("{root}/a"), format!("{root}/b"));
        for (d, f) in [(&a, "new"), (&b, "old"), (&format!("{b}.swap"), "stale")] {
            assert!(std::fs::create_dir_all(d).is_ok());
            assert!(std::fs::write(format!("{d}/which"), f).is_ok());
        }
        assert!(matches!(
            super::two_renames(&a, &b),
            Ok(super::Swapped::Done)
        ));
        let read = |d: &str| std::fs::read_to_string(format!("{d}/which")).ok();
        assert_eq!(
            (read(&a).as_deref(), read(&b).as_deref()),
            (Some("old"), Some("new"))
        );
        assert_eq!(
            super::dir_names(&root),
            vec!["a".to_owned(), "b".to_owned(), "b.swap".to_owned()]
        );
    }
}
