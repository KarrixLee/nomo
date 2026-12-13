//! The hook side of a resolve frame: the card a hook saw answered at the terminal, handed to the helper's
//! courier so it is retired even when the hook does not live to send it (no TypeScript counterpart).
//!
//! WHY. Claude Code on Windows kills the permission hook right after a terminal No, about a second before
//! its own `POST /v1/cc/decision/resolve` would land; the phone then kept a live card until the helper's
//! hold prune noticed the dead holder (up to a 5 s sweep). So, FIRST, before any trace line, the hook leaves
//! a tiny resolve frame in `outbox/` (one atomic write, no wait, no network); the courier's folder watch
//! picks it up in milliseconds and sends it on its warm connection. Then the hook gives a resolve-capable
//! live helper up to 300 ms (`Seams::resolve_claim_grace`, looking every [`RESOLVE_CLAIM_POLL`]) to claim
//! it, and takes it back if it is still there: a frame the hook takes back is resolved by the hook itself,
//! exactly as before; one the courier claimed is the courier's. The claim on both sides is deleting the
//! file, so in the normal case only one of them sends (two resolves at once can both find the worker's
//! record pending and push the phone twice). A courier that will not send a frame (another pairing, none)
//! leaves it for the hook to take back, so "gone" always means "sent". One design on every OS.
//!
//! NO HELPER. The hook takes its frame straight back (no wait) and resolves directly. A hook killed with no
//! helper leaves the frame: the next helper sends it if it is younger than `OUTBOX_RESOLVE_EXPIRE_MS`, or
//! deletes it, and its hold prune resolves the card from the `.hold` marker either way.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use super::frame::{NewResolveFrame, write_resolve_frame};
use super::route::{FallbackReason, note_fallback, outbox_dir_problem};
use crate::base::fsx;
use crate::base::paths::StatePaths;
use crate::base::seams::OutboxMode;
use crate::base::version::{PLUGIN_VERSION, version_outranks};
use crate::helper::ownership::{holder_is_live, read_pidfile};

/// How often a hook looks whether the courier has claimed its frame while it waits (an `lstat` each).
pub const RESOLVE_CLAIM_POLL: Duration = Duration::from_millis(15);
/// The oldest helper whose courier sends resolve frames (an older one leaves them alone).
pub const RESOLVE_MIN_HELPER_VERSION: &str = "2.5.8";

/// A resolve frame this hook left in the outbox.
#[derive(Debug)]
pub struct QueuedResolve(PathBuf);

/// Why no resolve frame was written: the hook resolves directly, and its `resolve-frame` line says why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// `NOMO_OUTBOX=0` or the `no-outbox` file.
    Switch,
    /// A state folder this user may not leave files in (`outbox_dir_problem`).
    Untrusted,
    WriteFailed,
}

impl Refused {
    pub const fn as_str(self) -> &'static str {
        match self {
            Refused::Switch => "switch",
            Refused::Untrusted => "untrusted",
            Refused::WriteFailed => "write-failed",
        }
    }
}

/// Who sends the resolve.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// The hook took its frame back: it resolves directly.
    Hook,
    /// The courier claimed it.
    Courier,
}

/// Leave a resolve frame, FIRST thing after a terminal answer: one atomic write, nothing else on the way
/// (the outbox switch and the folder check are a few `lstat`s). Refused when the outbox may not be used or
/// the write failed (a fallback line is counted where a session frame's would be): the hook resolves directly.
///
/// # Errors
///
/// Why no frame was written.
pub fn queue_resolve(
    paths: &StatePaths,
    mode: OutboxMode,
    uid: Option<u32>,
    frame: &NewResolveFrame<'_>,
) -> Result<QueuedResolve, Refused> {
    if mode == OutboxMode::Off || fsx::flag_exists(&paths.no_outbox()) {
        note_fallback(paths, FallbackReason::Switch);
        return Err(Refused::Switch);
    }
    if outbox_dir_problem(paths, uid).is_some() {
        return Err(Refused::Untrusted);
    }
    write_resolve_frame(paths, frame)
        .map(|name| QueuedResolve(paths.outbox_dir().join(name)))
        .map_err(|_| {
            note_fallback(paths, FallbackReason::WriteFailed);
            Refused::WriteFailed
        })
}

