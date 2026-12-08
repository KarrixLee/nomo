//! Keeps the version-stable `hook-shim.sh` installed and its stamp current, on every engine start (plan
//! 4.1, NOM-245). The twin of `plugin/scripts/run.sh`'s HOOK-SHIM UPKEEP block: hook lines now start the
//! binary directly and no longer pass through `run.sh`, and without this a fresh install would never get a
//! shim, so the first update would bring back the stale-daemon outage (`reference_plugin_version_pinned_paths`:
//! a Codex daemon holds a deleted plugin root for days and every hook dies with 127). TypeScript had no
//! twin: every TypeScript start went through `run.sh`.
//!
//! Same rules as `run.sh`, and the same files: the stamp is `"<rev> <root>"` (the root last, so a path with
//! spaces survives), the shim is written first (0700) and the stamp second (0600), both atomically, in a
//! 0700 folder. Nothing is written when nothing changed: one stamp read and one or two stats per start.

use std::path::Path;

use crate::base::fsx;
use crate::base::paths::{EnvLookup, StatePaths};

/// `NOMO_SHIM_REV` in `run.sh`: the revision of `scripts/hook-shim.sh` this plugin installs. A behaviour
/// case pins the two equal (BS-NEW-100); bump both whenever `hook-shim.sh` changes. 7 since NOM-250 (the shim
/// asks run.sh before it execs an unproven binary); 8 since D98 (only its own stamp, only a root whose run.sh
/// it owns); 9 since NOM-337 (`usage` in its entry whitelist). 6 skipped 5: an unreleased dev build installed a rev-5
/// shim on real machines, and a 5 would tie with it and never replace it (see `run.sh`).
pub const SHIM_REV: u32 = 9;

/// A stamp is one short line; anything longer is not ours and reads as junk.
const STAMP_LIMIT: usize = 4096;

/// Baked in by `build.rs` from `NOMO_DEV_BUILD=1` (tools/dev-bin.sh). Never set for a release.
pub const DEV_BUILD: bool = matches!(env!("NOMO_DEV_BUILD").as_bytes(), b"1");

/// Run the upkeep for this process: best-effort, silent, never fails the entry.
///
/// A DEV BUILD SKIPS IT. A developer runs `plugin/bin/nomo-…` by hand from a checkout, and the takeover rules
/// would then point the user's real stamp at that checkout (its binary is newer by rev), so the real Codex
/// `notify` and every shim fallback would start running a dev build. No path rule can tell a dev checkout
/// from `~/.nomo` (a full clone, `engine/` included), so the build marks itself instead. `NOMO_DEV_UPKEEP=1`
/// turns it back on, for the behaviour suite's sandboxes.
///
/// `force` reinstalls whatever the stamp says: the state folder was just tightened after being open to
/// other users (plan D98), so a shim and stamp found there may be another user's plant.
///
/// WHATEVER HAPPENS, A SHIM OR STAMP THAT IS NOT OURS IS NEVER LEFT IN PLACE (NOM-266). The install can be
/// skipped (a dev build, no HOME, an argv[0] that names no plugin root, a root without `hook-shim.sh`, a
/// failed write), and a skipped forced reinstall would keep exactly the plant it was forced to replace. No
/// shim is better than one we cannot vouch for: it is only the hook lines' last fallback, and the next start
/// that can install puts ours back.
pub fn keep_shim_current(env: &impl EnvLookup, force: bool) {
    let paths = StatePaths::from_env(env);
    let shim = paths.root().join("hook-shim.sh");
    let stamp = paths.root().join("hook-shim.stamp");
    install_if_due(env, &paths, &shim, &stamp, force);
    // Only in an absolute state folder: the guard refuses a relative one before any entry gets here, and a
    // name relative to the cwd would be the agent's project.
    if paths.root().is_absolute() {
        if !is_own_file(&shim, true) {
            fsx::remove_if_present(&shim);
        }
        if !is_own_file(&stamp, false) {
            fsx::remove_if_present(&stamp);
        }
    }
}

