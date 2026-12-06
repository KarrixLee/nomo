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
//! THE CLAIM RULE (NOM-257, NOM-258; the protocol doc in `proto.rs` has it in full): nothing leaves the
//! disk until a plugin instance has claimed its session. Each second the bridge ANNOUNCES (`pending`)
//! every session that has a command waiting and whose record is this server's — decided from the record
//! on disk (agent `opencode`, `pid` = the server's), so a bridge started again after a death knows every
//! session the dead one did, idle ones included. The instance that owns the session answers `take`, which
//! re-checks that rule (NOM-266); only then are the commands handed over in the answer, and removed once
//! that answer is written (a death before it loses nothing). An announcement no instance claims (its
//! folder's instance is gone) leaves the files exactly where the helper put them. A stale or undeliverable
//! interrupt is traced and dropped at `take`.

use std::path::Path;

use serde::Serialize;

use crate::agents::Agent;
use crate::agents::antigravity::inbox::read_replies;
use crate::base::fsx;
use crate::base::json::{LenientNumber, from_object_text};
use crate::base::paths::StatePaths;
use crate::base::procs::{self, Pid};
use crate::base::version::{PLUGIN_VERSION, version_outranks};
use crate::helper::ownership::{Pidfile, read_pidfile};
use crate::session::marker::AGY_INBOX_SUFFIX;
use crate::session::record::Record;
use crate::session::{ConversationId, SessionId};

use super::proto::{Controls, Event, LINE_MAX, RequestNo, TakeAnswer, TakenMessage};
use super::{Bridge, write_line, wrote_line};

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

/// One tick: `pending` once for every session of this server (`server` = `hello.pid`) that has a reply or
/// an interrupt waiting. Nothing is read but names and records, nothing is consumed.
pub(super) fn announce(dir: &Path, server: Pid) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // OpenCode session ids start with `ses`; every other agent's file in the shared folder is left alone.
    let mut waiting: Vec<SessionId> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let stem = name.strip_suffix(OC_INTERRUPT_SUFFIX).or_else(|| {
            name.ends_with(AGY_INBOX_SUFFIX)
                .then(|| name.split('.').next())
                .flatten()
        });
        if let Some(stem) = stem
            && stem.starts_with("ses")
            && let Some(id) = SessionId::parse(stem)
            && !waiting.contains(&id)
        {
            waiting.push(id);
        }
    }
    for session in waiting {
        if is_this_servers(dir, &session, server) {
            write_line(&Event::Pending {
                session_id: session.as_str(),
            });
        }
    }
}

/// Is `session` one of this server's? Its record says so: OpenCode's, under the server's pid (written by
/// every `send`, kept by the hold and the helper, deleted by an `end`).
fn is_this_servers(dir: &Path, session: &SessionId, server: Pid) -> bool {
    Record::read(dir, session)
        .is_some_and(|r| r.agent() == Some(Agent::OpenCode) && r.pid() == Some(server))
}

/// Serve `take`: an instance claimed `session`; hand over what waits for it, then consume it.
///
/// THE SESSION IS RE-CHECKED HERE (NOM-266): it must still be this server's (`is_this_servers`, the same rule
/// the announcement used), or the answer is empty and nothing is touched. Without it the plugin, a process
/// outside the engine, could name any session in the shared folder and be handed another server's, or
/// another agent's, phone replies. A bridge that has no hello yet has no server and serves nothing.
pub(super) fn take(
    bridge: &Bridge,
    id: RequestNo,
    session: &SessionId,
    server: Option<Pid>,
    controls: Controls,
) {
    serve_take(
        &bridge.paths.sessions_dir(),
        TakeRequest {
            id,
            session,
            server,
            controls,
            now: bridge.seams.clock.now(),
        },
        &mut |trace| bridge.trace_line(trace),
        &mut |answer| wrote_line(answer),
    );
}

/// What one `take` names, and when it is served.
#[derive(Clone, Copy)]
struct TakeRequest<'a> {
    id: RequestNo,
    session: &'a SessionId,
    server: Option<Pid>,
    controls: Controls,
    now: crate::base::clock::UnixMillis,
}

