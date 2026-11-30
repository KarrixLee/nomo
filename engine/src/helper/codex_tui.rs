//! Retirement-grade Codex TUI ownership (`cc-watchdog.ts` `locateCodexOwnedTui`, `correlateCodexTuiPid`,
//! `resolveCodexTuiOwner`; `:251-264`, `:590-643`): the exact evidence the retire net, the idle reap and
//! the Plan-picker nets accept before calling a Codex session's terminal its owner.
#![allow(
    clippy::unused_async,
    reason = "M6 in progress: the body is not ported yet"
)]

use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::record::Record;

use super::run::HelperEnv;

/// `locateCodexOwnedTui(sessionId, record)`: direct pid / sentinel ownership, a cached correlation, or the
/// strict cwd + start-time join; a lone machine-wide TUI or a cwd match alone is NOT enough. M6 IN
/// PROGRESS: not ported yet.
pub async fn locate_codex_owned_tui(
    _env: &HelperEnv,
    _id: &SessionId,
    _record: &Record,
) -> Option<Pid> {
    None
}