fn install_if_due(
    env: &impl EnvLookup,
    paths: &StatePaths,
    shim: &Path,
    stamp_path: &Path,
    force: bool,
) {
    if DEV_BUILD && env("NOMO_DEV_UPKEEP").as_deref() != Some("1") {
        return;
    }
    if env("HOME").is_none_or(|h| h.is_empty()) {
        return;
    }
    let Some(argv0) = std::env::args_os().next() else {
        return;
    };
    let Some(root) = argv0.to_str().and_then(root_from_argv0) else {
        return;
    };
    // A stamp behind a link, or not a regular file, reads as no stamp (the state-file rule, D16/D75): the
    // install below then replaces the link itself, never writing through it.
    let stamp = fsx::read_state_prefix(stamp_path, STAMP_LIMIT).unwrap_or_default();
    let (rev, recorded) = parse_stamp(&stamp);
    let wanted = force
        || wants_install(is_own_file(shim, true), rev, recorded, root, |r| {
            is_executable(&Path::new(r).join("scripts/run.sh"))
        });
    let source = Path::new(root).join("scripts/hook-shim.sh");
    if !wanted || !source.is_file() {
        return;
    }
    install(paths.root(), shim, stamp_path, &source, root);
}

/// `<root>` when argv[0] is `<absolute root>/bin/nomo-<platform>`: the twin of `run.sh` taking its root from
/// `$0`, the only honest statement of which plugin copy is running (`PLUGIN_ROOT` may be the stale one). A
/// relative or differently shaped invocation records nothing: a relative root resolves to nothing from a
/// hook's cwd.
pub fn root_from_argv0(argv0: &str) -> Option<&str> {
    let (dir, name) = argv0.rsplit_once('/')?;
    if !name.starts_with("nomo-") {
        return None;
    }
    let root = dir.strip_suffix("/bin")?;
    root.starts_with('/').then_some(root)
}

/// `read -r rev root <stamp`: the first field, then the rest of the first line with the surrounding
/// blanks trimmed. A missing stamp is `("", "")`.
pub fn parse_stamp(text: &str) -> (&str, &str) {
    let line = text.split('\n').next().unwrap_or("");
    let line = line.trim_start_matches([' ', '\t']);
    match line.split_once([' ', '\t']) {
        Some((rev, rest)) => (rev, rest.trim_matches([' ', '\t'])),
        None => (line.trim_end_matches([' ', '\t']), ""),
    }
}

/// Should this start (re)install the shim and stamp? `run.sh`'s rules, in its order:
/// - no executable shim: install (a working older shim beats none; a newer `run.sh` re-upgrades it);
/// - another rev recorded: install only to move FORWARD, or over junk. Two versions are often installed at
///   once, and letting the older one rewrite the newer one's shim makes them fight on every hook;
/// - another root recorded: take it over only when that root is gone, or ours is STRICTLY newer (on a tie
///   the incumbent keeps it, or a Claude and a Codex hook of one version rewrite the stamp forever).
pub fn wants_install(
    shim_executable: bool,
    rev: &str,
    recorded: &str,
    root: &str,
    recorded_runs: impl FnOnce(&str) -> bool,
) -> bool {
    if !shim_executable {
        return true;
    }
    if rev != SHIM_REV.to_string() {
        if rev.is_empty() || !rev.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        // An out-of-range number fails the shell's `-gt` too: no install.
        return rev.parse::<u64>().is_ok_and(|r| u64::from(SHIM_REV) > r);
    }
    if recorded != root {
        return !recorded_runs(recorded) || newer(basename(root), basename(recorded));
    }
    false
}

/// `nomo_newer` in `run.sh` and `hook-shim.sh`: true when version `a` sorts strictly after `b`. Three
/// numeric components (a missing or non-numeric one is 0; `-…`/`+…` dropped first), then a plain version
/// outranks a prerelease of the same numbers. Never lexical: 1.7.10 must beat 1.7.9.
pub fn newer(a: &str, b: &str) -> bool {
    let mut x = a.split(['-', '+']).next().unwrap_or("");
    let mut y = b.split(['-', '+']).next().unwrap_or("");
    for _ in 0..3 {
        let (cx, rx) = x.split_once('.').unwrap_or((x, "0"));
        let (cy, ry) = y.split_once('.').unwrap_or((y, "0"));
        // A number the shell's test cannot read (too large) compares as neither greater nor smaller.
        if let (Some(p), Some(q)) = (component(cx), component(cy)) {
            if p > q {
                return true;
            }
            if p < q {
                return false;
            }
        }
        x = rx;
        y = ry;
    }
    if a.contains('-') {
        return false;
    }
    b.contains('-')
}

/// One version component as the shell reads it: empty or non-numeric is 0; too large is unreadable.
fn component(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Some(0);
    }
    s.parse().ok()
}