/// [`take`] with its two outputs passed in: `write` sends the answer line and says whether it was written.
///
/// WRITE FIRST, THEN REMOVE (NOM-266). The files leave the disk only once the answer that carries them is
/// written; a bridge that dies (or a plugin that is gone, so the write fails) before that leaves them where the
/// helper put them, announced again on the next tick. The price is a narrow window between the write and the
/// removal in which a death delivers them twice, which beats losing a reply. No rename-claim is needed for
/// exclusivity: only the bridge of the server the record names may take (the check above), and a bridge
/// serves one request at a time.
fn serve_take(
    dir: &Path,
    request: TakeRequest<'_>,
    trace: &mut dyn FnMut(&InterruptTrace<'_>),
    write: &mut dyn FnMut(&TakeAnswer<'_>) -> bool,
) {
    let TakeRequest {
        id,
        session,
        server,
        controls,
        now,
    } = request;
    if !server.is_some_and(|server| is_this_servers(dir, session, server)) {
        write(&TakeAnswer {
            id,
            interrupt: false,
            replies: Vec::new(),
        });
        return;
    }
    let flag = dir.join(format!("{}{OC_INTERRUPT_SUFFIX}", session.as_str()));
    // The flag as judged: `None` = no flag, `Some(None)` = one that cannot be read (stale).
    let judged = std::fs::symlink_metadata(&flag)
        .is_ok()
        .then(|| read_flag(&flag));
    let interrupt = judged
        .as_ref()
        .is_some_and(|text| interrupt_due(text.as_deref(), session, controls, now, trace));
    let replies = ConversationId::parse(session.as_str())
        .map_or_else(Vec::new, |conv| read_replies(dir, &conv));
    let mut answer = TakeAnswer {
        id,
        interrupt,
        replies: Vec::new(),
    };
    fill_to_line_max(
        &mut answer,
        replies.iter().map(|(r, _)| TakenMessage {
            mid: r.mid.as_str(),
            text: &r.text,
        }),
    );
    if !write(&answer) {
        return;
    }
    // A stale or undeliverable flag is consumed as well: it was traced and dropped.
    if let Some(judged) = judged {
        consume_flag(&flag, judged.as_deref());
    }
    for (_, path) in replies.iter().take(answer.replies.len()) {
        fsx::remove_if_present(path);
    }
}

/// ONE ANSWER IS ONE LINE OF AT MOST [`LINE_MAX`] BYTES: the plugin kills a bridge whose line is longer, and every
/// reply that line carried would be lost. Replies go in oldest first while the serialised line still fits; the
/// rest stay on disk, announced again on the next tick. A reply is at most 4,000 UTF-16 units (about 12 KB as
/// JSON), so the first always fits and every take makes progress.
fn fill_to_line_max<'a>(
    answer: &mut TakeAnswer<'a>,
    replies: impl Iterator<Item = TakenMessage<'a>>,
) {
    let mut size = json_len(answer);
    for reply in replies {
        // `,` between two replies.
        let add = json_len(&reply).saturating_add(usize::from(!answer.replies.is_empty()));
        if size.saturating_add(add) > LINE_MAX {
            break;
        }
        size += add;
        answer.replies.push(reply);
    }
}

/// The bytes `value` serialises to (`usize::MAX`, so it never fits, if it cannot be).
fn json_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// Remove the flag at `path` only if it is still the one judged (`judged` is its text, `None` if it could not be
/// read). The helper writes a new Stop over the name at any time, also while the answer is being written (the
/// stdout write blocks on a slow plugin); a plain unlink after it deleted that Stop unseen (NOM-282). One atomic
/// rename moves exactly one file aside, judged again there: a flag that is not the one judged is linked straight
/// back, unless a still newer one has landed meanwhile, which then wins (`clear_decision_hold`'s rule).
fn consume_flag(path: &Path, judged: Option<&str>) {
    let mut moved = path.as_os_str().to_owned();
    // One bridge per process, serving one request at a time: the pid makes the name ours.
    moved.push(format!(".{}.taking", std::process::id()));
    let moved = std::path::PathBuf::from(moved);
    if std::fs::rename(path, &moved).is_err() {
        return; // already gone
    }
    if read_flag(&moved).as_deref() != judged {
        let _ = std::fs::hard_link(&moved, path);
    }
    fsx::remove_if_present(&moved);
}

/// The flag's text, `None` when it cannot be read (which reads as stale).
fn read_flag(path: &Path) -> Option<String> {
    fsx::read_limited(path, FLAG_READ_LIMIT).ok()
}

/// Is the session's interrupt flag (`text`, as read) one to act on: fresh, on a host that can interrupt?
/// Otherwise it is traced (stale, or unsupported here) and will be dropped.
fn interrupt_due(
    text: Option<&str>,
    session: &SessionId,
    controls: Controls,
    now: crate::base::clock::UnixMillis,
    trace: &mut dyn FnMut(&InterruptTrace<'_>),
) -> bool {
    let at = text.and_then(flag_time);
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let fresh = at.is_some_and(|at| now.0 as f64 - at <= OC_INTERRUPT_MAX_AGE_MS);
    if fresh && controls.interrupt {
        return true;
    }
    trace(&InterruptTrace {
        event: "oc-interrupt",
        session_id: session.as_str(),
        result: if controls.interrupt {
            "stale"
        } else {
            "unsupported"
        },
    });
    false
}

/// The flag's `at`, or `None` when it is not one (which reads as stale).
fn flag_time(text: &str) -> Option<f64> {
    #[derive(serde::Deserialize)]
    struct Flag {
        #[serde(default)]
        at: LenientNumber,
    }
    let mut scratch = None;
    from_object_text::<Flag>(text, &mut scratch)?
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
// Unix only for now: remote answers are owner-checked state files, not built on Windows yet.
#[cfg(unix)]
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

    /// NOM-266: the files leave the disk only after the answer carrying them is written; an answer that cannot
    /// be written (the plugin is gone) leaves them for the next announcement. Another server's session is
    /// answered empty and untouched.
    #[test]
    fn take_writes_the_answer_before_it_removes_anything() {
        let dir = crate::base::fsx::testdir::TestDir::new("oc-take");
        let d = dir.path();
        let session = SessionId::parse("ses_1").unwrap();
        std::fs::write(
            d.join("ses_1.json"),
            r#"{"pid":42,"agent":"opencode","op":"update"}"#,
        )
        .unwrap();
        let now = crate::base::clock::UnixMillis(1_700_000_000_000);
        let files = [
            d.join("ses_1.oc-interrupt"),
            d.join("ses_1.abcd1234.agy-inbox"),
        ];
        let plant = || {
            std::fs::write(&files[0], format!(r#"{{"at":{}}}"#, now.0)).unwrap();
            std::fs::write(&files[1], r#"{"mid":"abcd1234","text":"run lint","ts":1}"#).unwrap();
        };
        let request = |server| TakeRequest {
            id: RequestNo(3),
            session: &session,
            server,
            controls: Controls {
                reply: true,
                interrupt: true,
            },
            now,
        };
        let take = |server, wrote: bool| {
            let mut answers = Vec::new();
            serve_take(d, request(server), &mut |_| {}, &mut |answer| {
                // At the moment the answer is written, nothing has been consumed yet.
                assert!(
                    files.iter().all(|f| f.exists()),
                    "consumed before the answer"
                );
                answers.push(serde_json::to_string(answer).unwrap());
                wrote
            });
            answers
        };
        let full = r#"{"id":3,"interrupt":true,"replies":[{"mid":"abcd1234","text":"run lint"}]}"#;
        let empty = r#"{"id":3,"interrupt":false,"replies":[]}"#;
        plant();
        for server in [Some(Pid(43)), None] {
            assert_eq!(take(server, true), vec![empty.to_owned()], "{server:?}");
            assert!(files.iter().all(|f| f.exists()));
        }
        assert_eq!(take(Some(Pid(42)), false), vec![full.to_owned()]);
        assert!(
            files.iter().all(|f| f.exists()),
            "an unwritten answer consumes nothing"
        );
        assert_eq!(take(Some(Pid(42)), true), vec![full.to_owned()]);
        assert!(
            files.iter().all(|f| !f.exists()),
            "a written one consumes both"
        );
    }

    /// An answer longer than `LINE_MAX` makes the plugin kill the bridge, and every reply in it is lost. 120 replies
    /// of 4,000 CJK characters (12 KB each, 1.4 MB together) go over two takes: each answer line fits, the
    /// first carries the oldest, what it could not carry stays on disk, and every reply arrives exactly once.
    #[test]
    fn a_take_answer_never_outgrows_a_line() {
        let dir = crate::base::fsx::testdir::TestDir::new("oc-take-big");
        let d = dir.path();
        let session = SessionId::parse("ses_1").unwrap();
        std::fs::write(
            d.join("ses_1.json"),
            r#"{"pid":42,"agent":"opencode","op":"update"}"#,
        )
        .unwrap();
        let text = "\u{8fd4}".repeat(crate::session::marker::REPLY_TEXT_MAX_CHARS);
        let mids: Vec<String> = (0..120).map(|i| format!("m{i:07}")).collect();
        for (i, mid) in mids.iter().enumerate() {
            let body = serde_json::json!({"mid": mid, "text": text, "ts": i + 1});
            std::fs::write(d.join(format!("ses_1.{mid}.agy-inbox")), body.to_string()).unwrap();
        }
        let request = TakeRequest {
            id: RequestNo(3),
            session: &session,
            server: Some(Pid(42)),
            controls: Controls {
                reply: true,
                interrupt: true,
            },
            now: crate::base::clock::UnixMillis(1_700_000_000_000),
        };
        let mut got: Vec<String> = Vec::new();
        for round in 0..2 {
            let mut lines = Vec::new();
            serve_take(d, request, &mut |_| {}, &mut |answer| {
                lines.push(serde_json::to_string(answer).unwrap());
                true
            });
            assert_eq!(lines.len(), 1);
            let line = &lines[0];
            assert!(
                line.len() <= LINE_MAX,
                "round {round}: {} bytes",
                line.len()
            );
            let answer: serde_json::Value = serde_json::from_str(line).unwrap();
            let taken: Vec<String> = answer["replies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["mid"].as_str().unwrap().to_owned())
                .collect();
            assert!(!taken.is_empty(), "round {round} handed nothing over");
            got.extend(taken);
        }
        assert_eq!(got, mids, "every reply once, oldest first");
        assert!(
            !d.read_dir()
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".agy-inbox"))
        );
    }

    /// NOM-282: the helper can write a new Stop while the answer is being written (the stdout write blocks on a
    /// slow plugin). The removal after it consumes only the flag that was judged: a flag rewritten meanwhile, or
    /// one that appeared where there was none, stays for the next take.
    #[test]
    fn a_flag_written_during_the_answer_survives_it() {
        let dir = crate::base::fsx::testdir::TestDir::new("oc-take-race");
        let d = dir.path();
        let session = SessionId::parse("ses_1").unwrap();
        std::fs::write(
            d.join("ses_1.json"),
            r#"{"pid":42,"agent":"opencode","op":"update"}"#,
        )
        .unwrap();
        let flag = d.join("ses_1.oc-interrupt");
        let now = crate::base::clock::UnixMillis(1_700_000_000_000);
        let request = TakeRequest {
            id: RequestNo(3),
            session: &session,
            server: Some(Pid(42)),
            controls: Controls {
                reply: true,
                interrupt: true,
            },
            now,
        };
        let newer = format!(r#"{{"at":{}}}"#, now.0 + 1);
        let take_while_the_helper_writes = |judged: Option<&str>| {
            match judged {
                Some(text) => std::fs::write(&flag, text).unwrap(),
                None => {
                    crate::base::fsx::remove_if_present(&flag);
                }
            }
            let mut answers = Vec::new();
            serve_take(d, request, &mut |_| {}, &mut |answer| {
                std::fs::write(&flag, &newer).unwrap();
                answers.push(answer.interrupt);
                true
            });
            answers
        };
        // A stale flag (judged and dropped) rewritten by a fresh Stop: the fresh one stays.
        assert_eq!(take_while_the_helper_writes(Some(r#"{"at":1}"#)), [false]);
        assert_eq!(std::fs::read_to_string(&flag).unwrap(), newer);
        // A fresh flag rewritten by a newer one: the newer one stays.
        let fresh = format!(r#"{{"at":{}}}"#, now.0);
        assert_eq!(take_while_the_helper_writes(Some(&fresh)), [true]);
        assert_eq!(std::fs::read_to_string(&flag).unwrap(), newer);
        // No flag at the judgment, one written meanwhile: it stays.
        assert_eq!(take_while_the_helper_writes(None), [false]);
        assert_eq!(std::fs::read_to_string(&flag).unwrap(), newer);
        // Nothing rewritten: the judged flag is consumed, and nothing of ours is left beside it.
        let mut answers = Vec::new();
        serve_take(d, request, &mut |_| {}, &mut |answer| {
            answers.push(answer.interrupt);
            true
        });
        assert_eq!(answers, [true]);
        let left: Vec<String> = d
            .read_dir()
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["ses_1.json"]);
    }

    #[test]
    fn an_unreadable_flag_has_no_time() {
        assert_eq!(
            flag_time(r#"{"at":1700000000000}"#),
            Some(1_700_000_000_000.0)
        );
        assert_eq!(flag_time("nope"), None);
    }
}
