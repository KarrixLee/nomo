//! The phone's Reply and Interrupt for OpenCode 2.x (`src/opencode/remote.ts`'s 1 s pump, before M10),
//! and the idle guard's cheap helper test (`ocWatchdogServesUs`).
//!
//! The helper authenticates the phone's commands and leaves them on disk the way it does for every agent:
//!
//! | Command | File |
//! | -- | -- |
//! | Reply | `<session>.<mid>.agy-inbox`, receipt `<session>.<mid>.agy-reply` (agents/antigravity/inbox.rs) |
//! | Interrupt | `<session>.oc-interrupt` = `{"at": <epoch ms>}` |
//!
//! Each second, for the sessions this server sent frames for (OpenCode session ids start with `ses`; every
//! other agent's file in the shared folder is left alone), the bridge consumes the interrupt flags first
//! (consume BEFORE acting, so nothing re-fires), then takes the queued messages (the rename-claim, so two
//! bridges never deliver one twice), and hands them to the plugin, which alone holds
//! `session.prompt` / `session.interrupt`. A stale or undeliverable interrupt is traced and dropped here.

use std::path::Path;

use serde::Serialize;

use crate::agents::antigravity::inbox::take_replies;
use crate::base::fsx;
use crate::base::json::{LenientNumber, from_object_text};
use crate::base::paths::StatePaths;
use crate::base::procs::{self, Pid};
use crate::base::version::{PLUGIN_VERSION, version_outranks};
use crate::helper::ownership::{Pidfile, read_pidfile};
use crate::session::marker::AGY_INBOX_SUFFIX;
use crate::session::{ConversationId, SessionId};

use super::proto::{Controls, Event};
use super::{Bridge, write_line};

/// The interrupt flag the helper leaves (`opencodeAdapter.interruptFlagSuffix`).
pub const OC_INTERRUPT_SUFFIX: &str = ".oc-interrupt";
/// A flag older than this is stale intent (the helper's command TTL): consumed and dropped.
pub const OC_INTERRUPT_MAX_AGE_MS: f64 = 120_000.0;
/// `{"at": n}` is a few bytes; a larger file is not the helper's.
const FLAG_READ_LIMIT: usize = 4096;

#[derive(Serialize)]
struct InterruptTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    result: &'static str,
}

/// One pass: every owned session's interrupt flag, then its queued messages.
pub(super) fn tick(bridge: &mut Bridge, controls: Controls) {
    let dir = bridge.paths.sessions_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut flags: Vec<SessionId> = Vec::new();
    let mut inboxes: Vec<SessionId> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let session = if let Some(stem) = name.strip_suffix(OC_INTERRUPT_SUFFIX) {
            Some((stem, &mut flags))
        } else if name.ends_with(AGY_INBOX_SUFFIX) {
            name.split('.').next().map(|stem| (stem, &mut inboxes))
        } else {
            None
        };
        if let Some((stem, into)) = session
            && stem.starts_with("ses")
            && let Some(id) = SessionId::parse(stem)
            && bridge.owned.contains(&id)
            && !into.contains(&id)
        {
            into.push(id);
        }
    }
    let now = bridge.seams.clock.now();
    for session in flags {
        let path = dir.join(format!("{}{OC_INTERRUPT_SUFFIX}", session.as_str()));
        let at = flag_time(&path);
        // Consume BEFORE acting: a failure mid-interrupt must never re-fire it on the next tick.
        if std::fs::remove_file(&path).is_err() {
            continue; // another server's bridge took it
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch milliseconds are far below 2^53"
        )]
        let fresh = at.is_some_and(|at| now.0 as f64 - at <= OC_INTERRUPT_MAX_AGE_MS);
        if !fresh || !controls.interrupt {
            bridge.trace_line(&InterruptTrace {
                event: "oc-interrupt",
                session_id: session.as_str(),
                result: if controls.interrupt {
                    "stale"
                } else {
                    "unsupported"
                },
            });
            continue;
        }
        write_line(&Event::Interrupt {
            session_id: session.as_str(),
        });
    }
    for session in inboxes {
        let Some(conv) = ConversationId::parse(session.as_str()) else {
            continue;
        };
        for reply in take_replies(&dir, &conv) {
            write_line(&Event::Reply {
                session_id: session.as_str(),
                mid: reply.mid.as_str(),
                text: &reply.text,
            });
        }
    }
}

/// The flag's `at`, or `None` when it is unreadable (which reads as stale).
fn flag_time(path: &Path) -> Option<f64> {
    #[derive(serde::Deserialize)]
    struct Flag {
        #[serde(default)]
        at: LenientNumber,
    }
    let text = fsx::read_limited(path, FLAG_READ_LIMIT).ok()?;
    let mut scratch = None;
    from_object_text::<Flag>(&text, &mut scratch)?
        .at
        .0
        .filter(|n| n.is_finite())
}

/// The idle guard's CHEAP half: is the live helper one that can serve OpenCode's commands — this
/// version or a newer one? One small pidfile read and a liveness probe; anything else (no helper, a dead
/// pid, an older version, a pidfile with no version) is no, and the caller pays for the full check.
pub(super) fn helper_serves_us(paths: &StatePaths) -> bool {
    serves(
        read_pidfile(&paths.watchdog_pid()).as_ref(),
        &procs::alive,
        PLUGIN_VERSION,
    )
}

/// The cheap test's rule, pure but for `alive`.
fn serves(holder: Option<&Pidfile>, alive: &dyn Fn(Pid) -> bool, mine: &str) -> bool {
    holder.is_some_and(|h| alive(h.pid) && !version_outranks(mine, h.version.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::ownership::parse_pidfile;

    #[test]
    fn the_cheap_test_wants_a_live_helper_of_this_version_or_newer() {
        let alive = |pid: Pid| pid == Pid(42);
        let serves_us = |raw: &str| serves(parse_pidfile(raw).as_ref(), &alive, "2.5.3");
        assert!(serves_us("42 2.5.3 abc"));
        assert!(serves_us("42 99.0.0 abc"));
        assert!(!serves_us("42 2.5.1 abc")); // older: it drops OpenCode's Reply/Interrupt
        assert!(!serves_us("7 2.5.3")); // dead
        assert!(!serves_us("42")); // a pre-stamp pidfile
        assert!(!serves_us("junk"));
        assert!(!serves(None, &alive, "2.5.3"));
    }

    #[test]
    fn an_unreadable_flag_has_no_time() {
        let dir = std::env::temp_dir().join(format!("oc-flag-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("f");
        std::fs::write(&f, r#"{"at":1700000000000}"#).unwrap();
        assert_eq!(flag_time(&f), Some(1_700_000_000_000.0));
        std::fs::write(&f, "nope").unwrap();
        assert_eq!(flag_time(&f), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
