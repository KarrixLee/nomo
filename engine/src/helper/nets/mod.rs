//! Each corrective and re-send net, one file each (`cc-watchdog.ts:464-3838`). `helper/sweep.rs` calls
//! them in the fixed order; a net never calls another net.

pub mod antigravity_settle;
pub mod cursor_question;
pub mod heartbeat;
pub mod hold_prune;
pub mod idle_reap;
pub mod interrupt;
pub mod pending_approval;
pub mod pending_done;
pub mod pending_update;
pub mod plan_picker;
pub mod provisional;
pub mod reseal;
pub mod retire;
pub mod snapshot;
pub mod title_repair;

use serde::Serialize;

use crate::session::SessionId;

use super::post::{PostDetail, PostOutcome};

/// Does the courier still OWN this session RIGHT NOW (D38, D77)? Either:
/// - the courier's state as of its last scan, which runs right before every sweep ([`crate::outbox::courier::Courier::owns`]): a plain frame of the session waiting to start, a frame of it in flight, or another live courier holding its lock; or
/// - `outbox/` holds a frame file of it right now, plain or held ([`crate::outbox::route::session_frame_files`]): a hook may have queued one after that scan, while this very sweep runs.
///
/// The ONE owner check for the helper's own sends that would race a hook's frame: the one-time greet beat
/// (D38) and the undelivered-done net (D77). Either one, sent ahead of the hook's frame, carries a NEWER
/// `ts`, so the relay drops the hook's own frame as stale.
pub fn courier_owns_now(cx: &super::run::Cycle<'_>, id: &SessionId) -> bool {
    cx.courier.owns(id)
        || !crate::outbox::route::session_frame_files(&cx.env.paths, id.as_str()).is_empty()
}

/// What a corrective net did with a session this sweep (`"corrected" | "pending" | "uncorrected" |
/// "revoked"`). `Corrected` and `Pending` both mean the net took the session: every later net stands down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fix {
    /// It sent a POST and the POST landed.
    Corrected,
    /// It owns the session this sweep without a delivered POST (bounded retry, local settle, back-off).
    Pending,
    /// Nothing to do.
    Uncorrected,
    /// A POST came back 404/410: the sweep ends at once.
    Revoked,
}

/// What the idle-done retire did (`"retired" | "retired-offline" | "skip" | "revoked"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retire {
    /// Its `op:end` landed; the record is deleted or replaced by an invisible owner marker.
    Retired,
    /// The end failed but the row was retired locally anyway.
    RetiredOffline,
    /// Not eligible.
    Skip,
    Revoked,
}

/// `{event:"provisional-end", sessionId, by, outcome, status?, error?, ms?}`.
#[derive(Debug, Serialize)]
pub struct ProvisionalEndTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    by: &'static str,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
}

impl<'a> ProvisionalEndTrace<'a> {
    pub fn new(
        id: &'a SessionId,
        by: &'static str,
        outcome: PostOutcome,
        detail: &PostDetail,
    ) -> Self {
        Self {
            event: "provisional-end",
            session_id: id.as_str(),
            by,
            outcome: outcome.as_str(),
            status: detail.status,
            error: detail.error.map(super::post::PostError::as_str),
            ms: detail.ms,
        }
    }
}