/// `${root##*/}`: the version folder's name.
fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The installed shim (`executable`) or stamp counts only when it is a REGULAR file of ours, the shim with an
/// execute bit (D98): never through a link (`lstat`), never another user's (one put there while the folder
/// was open to them). Anything else reads as none: the install replaces it, and a skipped install removes it.
/// An absent file is not ours either; removing it is a no-op.
#[cfg(unix)]
fn is_own_file(path: &Path, executable: bool) -> bool {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && m.uid() == rustix::process::geteuid().as_raw()
            && (!executable || m.permissions().mode() & 0o111 != 0)
    })
}

/// `[ -x path ]` for a file: it exists (through links, as the shell's test) with an execute bit. For a
/// plugin root's `run.sh` (a plugin cache may be linked), never for the state folder's shim.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Windows: no shell shim runs there until the Claude Code hook path is built (NOM-333), so neither file
/// counts, and a leftover one is removed.
#[cfg(windows)]
fn is_own_file(_path: &Path, _executable: bool) -> bool {
    false
}

#[cfg(windows)]
fn is_executable(_path: &Path) -> bool {
    false
}

/// Shim first, stamp second: a crash between them leaves a stale stamp, which only re-runs this next
/// time; the reverse order would advertise a shim that is not there yet. Every step is best-effort.
fn install(dir: &Path, shim: &Path, stamp: &Path, source: &Path, root: &str) {
    // 0700 on the folder too, as run.sh does even when it exists: it holds config.json, the pairing key
    // the whole end-to-end encryption rests on. An existing folder was already made a real 0700 folder of
    // ours by the state-folder guard (plan D93, D94) before this ran; never `chmod` it by name here, which
    // would follow a link planted at that name.
    let _ = fsx::create_private_dir_all(dir);
    let Ok(bytes) = std::fs::read(source) else {
        return;
    };
    if fsx::atomic_write(shim, &bytes, Some(0o700)).is_err() {
        return;
    }
    // A failed stamp write only re-runs the install next time (the shim is already in place).
    let _ = fsx::atomic_write(
        stamp,
        format!("{SHIM_REV} {root}\n").as_bytes(),
        Some(fsx::MODE_OWNER_ONLY),
    );
}

