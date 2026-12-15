//! The plugin copy built into the Windows engine (NOM-378): `nomo setup --from-engine` fills `~/.nomo` from it,
//! and Nomo Desktop's own runs on Windows use nothing else.
//!
//! Why inside the engine: Nomo Desktop fills `~/.nomo` from an app's plugin copy. On the Mac that copy is in the
//! app bundle, which an update swaps whole. On Windows it was `{app}\plugin`, which the installer wrote and
//! neither later update path replaced (`nomo update`'s signed download, a newer plugin's `desktop-update`): the
//! next refresh paired the old plugin with the new engine. Built in, the copy is part of `nomo.exe`'s bytes. It
//! moves with the engine in the same rename, under the same SHA-256 (the signed update file, `SHA256SUMS`, the
//! installer's baked hash), with the same roll-back: no second download, no second folder to keep in step, and
//! nothing that can be half updated.
//!
//! The table is `plugin/` as the build saw it, without `bin/` (build.rs `plugin_table`, ~370 KB, Windows builds and
//! tests only); tools/check-shipped-binaries.sh holds a release's `plugin/` to the binary commit's.

use std::io;
use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/plugin_files.rs"));

/// The file whose presence makes a plugin folder one (`Ctx::fillable` asks a folder the same).
pub const MARK_FILE: &str = "scripts/run.sh";

/// Does this engine carry a whole copy? Only the Windows engine does.
pub fn carried() -> bool {
    FILES.iter().any(|(rel, _)| *rel == MARK_FILE)
}

/// Write the copy into `dest`, a folder this run made for it (the caller builds `~/.nomo` beside the old one and
/// swaps it in whole, `Ctx::copy_from_app`).
///
/// # Errors
///
/// The first folder or file that could not be written.
pub fn write(dest: &Path) -> io::Result<()> {
    for (rel, bytes) in FILES {
        let path = dest.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;

    /// The table is the plugin folder, byte for byte, without `bin/` and with its dot-folders.
    #[test]
    fn the_copy_is_the_plugin_folder_without_bin() {
        assert!(carried());
        let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugin");
        for rel in [
            ".claude-plugin/plugin.json",
            "scripts/run.sh",
            "dist/opencode.js",
        ] {
            let built = FILES.iter().find(|(r, _)| *r == rel).map(|(_, b)| *b);
            assert_eq!(
                built,
                std::fs::read(plugin.join(rel)).ok().as_deref(),
                "{rel}"
            );
        }
        assert!(FILES.iter().all(|(rel, _)| !rel.starts_with("bin/")));
        assert!(FILES.iter().all(|(rel, _)| !rel.contains('\\')));
    }

    /// The table is exactly what git tracks in plugin/ but bin/, dotfiles included: the Mac app's copy is
    /// `git archive`'s, so the two apps never carry different plugins, and nothing untracked rides along. Outside
    /// CI it is skipped where git cannot list the tree (no git, an exported source); in CI that fails it.
    #[test]
    fn the_table_is_what_git_tracks() {
        let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugin");
        let listed = std::process::Command::new("git")
            .arg("-C")
            .arg(&plugin)
            .args(["ls-files", "-z", "."])
            .output();
        let out = match listed {
            Ok(out) if out.status.success() => out,
            failed => {
                assert!(
                    crate::base::paths::process_env("CI").is_none(),
                    "git ls-files plugin failed in CI: {}",
                    failed.map_or_else(
                        |e| e.to_string(),
                        |o| String::from_utf8_lossy(&o.stderr).into_owned()
                    )
                );
                return;
            }
        };
        let mut tracked: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|rel| !rel.is_empty() && !rel.starts_with("bin/"))
            .map(str::to_owned)
            .collect();
        tracked.sort();
        let table: Vec<&str> = FILES.iter().map(|(rel, _)| *rel).collect();
        let missing: Vec<&String> = tracked
            .iter()
            .filter(|t| !table.contains(&t.as_str()))
            .collect();
        let extra: Vec<&&str> = table
            .iter()
            .filter(|rel| !tracked.iter().any(|t| t == **rel))
            .collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "tracked but not in the table: {missing:?}; in the table but not tracked: {extra:?}"
        );
    }

    #[test]
    fn write_puts_every_file_in_place() {
        let dir = TestDir::new("engine-copy-write");
        let dest = dir.path().join("plugin");
        assert!(write(&dest).is_ok());
        for (rel, bytes) in FILES {
            assert_eq!(
                std::fs::read(dest.join(rel)).ok().as_deref(),
                Some(*bytes),
                "{rel}"
            );
        }
    }
}
