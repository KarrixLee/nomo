//! Phone replies to Antigravity / OpenCode conversations from the helper's side (`cc-watchdog.ts`
//! `publishReplyReceipts`; the sweep's stranded-reply resume, `core/antigravity-inbox.ts`
//! `sweepStrandedReplies`). M6 IN PROGRESS.
#![allow(
    clippy::unused_async,
    reason = "M6 in progress: the body is not ported yet"
)]

use std::path::Path;

use crate::session::SessionId;
use crate::session::record::Record;

use super::run::{Cycle, HelperEnv};

/// A phone reply stranded behind an `agy` that has since exited is resumed; when paired, the new receipts
/// are published at once. M6 IN PROGRESS: not ported yet.
pub async fn resume_stranded_replies(
    _env: &HelperEnv,
    _cx: Option<&mut Cycle<'_>>,
    _dir: &Path,
    _id: &SessionId,
    _record: &Record,
) {
}

/// `publishReplyReceipts(config, sessionId, dir)`. M6 IN PROGRESS: not ported yet.
pub async fn publish_reply_receipts(_cx: &mut Cycle<'_>, _id: &SessionId, _dir: &Path) {}
