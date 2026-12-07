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

/// The text of `path` (invalid UTF-8 replaced, as Node's `readFileSync(…, "utf8")`), or `None`.
pub fn read_text(path: &str) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `nomo setup <args>`.
pub fn main(args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    let args: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let out = Out::default();
    let root = crate::cli::plugin_root();
    match args.split_first() {
        Some((leg, rest)) if leg == "cursor-install" => cursor::main(out, &root, rest),
        Some((leg, rest)) if leg == "devin-install" => devin::main(out, &root, rest),
        Some((leg, rest)) if leg == "antigravity-install" => antigravity::main(out, &root, rest),
        Some((leg, rest)) if leg == "opencode-install" => opencode::main(out, &root, rest),
        _ => flow::main(&args),
    }
}
