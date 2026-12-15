//! The route decision: may this hook leave its frame in the outbox, or must it upload directly
//! (`outbox.ts` `outboxRoute`, `helperCanDrain`, `outboxDirProblem`, `noteFallback`, `sessionFrameFiles`).

use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use serde::Serialize;

use super::frame::{self, FrameCheck};
use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::jsstr::js_parse_int;
use crate::base::paths::StatePaths;
use crate::base::seams::OutboxMode;
use crate::base::trace::TraceFile;
use crate::base::version::{PLUGIN_VERSION, version_core};
use crate::helper::ownership::HelperStatus;

/// At or past this many files in the outbox, hooks upload directly.
pub const OUTBOX_MAX_FILES: usize = 200;
/// The oldest helper build that drains the outbox; an older (or unreadable) one would leave frames
/// sitting until the stuck check.
pub const OUTBOX_MIN_HELPER_VERSION: &str = "2.5.4";
/// One upload's wait behind another (5 s) plus its own (5 s), plus slack: a frame older than this means
/// the courier is stuck.
pub const OUTBOX_STUCK_MS: i64 = 15_000;
/// The fallback-reason log stops growing past this; the courier drains it into its stats line.
pub const FALLBACK_LOG_MAX_BYTES: u64 = 16 * 1024;

/// Why a hook uploaded directly; the courier counts exactly these lines of the fallback log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// `NOMO_OUTBOX=0` or the `no-outbox` file.
    Switch,
    /// No live helper was confirmed this run (one just spawned does not count).
    NoHelper,
    /// The confirmed helper is older than [`OUTBOX_MIN_HELPER_VERSION`].
    OldHelper,
    /// A frame the courier would send has waited past [`OUTBOX_STUCK_MS`].
    Stuck,
    /// [`OUTBOX_MAX_FILES`] files wait.
    Full,
    /// Writing the frame file failed.
    WriteFailed,
}

impl FallbackReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            FallbackReason::Switch => "switch",
            FallbackReason::NoHelper => "no-helper",
            FallbackReason::OldHelper => "old-helper",
            FallbackReason::Stuck => "stuck",
            FallbackReason::Full => "full",
            FallbackReason::WriteFailed => "write-failed",
        }
    }
}

/// `helperCanDrain`: our own build always can (a dev build reports `0.0.0-dev`); otherwise the helper
/// must be [`OUTBOX_MIN_HELPER_VERSION`] or newer. Unknown or unparseable: no.
pub fn helper_can_drain(version: Option<&str>) -> bool {
    let Some(version) = version else {
        return false;
    };
    if version == PLUGIN_VERSION {
        return true;
    }
    let (Some(a), Some(b)) = (
        version_core(version),
        version_core(OUTBOX_MIN_HELPER_VERSION),
    ) else {
        return false;
    };
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0.0);
        let y = b.get(i).copied().unwrap_or(0.0);
        if (x - y).abs() > 0.0 {
            return x > y;
        }
    }
    true
}

/// `outboxDirProblem`: why this state directory must not hold an outbox (`"state:owner"`,
/// `"outbox:link"`, …), or `None` when it may. The state dir, `outbox/` and `outbox-locks/` must be real
/// directories (not links) owned by `uid`; the two subdirectories may be absent. A helper run as another
/// user (an agent under `sudo` keeping HOME) must not plant or move files in someone else's directory.
///
/// Windows has no uid, so `uid` is not compared there, given or not: a link is any reparse point (a junction
/// included), and the folders are private by the Windows privacy rule (base/fsx.rs), which the state-folder
/// guard checks on the root before any entry gets here. Refusing every folder there instead would only send
/// every frame direct, with no gain in privacy.
pub fn outbox_dir_problem(paths: &StatePaths, uid: Option<u32>) -> Option<String> {
    #[cfg(windows)]
    let _ = uid;
    let check = |name: &str, path: &Path, may_be_absent: bool| -> Option<String> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if fsx::is_link(&meta) => Some(format!("{name}:link")),
            Ok(meta) if !meta.is_dir() => Some(format!("{name}:not-dir")),
            #[cfg(unix)]
            Ok(meta) => uid
                .filter(|u| meta.uid() != *u)
                .map(|_| format!("{name}:owner")),
            #[cfg(windows)]
            Ok(_) => None,
            Err(e) if may_be_absent && e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(format!("{name}:unreadable")),
        }
    };
    check("state", paths.root(), false)
        .or_else(|| check("outbox", &paths.outbox_dir(), true))
        .or_else(|| check("locks", &paths.outbox_locks_dir(), true))
}