#[cfg(test)]
// Unix only for now: no shell shim runs on Windows until the Claude Code hook path is built (NOM-333).
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn root_comes_from_an_absolute_bin_path_only() {
        assert_eq!(
            root_from_argv0("/c/nomo/2.5.5/bin/nomo-darwin"),
            Some("/c/nomo/2.5.5")
        );
        assert_eq!(
            root_from_argv0("/r/plugin/bin/nomo-linux-x86_64"),
            Some("/r/plugin")
        );
        for bad in [
            "nomo-darwin",
            "bin/nomo-darwin",
            "./bin/nomo-darwin",
            "/bin/nomo-darwin",
            "/r/plugin/bin/nomo",
            "/r/plugin/target/nomo-darwin",
            "/r/plugin/bin/other",
        ] {
            assert_eq!(root_from_argv0(bad), None, "{bad}");
        }
    }

    #[test]
    fn stamp_fields_read_like_the_shell() {
        assert_eq!(parse_stamp(""), ("", ""));
        assert_eq!(parse_stamp("5 /a b/c\n"), ("5", "/a b/c"));
        assert_eq!(parse_stamp("  5\t /a/c  \nrest"), ("5", "/a/c"));
        assert_eq!(parse_stamp("5\n"), ("5", ""));
    }

    #[test]
    fn versions_compare_numerically_with_prereleases_below() {
        assert!(newer("1.7.10", "1.7.9"));
        assert!(!newer("1.7.9", "1.7.10"));
        assert!(newer("1.10.0", "1.9.9"));
        assert!(newer("2.5.5", "2.5.5-rc1"));
        assert!(!newer("2.5.5-rc1", "2.5.5"));
        assert!(!newer("2.5.5", "2.5.5"));
        assert!(newer("2.5.5", "junk"));
        assert!(!newer("2.5", "2.5.0"));
    }

    #[test]
    fn install_rules_follow_run_sh() {
        let ours = SHIM_REV.to_string();
        let alive = |_: &str| true;
        let gone = |_: &str| false;
        // Missing shim, junk or older rev: install. Newer rev: leave it.
        assert!(wants_install(false, &ours, "/r", "/r", alive));
        assert!(wants_install(true, "", "/r", "/r", alive));
        assert!(wants_install(true, "x", "/r", "/r", alive));
        assert!(wants_install(true, "4", "/r", "/r", alive));
        assert!(wants_install(
            true,
            &(SHIM_REV - 1).to_string(),
            "/r",
            "/r",
            alive
        ));
        assert!(!wants_install(
            true,
            &(SHIM_REV + 1).to_string(),
            "/r",
            "/r",
            alive
        ));
        assert!(!wants_install(
            true,
            "99999999999999999999999",
            "/r",
            "/r",
            alive
        ));
        // Same rev and root: nothing to do.
        assert!(!wants_install(true, &ours, "/r", "/r", alive));
        // Another root: only when it is gone or ours is strictly newer.
        assert!(wants_install(true, &ours, "/c/2.5.4", "/c/2.5.5", gone));
        assert!(wants_install(true, &ours, "/c/2.5.4", "/c/2.5.5", alive));
        assert!(!wants_install(true, &ours, "/a/2.5.5", "/b/2.5.5", alive));
        assert!(!wants_install(true, &ours, "/c/2.5.6", "/c/2.5.5", alive));
    }

    #[test]
    fn install_writes_the_shim_then_the_stamp_with_their_modes() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("shimupkeep");
        let root = dir.path().join("plugin");
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/hook-shim.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        let state = dir.path().join("cc");
        let root_text = root.to_str().unwrap();
        install(
            &state,
            &state.join("hook-shim.sh"),
            &state.join("hook-shim.stamp"),
            &root.join("scripts/hook-shim.sh"),
            root_text,
        );
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&state), 0o700);
        assert_eq!(mode(&state.join("hook-shim.sh")), 0o700);
        assert_eq!(mode(&state.join("hook-shim.stamp")), 0o600);
        assert_eq!(
            std::fs::read_to_string(state.join("hook-shim.stamp")).unwrap(),
            format!("{SHIM_REV} {root_text}\n")
        );
        assert!(is_executable(&state.join("hook-shim.sh")));
        assert!(is_own_file(&state.join("hook-shim.sh"), true));
        // D98: a link to an executable is not our shim, though `[ -x ]` (is_executable) says yes.
        let link = state.join("linked-shim.sh");
        std::os::unix::fs::symlink(state.join("hook-shim.sh"), &link).unwrap();
        assert!(is_executable(&link));
        assert!(!is_own_file(&link, true));
    }

    /// NOM-266: a forced reinstall (the folder was just found open to other users, D98) that cannot go ahead
    /// still never leaves a shim it cannot vouch for. This test binary's argv[0] is no `<root>/bin/nomo-…`,
    /// which is one of the early returns; a link at the name stands for another user's plant.
    #[test]
    fn a_forced_reinstall_that_cannot_run_removes_a_shim_that_is_not_ours() {
        use std::collections::HashMap;
        let dir = crate::base::fsx::testdir::TestDir::new("shimforce");
        let state = dir.path().join("cc");
        std::fs::create_dir_all(&state).unwrap();
        let elsewhere = dir.path().join("planted.sh");
        std::fs::write(&elsewhere, "#!/bin/sh\necho planted\n").unwrap();
        let shim = state.join("hook-shim.sh");
        let env_map: HashMap<&str, String> = [
            ("HOME", dir.path().to_string_lossy().into_owned()),
            ("NOMO_CC_DIR", state.to_string_lossy().into_owned()),
            ("NOMO_DEV_UPKEEP", "1".to_owned()),
        ]
        .into_iter()
        .collect();
        let env = |name: &str| env_map.get(name).cloned();
        let plant = || {
            let _ = std::fs::remove_file(&shim);
            std::os::unix::fs::symlink(&elsewhere, &shim).unwrap();
        };
        plant();
        keep_shim_current(&env, true);
        assert!(
            std::fs::symlink_metadata(&shim).is_err(),
            "the plant is gone"
        );
        assert!(elsewhere.exists(), "and what it pointed at is untouched");
        // Not forced: a shim that is not ours is still never kept when nothing can replace it.
        plant();
        keep_shim_current(&env, false);
        assert!(std::fs::symlink_metadata(&shim).is_err());
        // Ours stays.
        std::fs::write(&shim, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        keep_shim_current(&env, true);
        assert!(is_own_file(&shim, true));
    }
}
