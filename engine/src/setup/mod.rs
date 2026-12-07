//! `nomo setup`: the agent setup that `npx nomo-ai` ran in JavaScript until 2.5.7 (NOM-340), now in the
//! engine so the Mac app's first launch, the Windows installer and `npx nomo-ai` (a thin bootstrap that
//! fetches this binary and runs `nomo setup "$@"`) all run the same code, with no Node needed.
//!
//!   nomo setup [options]                        the installer (`bin/nomo-ai.mjs` before 2.5.7): flow.rs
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
pub mod flow;
pub mod jsonfile;
pub mod out;
pub mod picker;
pub mod style;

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

/// Swap two folders in one step: `renameatx_np(RENAME_SWAP)` on macOS, `renameat2(RENAME_EXCHANGE)` on Linux
/// (rustix, no `unsafe`). A filesystem that cannot exchange (EINVAL/ENOTSUP/ENOSYS) gets the two-rename swap.
///
/// # Errors
///
/// The rename's own error; both folders are as they were.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn exchange(a: &str, b: &str) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;
    match renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(()),
        Err(e) if e == Errno::INVAL || e == Errno::NOTSUP || e == Errno::NOSYS => two_renames(a, b),
        Err(e) => Err(e.into()),
    }
}

/// # Errors
///
/// See [`two_renames`].
///
/// Elsewhere (Windows: no folder exchange; NOM-341 decides the Windows app's copy) the two-rename swap.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn exchange(a: &str, b: &str) -> std::io::Result<()> {
    two_renames(a, b)
}

/// `b` → `b.swap`, `a` → `b`, `b.swap` → `a`, rolled back on a failure.
///
/// # Errors
///
/// The failed rename (and a failed roll-back, naming where `b` is).
/// Not atomic: a kill between the first
/// two leaves no `b` for an instant, which `Ctx::finish_interrupted` (checkout.rs) cannot repair (the old copy sits at
/// `b.swap`); only used where the kernel offers no exchange.
pub fn two_renames(a: &str, b: &str) -> std::io::Result<()> {
    let parked = format!("{b}.swap");
    std::fs::rename(b, &parked)?;
    if let Err(e) = std::fs::rename(a, b) {
        return Err(match std::fs::rename(&parked, b) {
            Ok(()) => e,
            Err(r) => std::io::Error::other(format!(
                "{e}; and putting {b} back failed: {r} (it is at {parked})"
            )),
        });
    }
    std::fs::rename(&parked, a)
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
        Some((leg, rest)) if leg == "antigravity-install" => antigravity::main(out, &root, rest),
        Some((leg, rest)) if leg == "opencode-install" => opencode::main(out, &root, rest),
        _ => flow::main(&args),
    }
}