impl QueuedResolve {
    /// May a courier claim this frame? A live helper that sends resolve frames, or `NOMO_OUTBOX=force`:
    /// then the hook waits for the claim (at most its grace) before taking it back. Otherwise the reason is counted as
    /// a session frame's fallback would be, and the hook takes it back at once. Runs AFTER the write. Only a
    /// matter of speed: a courier that does not know resolve frames leaves them alone, so a wrong guess
    /// costs the grace, never the resolve.
    pub fn courier_may_claim(&self, paths: &StatePaths, mode: OutboxMode) -> bool {
        if mode == OutboxMode::Force {
            return true;
        }
        let reason = match read_pidfile(&paths.watchdog_pid()) {
            Some(helper) if holder_is_live(&helper) => {
                let version = helper.version.as_deref();
                if version == Some(PLUGIN_VERSION)
                    || !version_outranks(RESOLVE_MIN_HELPER_VERSION, version)
                {
                    return true;
                }
                FallbackReason::OldHelper
            }
            _ => FallbackReason::NoHelper,
        };
        note_fallback(paths, reason);
        false
    }

    /// The courier has claimed it: the file is gone. Any other answer (still there, unreadable) is not a
    /// claim.
    pub fn claimed(&self) -> bool {
        std::fs::symlink_metadata(&self.0).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }

    /// Take the frame back if the courier has not claimed it. Only a clean delete is the hook's claim; a
    /// frame already gone is the courier's. Any other error (a Windows scanner holding the file) cannot tell
    /// who has it, so the hook resolves as well: a second resolve beats a lost one.
    pub fn take_back(self) -> Claim {
        match std::fs::remove_file(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Claim::Courier,
            Ok(()) | Err(_) => Claim::Hook,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::clock::UnixMillis;
    use crate::base::fsx::testdir::TestDir;
    use crate::outbox::frame::{FrameCheck, check_outbox_frame};

    fn frame() -> NewResolveFrame<'static> {
        NewResolveFrame::new(
            "R1",
            "0123456789abcdef0123456789abcdef",
            "2.5.8",
            UnixMillis(1_700_000_000_000),
        )
    }

    /// The frame lands as a resolve the courier judges sendable; taken back it is the hook's, and once
    /// gone (the courier's delete) it is the courier's.
    #[test]
    fn a_queued_resolve_is_taken_back_unless_the_courier_claimed_it() {
        let dir = TestDir::new("resolve-queue");
        let paths = StatePaths::at(dir.path());
        let queued = queue_resolve(&paths, OutboxMode::Normal, None, &frame()).unwrap();
        let text = std::fs::read_to_string(&queued.0).unwrap();
        assert!(
            matches!(check_outbox_frame(&text), FrameCheck::Resolve(r) if r.request_id == "R1")
        );
        let path = queued.0.clone();
        assert!(!queued.claimed());
        assert_eq!(queued.take_back(), Claim::Hook);
        assert!(!path.exists());

        let queued = queue_resolve(&paths, OutboxMode::Normal, None, &frame()).unwrap();
        std::fs::remove_file(&queued.0).unwrap(); // the courier's claim
        assert!(queued.claimed());
        assert_eq!(queued.take_back(), Claim::Courier);
    }

    /// The switch writes nothing and counts its fallback; with no helper the hook does not wait, and the
    /// fallback says why.
    #[test]
    fn the_switch_and_a_missing_helper_send_the_hook_direct() {
        let dir = TestDir::new("resolve-switch");
        let paths = StatePaths::at(dir.path());
        assert_eq!(
            queue_resolve(&paths, OutboxMode::Off, None, &frame()).err(),
            Some(Refused::Switch)
        );
        assert!(!paths.outbox_dir().exists());
        let queued = queue_resolve(&paths, OutboxMode::Normal, None, &frame()).unwrap();
        assert!(!queued.courier_may_claim(&paths, OutboxMode::Normal));
        assert!(queued.courier_may_claim(&paths, OutboxMode::Force));
        assert_eq!(
            std::fs::read_to_string(paths.outbox_fallbacks()).unwrap(),
            "switch\nno-helper\n"
        );
    }
}