#[derive(Serialize)]
struct StuckTrace {
    event: &'static str,
    stuck: usize,
    files: usize,
    #[serde(rename = "oldestMs")]
    oldest_ms: i64,
}

/// `outboxRoute`: ALL of these must hold, else the hook uploads directly:
/// 1. the kill switch is off (`NOMO_OUTBOX=0` or the `no-outbox` file → [`FallbackReason::Switch`]);
/// 2. a live helper was CONFIRMED this run, unless `NOMO_OUTBOX=force`;
/// 3. it is new enough to drain the outbox, unless `NOMO_OUTBOX=force`;
/// 4. fewer than [`OUTBOX_MAX_FILES`] files wait;
/// 5. no plain frame file the courier WOULD send is older than [`OUTBOX_STUCK_MS`] (age from the name; a
///    name from the future never counts, nor a held end, nor a file of another format — a newer helper's
///    is left for up to 24 h and must not force every hook direct for a day).
///
/// The first stuck detection of an episode writes one `outbox-stuck` trace line.
///
/// # Errors
///
/// The [`FallbackReason`] of the first rule that fails.
pub fn outbox_route(
    paths: &StatePaths,
    mode: OutboxMode,
    helper: Option<&HelperStatus>,
    now: UnixMillis,
    trace: &TraceFile,
) -> Result<(), FallbackReason> {
    if mode == OutboxMode::Off || fsx::flag_exists(&paths.no_outbox()) {
        return Err(FallbackReason::Switch);
    }
    if mode != OutboxMode::Force {
        let Some(helper) = helper.filter(|h| h.confirmed) else {
            return Err(FallbackReason::NoHelper);
        };
        if !helper_can_drain(helper.version.as_deref()) {
            return Err(FallbackReason::OldHelper);
        }
    }
    let dir = paths.outbox_dir();
    let mut files = 0usize;
    let mut stuck = 0usize;
    let mut oldest: Option<i64> = None;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(frame::parse_outbox_name)
            else {
                continue;
            };
            files += 1;
            if !name.held && now.0 - name.written_at > OUTBOX_STUCK_MS {
                // Read only files already past the stuck age, which a healthy outbox never has.
                let sendable = frame::read_outbox_frame_text(&entry.path()).is_ok_and(|text| {
                    matches!(frame::check_outbox_frame(&text), FrameCheck::Send(_))
                });
                if !sendable {
                    continue;
                }
                stuck += 1;
                oldest = Some(oldest.map_or(name.written_at, |o| o.min(name.written_at)));
            }
        }
    }
    if files >= OUTBOX_MAX_FILES {
        return Err(FallbackReason::Full);
    }
    if let Some(oldest) = oldest {
        trace_stuck_once(paths, oldest, stuck, files, now, trace);
        return Err(FallbackReason::Stuck);
    }
    Ok(())
}

/// One `outbox-stuck` line per stuck EPISODE across hook processes: `outbox-stuck` holds the `writtenAt`
/// of the oldest stuck file already reported, so it never re-traces, and a later episode (whose oldest
/// file is newer) does.
fn trace_stuck_once(
    paths: &StatePaths,
    oldest: i64,
    stuck: usize,
    files: usize,
    now: UnixMillis,
    trace: &TraceFile,
) {
    let marked = fsx::read_limited(&paths.outbox_stuck(), 64)
        .ok()
        .and_then(|t| js_parse_int(&t));
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let oldest_f = oldest as f64;
    if marked.is_some_and(|m| m >= oldest_f) {
        return;
    }
    if fsx::atomic_write(
        &paths.outbox_stuck(),
        oldest.to_string().as_bytes(),
        Some(MODE_OWNER_ONLY),
    )
    .is_ok()
    {
        trace.write(
            now,
            &StuckTrace {
                event: "outbox-stuck",
                stuck,
                files,
                oldest_ms: now.0 - oldest,
            },
        );
    }
}

/// `noteFallback`: one line per direct-upload fallback for the courier's stats, appended 0600, never
/// through a link or into anything but a regular file, and not past [`FALLBACK_LOG_MAX_BYTES`].
pub fn note_fallback(paths: &StatePaths, reason: FallbackReason) {
    // Another user's file at the name (root's, from an old sudo run) is replaced, never skipped (NOM-266).
    let Some(mut file) = fsx::open_own_append(&paths.outbox_fallbacks()) else {
        return;
    };
    if file
        .metadata()
        .is_ok_and(|m| m.len() < FALLBACK_LOG_MAX_BYTES)
    {
        let _ = file.write_all(format!("{}\n", reason.as_str()).as_bytes());
    }
}

/// `sessionFrameFiles`: the frame files (plain and held) of `session_id`. Reads only frame files.
pub fn session_frame_files(paths: &StatePaths, session_id: &str) -> Vec<String> {
    let dir = paths.outbox_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            frame::parse_outbox_name(&name)?;
            let text = frame::read_outbox_frame_text(&entry.path()).ok()?;
            match frame::check_outbox_frame(&text) {
                FrameCheck::Send(f) if f.session_id == session_id => Some(name),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::fsx::testdir::TestDir;
    #[cfg(unix)]
    use crate::base::procs::Pid;

    #[cfg(unix)]
    fn confirmed(version: &str) -> HelperStatus {
        HelperStatus {
            confirmed: true,
            version: Some(version.to_owned()),
            pid: Some(Pid(1)),
        }
    }

    #[test]
    fn drain_versions() {
        assert!(helper_can_drain(Some(PLUGIN_VERSION)));
        assert!(helper_can_drain(Some("2.5.4")));
        assert!(helper_can_drain(Some("2.10.0")));
        assert!(helper_can_drain(Some("2.5.4+codex.1")));
        assert!(!helper_can_drain(Some("2.5.3")));
        assert!(!helper_can_drain(Some("garbage")));
        assert!(!helper_can_drain(None));
    }

    /// Windows (NOM-326): no uid to compare, given or not, and a junction where a folder belongs is a link.
    #[cfg(windows)]
    #[test]
    fn windows_outbox_folders_refuse_junctions_and_compare_no_uid() {
        let dir = TestDir::new("route-win");
        let paths = StatePaths::at(dir.path().join("cc"));
        std::fs::create_dir(paths.root()).unwrap();
        assert_eq!(outbox_dir_problem(&paths, None), None);
        assert_eq!(outbox_dir_problem(&paths, Some(u32::MAX)), None);
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        crate::base::fsx::testdir::junction(&paths.outbox_locks_dir(), &elsewhere);
        assert_eq!(
            outbox_dir_problem(&paths, Some(u32::MAX)).as_deref(),
            Some("locks:link")
        );
        std::fs::create_dir(paths.outbox_dir()).unwrap();
        std::fs::remove_dir(paths.outbox_locks_dir()).unwrap(); // the junction itself, never its target
        assert!(elsewhere.is_dir());
        assert_eq!(outbox_dir_problem(&paths, None), None);
    }

    #[cfg(unix)] // Windows: compares folder owners, which Windows has no uid for
    #[test]
    fn route_rules() {
        let dir = TestDir::new("route");
        let paths = StatePaths::at(dir.path());
        let trace = TraceFile::new(paths.session_trace());
        let now = UnixMillis(1_700_000_100_000);
        let ok = confirmed("2.5.4");
        assert_eq!(
            outbox_route(&paths, OutboxMode::Off, Some(&ok), now, &trace),
            Err(FallbackReason::Switch)
        );
        assert_eq!(
            outbox_route(&paths, OutboxMode::Normal, None, now, &trace),
            Err(FallbackReason::NoHelper)
        );
        assert_eq!(
            outbox_route(
                &paths,
                OutboxMode::Normal,
                Some(&confirmed("2.5.3")),
                now,
                &trace
            ),
            Err(FallbackReason::OldHelper)
        );
        assert_eq!(
            outbox_route(&paths, OutboxMode::Force, None, now, &trace),
            Ok(())
        );
        assert_eq!(
            outbox_route(&paths, OutboxMode::Normal, Some(&ok), now, &trace),
            Ok(())
        );
        std::fs::create_dir_all(paths.outbox_dir()).unwrap();
        // An old file the courier would NOT send (another format) never counts as stuck.
        std::fs::write(
            paths.outbox_dir().join("1700000000000-1-0.json"),
            r#"{"v":9}"#,
        )
        .unwrap();
        assert_eq!(
            outbox_route(&paths, OutboxMode::Normal, Some(&ok), now, &trace),
            Ok(())
        );
        std::fs::write(paths.no_outbox(), "").unwrap();
        assert_eq!(
            outbox_route(&paths, OutboxMode::Normal, Some(&ok), now, &trace),
            Err(FallbackReason::Switch)
        );
        assert_eq!(outbox_dir_problem(&paths, None), None);
        assert_eq!(
            outbox_dir_problem(&paths, Some(u32::MAX)).as_deref(),
            Some("state:owner")
        );
        note_fallback(&paths, FallbackReason::Full);
        note_fallback(&paths, FallbackReason::Stuck);
        assert_eq!(
            std::fs::read_to_string(paths.outbox_fallbacks()).unwrap(),
            "full\nstuck\n"
        );
    }
}
