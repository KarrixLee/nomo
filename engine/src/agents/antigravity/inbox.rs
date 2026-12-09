//! Phone → Antigravity / OpenCode REPLIES (`core/antigravity-inbox.ts`). The hook side: taking the queued
//! messages of a conversation for a `PreInvocation`'s `injectSteps`, the Stop's continue-nudge guard, the
//! receipts the phone reads back, and the 24 h prune. The helper's side: routing an authenticated
//! `send-message` / `cancel-message` (queue, resume an idle `agy` headless, or refuse), and the sweep's
//! stranded-message resume. The file formats and the receipt letters live in `session::marker`.
//!
//! THE PATH: the phone seals a `send-message` command ({sessionId, mid, text}) and sends it on BOTH legs
//! (LAN + the blind relay). The helper's drain authenticates it with every other command's gates and hands
//! it to [`handle_reply_command`], which either
//!   - QUEUES it (a turn is running, or an `agy` TUI is open and idle) as one file per message. The next
//!     `PreInvocation` hook consumes every queued file and injects it as a real user message (verified agy
//!     1.4.8); a message landing during the turn's last step is caught by the Stop hook's continue instead;
//!   - RESUMES the conversation (an idle `agy` CLI conversation whose process is gone): a detached
//!     `agy --conversation <id> --print=<text>` in the session's workspace. Its own hooks report the turn;
//!   - REJECTS it (an idle Antigravity desktop-app conversation: nothing on this Mac can pick it up).
//!
//! RACE-SAFETY: every message is its own file, so writers never read-modify-write a shared queue. Taking
//! and cancelling both start with an atomic rename of the message file: exactly one of them wins.
//!
//! RECEIPTS: `<conv>.<mid>.agy-reply` holds one letter, q queued · w waking · d delivered · r resumed ·
//! c cancelled · x refused. Forward-only. The newest [`RECEIPTS_MAX`] ride in the session blob as an
//! append-last `replies` map; the phone re-sends a message until it sees a receipt for it.

use std::path::Path;

use std::path::PathBuf;

use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::json::{JsonObject, LenientNumber, LenientStr, from_object_text, set_key};
use crate::base::jsstr::{js_exact_integer, js_to_number, js_trim};
use crate::base::procs::Pid;
use crate::base::program::find_program;
use crate::session::ConversationId;
use crate::session::marker::{
    AGY_INBOX_SUFFIX, AGY_NUDGE_SUFFIX, AGY_RECEIPT_SUFFIX, AGY_RESUME_SUFFIX, MessageId,
    QueuedReply, Receipt, enqueue_reply, read_receipt, reply_text, write_receipt, write_resume,
};
use crate::session::record::Record;

use super::hook::Surface;

/// Receipts kept per conversation (and carried in its blob).
pub const RECEIPTS_MAX: usize = 16;
/// The phone stops re-sending a message after this long; a receipt is never evicted sooner (a re-send of
/// an evicted mid would be queued, and delivered, a second time).
pub const PHONE_GIVE_UP_MS: f64 = 3_600_000.0;
/// A message nobody consumed in a day (the conversation was abandoned) is dropped.
pub const INBOX_MAX_AGE_MS: f64 = 86_400_000.0;
/// Within this long of a Stop's continue, another Stop does NOT continue again (no endless loop if the
/// `PreInvocation` that should consume the inbox keeps failing).
pub const NUDGE_WINDOW_MS: f64 = 60_000.0;

/// A message file is small (`{"mid","text","ts"}`, text ≤ 4,000 units).
const MESSAGE_READ_LIMIT: usize = 64 * 1024;

/// One taken message.
#[derive(Debug, Clone, PartialEq)]
pub struct TakenReply {
    pub mid: MessageId,
    pub text: String,
    pub ts: f64,
}

fn reply_file(
    dir: &Path,
    conv: &ConversationId,
    mid: &MessageId,
    suffix: &str,
) -> std::path::PathBuf {
    dir.join(format!("{}.{}{suffix}", conv.as_str(), mid.as_str()))
}

/// The mids of `conv`'s files with `suffix` (names that do not parse exactly are not ours), in directory
/// order.
fn mids_of(dir: &Path, conv: &ConversationId, suffix: &str) -> Vec<MessageId> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let prefix = format!("{}.", conv.as_str());
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let mid = name.to_str()?.strip_prefix(&prefix)?.strip_suffix(suffix)?;
            MessageId::parse(mid)
        })
        .collect()
}

/// Is anything queued for `conv`?
pub fn has_queued_replies(dir: &Path, conv: &ConversationId) -> bool {
    !mids_of(dir, conv, AGY_INBOX_SUFFIX).is_empty()
}

/// ICU-style ordering of two message ids (`localeCompare`, used only to break a timestamp tie): `_` before
/// `-`, digits before letters, letters case-insensitively, then lowercase before uppercase. ponytail: the
/// mid alphabet is `[A-Za-z0-9_-]`, which this covers exactly; nothing else ever reaches it.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    fn primary(c: u8) -> (u8, u8) {
        match c {
            b'_' => (0, 0),
            b'-' => (1, 0),
            b'0'..=b'9' => (2, c),
            b'a'..=b'z' => (3, c),
            b'A'..=b'Z' => (3, c.to_ascii_lowercase()),
            _ => (4, c),
        }
    }
    let primary_keys = |s: &str| s.bytes().map(primary).collect::<Vec<_>>();
    primary_keys(a).cmp(&primary_keys(b)).then_with(|| {
        // Tertiary: at the first case difference, lowercase sorts first.
        let tertiary = |s: &str| {
            s.bytes()
                .map(|c| c.is_ascii_uppercase())
                .collect::<Vec<_>>()
        };
        tertiary(a).cmp(&tertiary(b))
    })
}

/// Take every queued message of `conv` (rename-claimed as `<file>.<pid>.take`, so a racing take or cancel
/// never gets the same one), oldest first. Their `d` receipts are the caller's to write, only AFTER the
/// message was handed over; an unreadable message is refused (`x`) here.
pub fn take_replies(dir: &Path, conv: &ConversationId) -> Vec<TakenReply> {
    let mut out = Vec::new();
    for mid in mids_of(dir, conv, AGY_INBOX_SUFFIX) {
        let path = reply_file(dir, conv, &mid, AGY_INBOX_SUFFIX);
        let mut claimed = path.clone().into_os_string();
        claimed.push(format!(".{}.take", std::process::id()));
        let claimed = std::path::PathBuf::from(claimed);
        if std::fs::rename(&path, &claimed).is_err() {
            continue; // cancelled or taken by someone else
        }
        if let Some(reply) = read_reply(dir, conv, mid, &claimed) {
            out.push(reply);
        }
        fsx::remove_if_present(&claimed);
    }
    out.sort_by(reply_order);
    out
}

/// Every queued message of `conv`, oldest first, LEFT ON DISK with the file each was read from: the OpenCode
/// bridge removes them only once its answer carrying them is written (NOM-266), so a bridge that dies in
/// between loses nothing. An unreadable message is refused (`x`) and removed here, as in [`take_replies`].
pub fn read_replies(dir: &Path, conv: &ConversationId) -> Vec<(TakenReply, PathBuf)> {
    let mut out: Vec<(TakenReply, PathBuf)> = Vec::new();
    for mid in mids_of(dir, conv, AGY_INBOX_SUFFIX) {
        let path = reply_file(dir, conv, &mid, AGY_INBOX_SUFFIX);
        match read_reply(dir, conv, mid, &path) {
            Some(reply) => out.push((reply, path)),
            None => drop(fsx::remove_if_present(&path)),
        }
    }
    out.sort_by(|(a, _), (b, _)| reply_order(a, b));
    out
}

/// One message file, parsed; an unreadable one is refused to the phone (`x`) and `None`. A failed receipt
/// write leaves the phone re-sending.
fn read_reply(
    dir: &Path,
    conv: &ConversationId,
    mid: MessageId,
    path: &Path,
) -> Option<TakenReply> {
    #[derive(serde::Deserialize)]
    struct Message<'a> {
        #[serde(borrow, default)]
        text: LenientStr<'a>,
        #[serde(default)]
        ts: LenientNumber,
    }
    let parsed = fsx::read_limited(path, MESSAGE_READ_LIMIT)
        .ok()
        .and_then(|text| {
            let mut scratch = None;
            let m = from_object_text::<Message<'_>>(&text, &mut scratch)?;
            let body = reply_text(m.text.get()?)?.to_owned();
            Some((body, m.ts.0.unwrap_or(0.0)))
        });
    if let Some((text, ts)) = parsed {
        return Some(TakenReply { mid, text, ts });
    }
    drop(write_receipt(dir, conv, &mid, Receipt::Refused));
    None
}

/// Oldest first; a timestamp tie broken by the mids' locale order.
fn reply_order(a: &TakenReply, b: &TakenReply) -> std::cmp::Ordering {
    a.ts.partial_cmp(&b.ts)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| locale_compare(a.mid.as_str(), b.mid.as_str()))
}

fn mtime_ms(path: &Path) -> Option<f64> {
    let d = std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(d.as_secs_f64() * 1000.0)
}

/// A conversation's receipts as `(mid, receipt)` in the order the blob's `replies` object lists them:
/// oldest first by mtime, except that all-digit mids (JavaScript integer-like keys) come first in numeric
/// order. Beyond the newest [`RECEIPTS_MAX`], a receipt is deleted only once it is final (not q/w) AND older
/// than the phone's give-up window.
pub fn read_receipts(
    dir: &Path,
    conv: &ConversationId,
    now: UnixMillis,
) -> Vec<(MessageId, Receipt)> {
    let mut rows: Vec<(MessageId, f64)> = mids_of(dir, conv, AGY_RECEIPT_SUFFIX)
        .into_iter()
        .filter_map(|mid| {
            let at = mtime_ms(&reply_file(dir, conv, &mid, AGY_RECEIPT_SUFFIX))?;
            Some((mid, at))
        })
        .collect();
    rows.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now_f = now.0 as f64;
    let evict = rows.len().saturating_sub(RECEIPTS_MAX);
    let mut evicted: Vec<bool> = vec![false; rows.len()];
    for (slot, (mid, at)) in evicted.iter_mut().zip(rows.iter()).take(evict) {
        let state = read_receipt(dir, conv, mid);
        if state.is_some_and(|s| !matches!(s, Receipt::Queued | Receipt::Waking))
            && now_f - at > PHONE_GIVE_UP_MS
        {
            fsx::remove_if_present(&reply_file(dir, conv, mid, AGY_RECEIPT_SUFFIX));
            *slot = true;
        }
    }
    let mut kept: Vec<(MessageId, Receipt)> = rows
        .into_iter()
        .zip(evicted)
        .filter(|(_, gone)| !gone)
        .filter_map(|((mid, _), _)| read_receipt(dir, conv, &mid).map(|s| (mid, s)))
        .collect();
    // JavaScript object key order: integer-like keys first (ascending), the rest in insertion order.
    kept.sort_by_key(|(mid, _)| {
        crate::base::json::array_index(mid.as_str()).map_or((1, 0), |n| (0, n))
    });
    kept
}

/// `<conv>.agy-nudge`: did a Stop of this conversation ask the agent to continue within the window?
pub fn nudged_recently(dir: &Path, conv: &ConversationId, now: UnixMillis) -> bool {
    let Ok(text) = fsx::read_limited(
        &dir.join(format!("{}{AGY_NUDGE_SUFFIX}", conv.as_str())),
        64,
    ) else {
        return false;
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far below 2^53"
    )]
    let now_f = now.0 as f64;
    now_f - js_to_number(&text) < NUDGE_WINDOW_MS
}

pub fn clear_nudge(dir: &Path, conv: &ConversationId) {
    fsx::remove_if_present(&dir.join(format!("{}{AGY_NUDGE_SUFFIX}", conv.as_str())));
}

/// The resumed run is alive (its first `PreInvocation` fired): its `w` messages go `r`. True if any did.
pub fn confirm_resume(dir: &Path, conv: &ConversationId) -> bool {
    let mut moved = false;
    for mid in mids_of(dir, conv, AGY_RECEIPT_SUFFIX) {
        if read_receipt(dir, conv, &mid) == Some(Receipt::Waking) {
            // A failed write leaves the `w`: the next PreInvocation tries again.
            moved |= write_receipt(dir, conv, &mid, Receipt::Resumed).is_ok();
        }
    }
    moved
}

/// `/\.agy-inbox\.\d+\.(take|cancel)$/`: a claim a killed process left behind.
fn is_stale_claim(name: &str) -> bool {
    let Some(rest) = name
        .strip_suffix(".take")
        .or_else(|| name.strip_suffix(".cancel"))
    else {
        return false;
    };
    let Some((head, pid)) = rest.rsplit_once('.') else {
        return false;
    };
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && head.ends_with(AGY_INBOX_SUFFIX)
}

/// Drop messages, receipts, nudge and resume marks, and leftover claims older than a day, any
/// conversation, so an abandoned one cannot keep every `PreInvocation` on the wrapper's synchronous path.
/// File mtimes against the real clock.
pub fn prune_stale_replies(dir: &Path, now_ms: f64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let ours = [
            AGY_INBOX_SUFFIX,
            AGY_RECEIPT_SUFFIX,
            AGY_NUDGE_SUFFIX,
            AGY_RESUME_SUFFIX,
        ]
        .iter()
        .any(|s| name.ends_with(s))
            || is_stale_claim(name);
        if ours && mtime_ms(&entry.path()).is_some_and(|m| now_ms - m > INBOX_MAX_AGE_MS) {
            fsx::remove_if_present(&entry.path());
        }
    }
}

/// The real clock in epoch ms (the prune compares file mtimes, never the injectable clock).
pub fn real_now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// The receipts as the blob's append-last `replies` object (`{mid: letter}`), each mid placed as a
/// JavaScript object places it (an all-digit mid is an array index).
pub fn replies_object(receipts: &[(MessageId, Receipt)]) -> JsonObject {
    let mut map = JsonObject::new();
    for (mid, r) in receipts {
        set_key(&mut map, mid.as_str(), r.letter().into());
    }
    map
}

// ---- the helper's side --------------------------------------------------------------------------------

/// Do this agent's sessions take phone replies (`agent === "antigravity" || agent === "opencode"`)?
/// Antigravity's hooks or OpenCode 2.x's resident plugin take the queue ([`reply_route`]).
pub fn replies_supported(agent: &str) -> bool {
    matches!(agent, "antigravity" | "opencode")
}

/// Withdraw a message that has not been delivered yet (`cancelReply`). True = cancelled (it will never
/// reach the agent); false = already taken (its receipt says what happened).
pub fn cancel_reply(dir: &Path, conv: &ConversationId, mid: &MessageId) -> bool {
    let path = reply_file(dir, conv, mid, AGY_INBOX_SUFFIX);
    let mut claimed = path.clone().into_os_string();
    claimed.push(format!(".{}.cancel", std::process::id()));
    let claimed = PathBuf::from(claimed);
    if std::fs::rename(&path, &claimed).is_err() {
        return false;
    }
    fsx::remove_if_present(&claimed);
    // A failed write leaves the phone re-sending its cancel, which then reads "too late".
    drop(write_receipt(dir, conv, mid, Receipt::Cancelled));
    true
}

fn resume_file(dir: &Path, conv: &ConversationId) -> PathBuf {
    dir.join(format!("{}{AGY_RESUME_SUFFIX}", conv.as_str()))
}

/// `<conv>.agy-resume` holds `<pid>`: the agy Nomo resumed the conversation in, so a second message queues
/// behind it instead of starting a second agy on the same conversation, across helper restarts too (the
/// record's own pid only moves at the resumed run's first hook). `Number(text) > 1`, else none.
fn read_resume(dir: &Path, conv: &ConversationId) -> Option<f64> {
    let text = fsx::read_limited(&resume_file(dir, conv), 64).ok()?;
    let pid = js_to_number(js_trim(&text));
    (pid > 1.0).then_some(pid)
}

/// `pidAlive(n)` for a JavaScript number: a fractional or out-of-range pid is no live process.
fn alive_js(pid: f64, alive: &dyn Fn(Pid) -> bool) -> bool {
    Pid::from_f64(pid).is_some_and(alive)
}

/// Move every `from` receipt of `conv` to `to`; the mids moved.
fn move_receipts(dir: &Path, conv: &ConversationId, from: Receipt, to: Receipt) -> Vec<MessageId> {
    mids_of(dir, conv, AGY_RECEIPT_SUFFIX)
        .into_iter()
        .filter(|mid| read_receipt(dir, conv, mid) == Some(from))
        .inspect(|mid| drop(write_receipt(dir, conv, mid, to)))
        .collect()
}

/// What a `send-message` for a session in this state does (`replyRoute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The next `PreInvocation` / Stop (or OpenCode's resident plugin) delivers it.
    Queue,
    /// Start a headless `agy` on the conversation.
    Resume,
    /// Nothing on this Mac can deliver it.
    Reject,
}

/// `record.cwd ?? record.origin?.cwd`, when it is a string.
fn workspace(record: &Record) -> Option<&str> {
    match record.field("cwd") {
        Some(v) if !v.is_null() => v.as_str(),
        _ => record
            .origin()
            .and_then(|o| o.get("cwd"))
            .and_then(serde_json::Value::as_str),
    }
}

/// `typeof record.pid === "number" && record.pid > 1 && alive(record.pid)`.
fn record_pid_alive(record: &Record, alive: &dyn Fn(Pid) -> bool) -> bool {
    record
        .number_field("pid")
        .is_some_and(|p| p > 1.0 && alive_js(p, alive))
}

/// `replyRoute(record, resumeAlive, alive)`:
///   a turn is running                            → queue (next `PreInvocation` / Stop delivers it)
///   a resume Nomo started is still running       → queue (its next step takes it)
///   idle desktop-app conversation                → reject (only the Mac can continue it)
///   idle, its process still alive (open agy TUI) → queue (never a second agy on one conversation)
///   idle `agy` CLI conversation, process gone    → resume headless
///   anything else (unknown surface, no cwd)      → reject
pub fn reply_route(record: &Record, resume_alive: bool, alive: &dyn Fn(Pid) -> bool) -> Route {
    // OpenCode 2.x (2.5.3): the resident plugin inside the OpenCode server takes the queue (src/opencode/
    // remote.ts): busy or idle, `session.prompt` admits it. The record's pid IS that server: gone →
    // nothing on this Mac can deliver it.
    if record.agent_literal() == Some("opencode") {
        return if record_pid_alive(record, alive) {
            Route::Queue
        } else {
            Route::Reject
        };
    }
    let done = record.text_field("op") == Some("done") || record.last_event() == Some("done");
    if !done || resume_alive {
        return Route::Queue;
    }
    let surface = Surface::of(record.transcript());
    if surface == Some(Surface::App) {
        return Route::Reject;
    }
    if record_pid_alive(record, alive) {
        return Route::Queue;
    }
    if surface == Some(Surface::Cli) && workspace(record).is_some_and(|c| c.starts_with('/')) {
        Route::Resume
    } else {
        Route::Reject
    }
}

/// `NOMO_AGY_BIN`, the test seam, when set, absolute and honoured: only by a dev build (tools/dev-bin.sh,
/// which every behaviour-suite run builds) and unit tests. The helper runs agy on a timer, so in a release
/// build an inherited `NOMO_AGY_BIN` must never pick the program it runs (NOM-359).
pub fn agy_seam(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    agy_seam_in(env, crate::hook::shim_upkeep::DEV_BUILD || cfg!(test))
}

fn agy_seam_in(env: &dyn Fn(&str) -> Option<String>, honoured: bool) -> Option<String> {
    // Absolute only: a relative one would resolve against whatever directory the helper runs in.
    env("NOMO_AGY_BIN").filter(|b| honoured && Path::new(b).is_absolute())
}

/// The `agy` to resume with (`agyBinary`): [`agy_seam`] (tests), else the first `agy` on an ABSOLUTE
/// `PATH` entry ([`find_program`]: a relative or empty one would resolve against whatever directory the
/// helper runs in), else `~/.local/bin/agy` (where its installer puts it).
pub fn agy_binary(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    if let Some(bin) = agy_seam(env) {
        return PathBuf::from(bin);
    }
    find_program("agy", &env)
        .unwrap_or_else(|_| Path::new(&env("HOME").unwrap_or_default()).join(".local/bin/agy"))
}

/// Windows: never started (`None`, as for a missing binary); Antigravity sessions come to Windows after 2.5.8.
#[cfg(windows)]
pub fn spawn_agy_resume(_conv: &ConversationId, _cwd: &str, _text: &str) -> Option<Pid> {
    None
}

/// Resume a conversation headless, detached from the helper (`spawnAgyResume`). `--print=` (not
/// `-p <text>`) so a message that starts with "-" can never read as a flag. The child's pid, or `None`
/// when it cannot be started (no binary, no workspace).
///
/// Detached as Node's `detached: true`: its own process group, stdio closed, the environment inherited.
/// The child is REAPED on a thread of its own: Node's loop reaps its children, and an unreaped exited agy
/// would stay a zombie that reads alive to `kill(pid, 0)`, so its `.agy-resume` would hold every later
/// message in the queue and a died-before-first-step resume would never be refused. Holds nothing shared.
#[cfg(unix)]
pub fn spawn_agy_resume(conv: &ConversationId, cwd: &str, text: &str) -> Option<Pid> {
    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new(agy_binary(&crate::base::paths::process_env))
        .arg("--conversation")
        .arg(conv.as_str())
        .arg(format!("--print={text}"))
        .current_dir(cwd)
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let pid = Pid(child.id());
    // ponytail: one short-lived thread per resume (a user tapping Reply on an idle conversation); a
    // shared reaper only if resumes ever come in bulk.
    let reaper = std::thread::Builder::new()
        .name("agy-reaper".to_owned())
        .spawn(move || drop(child.wait()));
    // No thread, no reaper: the zombie lingers until the helper exits, which only delays the queue.
    drop(reaper);
    Some(pid)
}

/// The two effects a resume has outside the files: is a pid alive, and start an `agy`. Tests replace them.
#[derive(Clone, Copy)]
pub struct ReplyDeps<'a> {
    pub alive: &'a dyn Fn(Pid) -> bool,
    pub resume: &'a dyn Fn(&ConversationId, &str, &str) -> Option<Pid>,
}

impl std::fmt::Debug for ReplyDeps<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplyDeps")
    }
}

impl ReplyDeps<'static> {
    /// The real process table and the real spawn.
    pub fn real() -> Self {
        ReplyDeps {
            alive: &crate::base::procs::alive,
            resume: &spawn_agy_resume,
        }
    }
}

/// A queued message in the helper's hands: its file form plus the parsed mid.
struct Pending {
    mid: MessageId,
    text: String,
    ts: i64,
}

fn requeue(dir: &Path, conv: &ConversationId, p: &Pending) {
    let reply = QueuedReply {
        mid: p.mid.as_str(),
        text: &p.text,
        ts: p.ts,
    };
    // A failed write leaves the message's receipt `w` or `q`: the phone keeps re-sending it.
    drop(enqueue_reply(dir, conv, &p.mid, &reply));
}

/// `resumeWithQueued`: resume an idle `agy` CLI conversation with every message still queued for it, plus
/// `extra` (a new one). Receipts go `w` BEFORE the spawn (so the run's first `PreInvocation`, which
/// confirms them `r`, always finds them however fast it gets there; the resume file can land after that
/// hook). If agy cannot be started, everything is (re)queued for the next turn at the Mac. True = an agy
/// was started.
///
/// TypeScript also keeps `resumingNow`, a per-process set of conversations being resumed, against two
/// interleaved async resumes; this body is synchronous on the helper's one thread, so two can never
/// interleave and the set has nothing to guard.
fn resume_with_queued(
    dir: &Path,
    conv: &ConversationId,
    record: &Record,
    extra: Option<Pending>,
    deps: ReplyDeps<'_>,
) -> bool {
    let mut all: Vec<Pending> = take_replies(dir, conv)
        .into_iter()
        .map(|r| Pending {
            mid: r.mid,
            text: r.text,
            // ponytail: a message file's `ts` is the helper's own integer clock; a hand-edited fractional
            // one is re-queued as 0 (ordering only).
            ts: js_exact_integer(r.ts).unwrap_or(0),
        })
        .collect();
    all.extend(extra);
    if all.is_empty() {
        return false;
    }
    for p in &all {
        drop(write_receipt(dir, conv, &p.mid, Receipt::Waking));
    }
    let text = all
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let started = workspace(record).and_then(|cwd| (deps.resume)(conv, cwd, &text));
    if let Some(pid) = started {
        drop(write_resume(dir, conv, pid));
        return true;
    }
    // ponytail: w→q breaks forward-only if a publish caught the `w` in this instant (agy not even
    // startable); the phone then shows "Waking" until the Mac delivers it (d). Gate the spawn on the binary
    // existing before writing `w` if that ever matters.
    for p in &all {
        requeue(dir, conv, p);
    }
    false
}

/// What the sweep's stranded-reply net did (`sweepStrandedReplies`).
#[derive(Debug, Default, PartialEq)]
pub struct Stranded {
    /// The `w` messages of a resume whose agy died before its first step, now refused (`x`).
    pub refused: Vec<MessageId>,
    /// A new agy was started for messages left in the queue.
    pub resumed: bool,
}

/// The helper's net for a stranded message (queued while the owner agy, or Nomo's resume, was alive, or
/// landing between the Stop hook's last look and the row going done): an idle `agy` CLI row whose process
/// and resume are both gone, with a non-empty inbox, is resumed exactly as a fresh reply would be. First, a
/// resume whose agy died before its first step has its messages refused (`x`).
pub fn sweep_stranded_replies(
    dir: &Path,
    conv: &ConversationId,
    record: &Record,
    deps: ReplyDeps<'_>,
) -> Stranded {
    let mut out = Stranded::default();
    if record.agent_literal() != Some("antigravity") {
        return out;
    }
    let resume = read_resume(dir, conv);
    if let Some(pid) = resume
        && !alive_js(pid, deps.alive)
    {
        out.refused = move_receipts(dir, conv, Receipt::Waking, Receipt::Refused);
        fsx::remove_if_present(&resume_file(dir, conv));
    }
    let resume_alive = resume.is_some_and(|pid| alive_js(pid, deps.alive));
    if reply_route(record, resume_alive, deps.alive) != Route::Resume
        || !has_queued_replies(dir, conv)
    {
        return out;
    }
    out.resumed = resume_with_queued(dir, conv, record, None, deps);
    out
}

/// `send-message` or `cancel-message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Send,
    Cancel,
}

/// `ReplyCommandResult`: the trace vocabulary of a reply command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyResult {
    Queued,
    Resumed,
    Rejected,
    Duplicate,
    Cancelled,
    TooLate,
    Malformed,
}

impl ReplyResult {
    pub const fn as_str(self) -> &'static str {
        match self {
            ReplyResult::Queued => "reply-queued",
            ReplyResult::Resumed => "reply-resumed",
            ReplyResult::Rejected => "reply-rejected",
            ReplyResult::Duplicate => "reply-duplicate",
            ReplyResult::Cancelled => "reply-cancelled",
            ReplyResult::TooLate => "reply-too-late",
            ReplyResult::Malformed => "malformed",
        }
    }
}

/// `replyMessageId(v)`: the phone's message id when the sealed `mid` is a well-formed string.
pub fn reply_message_id(v: Option<&serde_json::Value>) -> Option<MessageId> {
    v.and_then(serde_json::Value::as_str)
        .and_then(MessageId::parse)
}

/// The sealed `mid` and `text` of a reply command, as the phone wrote them (any JSON value, or absent).
#[derive(Debug, Clone, Copy)]
pub struct ReplyFields<'a> {
    pub mid: Option<&'a serde_json::Value>,
    pub text: Option<&'a serde_json::Value>,
}

/// `handleReplyCommand`: execute an authenticated send-message / cancel-message for an Antigravity or
/// OpenCode session.
pub fn handle_reply_command(
    kind: ReplyKind,
    dir: &Path,
    conv: &ConversationId,
    record: &Record,
    fields: ReplyFields<'_>,
    now: UnixMillis,
    deps: ReplyDeps<'_>,
) -> ReplyResult {
    let Some(mid) = reply_message_id(fields.mid) else {
        return ReplyResult::Malformed;
    };
    if kind == ReplyKind::Cancel {
        return if cancel_reply(dir, conv, &mid) {
            ReplyResult::Cancelled
        } else {
            ReplyResult::TooLate
        };
    }
    let Some(text) = fields
        .text
        .and_then(serde_json::Value::as_str)
        .and_then(reply_text)
    else {
        return ReplyResult::Malformed;
    };
    if read_receipt(dir, conv, &mid).is_some() {
        return ReplyResult::Duplicate; // a re-send: already handled
    }
    let resume_alive = read_resume(dir, conv).is_some_and(|pid| alive_js(pid, deps.alive));
    let pending = Pending {
        mid,
        text: text.to_owned(),
        ts: now.0,
    };
    match reply_route(record, resume_alive, deps.alive) {
        Route::Reject => {
            drop(write_receipt(dir, conv, &pending.mid, Receipt::Refused));
            ReplyResult::Rejected
        }
        // Anything still queued from before (an agy that quit before its next step) goes along, in order;
        // if agy cannot be started, everything stays queued (the next turn at the Mac takes it).
        Route::Resume => {
            if resume_with_queued(dir, conv, record, Some(pending), deps) {
                ReplyResult::Resumed
            } else {
                ReplyResult::Queued
            }
        }
        Route::Queue => {
            let reply = QueuedReply {
                mid: pending.mid.as_str(),
                text: &pending.text,
                ts: pending.ts,
            };
            // TypeScript's `enqueueReply` throws on a failed message write and the handler reads that
            // as malformed (no receipt publish).
            match enqueue_reply(dir, conv, &pending.mid, &reply) {
                Ok(()) => ReplyResult::Queued,
                Err(_) => ReplyResult::Malformed,
            }
        }
    }
}

#[cfg(test)]
// Unix only for now: Antigravity sessions are not on Windows yet, not built on Windows yet.
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::session::marker::{QueuedReply, enqueue_reply, write_nudge};
    use serde_json::json;

    fn conv() -> ConversationId {
        ConversationId::parse("c0ffee").unwrap()
    }

    #[test]
    fn take_is_one_use_ordered_and_refuses_garbage() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyinbox");
        let d = dir.path();
        for (mid, ts) in [("mid_BBBBBB", 5), ("mid_aaaaaa", 5), ("mid_cccccc", 1)] {
            let m = MessageId::parse(mid).unwrap();
            enqueue_reply(
                d,
                &conv(),
                &m,
                &QueuedReply {
                    mid,
                    text: "hi",
                    ts,
                },
            )
            .unwrap();
        }
        let bad = MessageId::parse("mid_badbad").unwrap();
        std::fs::write(
            reply_file(d, &conv(), &bad, AGY_INBOX_SUFFIX),
            "{\"text\":\"tab\\there\"}",
        )
        .unwrap();
        assert!(has_queued_replies(d, &conv()));
        let taken: Vec<String> = take_replies(d, &conv())
            .iter()
            .map(|r| r.mid.as_str().to_owned())
            .collect();
        assert_eq!(taken, ["mid_cccccc", "mid_aaaaaa", "mid_BBBBBB"]);
        assert_eq!(read_receipt(d, &conv(), &bad), Some(Receipt::Refused));
        assert!(!has_queued_replies(d, &conv()));
        assert_eq!(take_replies(d, &conv()), Vec::new());
        assert!(
            !std::fs::read_dir(d)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains(".take"))
        );
    }

    #[test]
    fn receipts_order_like_a_js_object_and_resume_confirms() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyreceipts");
        let d = dir.path();
        for (mid, r) in [
            ("mid_zzzzzz", Receipt::Delivered),
            ("12345678", Receipt::Waking),
            ("00000001", Receipt::Queued),
        ] {
            write_receipt(d, &conv(), &MessageId::parse(mid).unwrap(), r).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let order: Vec<String> = read_receipts(d, &conv(), UnixMillis(0))
            .iter()
            .map(|(m, _)| m.as_str().to_owned())
            .collect();
        assert_eq!(
            order,
            ["12345678", "mid_zzzzzz", "00000001"],
            "an integer-like key first; 00000001 is not one"
        );
        assert!(confirm_resume(d, &conv()));
        assert_eq!(
            read_receipt(d, &conv(), &MessageId::parse("12345678").unwrap()),
            Some(Receipt::Resumed)
        );
        assert!(!confirm_resume(d, &conv()));
    }

    #[test]
    fn nudge_window_and_prune() {
        let dir = crate::base::fsx::testdir::TestDir::new("agynudge");
        let d = dir.path();
        write_nudge(d, &conv(), UnixMillis(1_000_000)).unwrap();
        assert!(nudged_recently(d, &conv(), UnixMillis(1_059_999)));
        assert!(!nudged_recently(d, &conv(), UnixMillis(1_060_000)));
        clear_nudge(d, &conv());
        assert!(!nudged_recently(d, &conv(), UnixMillis(1_000_001)));
        std::fs::write(d.join("x.mid_aaaaaa.agy-inbox.42.take"), "").unwrap();
        std::fs::write(d.join("keep.json"), "").unwrap();
        prune_stale_replies(d, real_now_ms() + INBOX_MAX_AGE_MS + 10_000.0);
        assert!(!d.join("x.mid_aaaaaa.agy-inbox.42.take").exists());
        assert!(d.join("keep.json").exists());
        assert!(is_stale_claim("a.b.agy-inbox.1.cancel") && !is_stale_claim("a.agy-inbox.x.take"));
    }

    fn record(json: &serde_json::Value) -> Record {
        Record::parse(&json.to_string()).unwrap()
    }

    const CLI: &str = "/u/.gemini/antigravity-cli/brain/c0ffee/t.jsonl";
    const APP: &str = "/u/.gemini/antigravity/brain/c0ffee/t.jsonl";

    #[test]
    fn route_table() {
        let live = |p: Pid| p.0 == 42;
        let r = |j: serde_json::Value, resume_alive: bool| {
            reply_route(&record(&j), resume_alive, &live)
        };
        assert_eq!(r(json!({"lastEvent": "working"}), false), Route::Queue);
        let idle = |extra: serde_json::Value| {
            let mut j = json!({"op": "done", "lastEvent": "done", "pid": 7});
            for (k, v) in extra.as_object().unwrap() {
                j[k] = v.clone();
            }
            j
        };
        assert_eq!(
            r(idle(json!({"transcript": CLI, "cwd": "/w"})), true),
            Route::Queue
        );
        assert_eq!(
            r(
                idle(json!({"transcript": APP, "cwd": "/w", "pid": 42})),
                false
            ),
            Route::Reject
        );
        assert_eq!(
            r(
                idle(json!({"transcript": CLI, "cwd": "/w", "pid": 42})),
                false
            ),
            Route::Queue
        );
        assert_eq!(
            r(idle(json!({"transcript": CLI, "cwd": "/w"})), false),
            Route::Resume
        );
        assert_eq!(
            r(
                idle(json!({"transcript": CLI, "origin": {"cwd": "/o"}})),
                false
            ),
            Route::Resume
        );
        assert_eq!(
            r(
                idle(json!({"transcript": CLI, "cwd": 5, "origin": {"cwd": "/o"}})),
                false
            ),
            Route::Reject
        );
        assert_eq!(
            r(idle(json!({"transcript": CLI, "cwd": "rel"})), false),
            Route::Reject
        );
        assert_eq!(r(idle(json!({"cwd": "/w"})), false), Route::Reject);
        assert_eq!(
            r(json!({"agent": "opencode", "pid": 42, "op": "done"}), false),
            Route::Queue
        );
        assert_eq!(
            r(
                json!({"agent": "opencode", "pid": 7, "lastEvent": "working"}),
                true
            ),
            Route::Reject
        );
    }

    #[test]
    fn agy_binary_prefers_the_seam_then_an_absolute_path_entry() {
        let dir = crate::base::fsx::testdir::TestDir::new("agybin");
        let abs = dir.path().join("abs");
        std::fs::create_dir_all(&abs).unwrap();
        std::fs::write(abs.join("agy"), "").unwrap();
        std::fs::set_permissions(
            abs.join("agy"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let path = format!("rel:{}:/nope", abs.display());
        let env = |seam: Option<&'static str>, path: String| {
            move |k: &str| match k {
                "NOMO_AGY_BIN" => seam.map(str::to_owned),
                "PATH" => Some(path.clone()),
                "HOME" => Some("/h".to_owned()),
                _ => None,
            }
        };
        assert_eq!(
            agy_binary(&env(Some("/x/agy"), path.clone())),
            PathBuf::from("/x/agy")
        );
        assert_eq!(agy_binary(&env(Some(""), path)), abs.join("agy"));
        assert_eq!(
            agy_binary(&env(None, "rel:/nope".to_owned())),
            PathBuf::from("/h/.local/bin/agy")
        );
    }

    /// A release build ignores the seam (NOM-359); a dev build and unit tests honour it.
    #[test]
    fn only_a_dev_build_honours_the_agy_seam() {
        let env = |k: &str| (k == "NOMO_AGY_BIN").then(|| "/x/agy".to_owned());
        assert_eq!(agy_seam_in(&env, false), None);
        assert_eq!(agy_seam_in(&env, true).as_deref(), Some("/x/agy"));
        assert_eq!(agy_seam(&env).as_deref(), Some("/x/agy"), "unit tests");
        let relative = |k: &str| (k == "NOMO_AGY_BIN").then(|| "x/agy".to_owned());
        assert_eq!(agy_seam_in(&relative, true), None, "absolute only");
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one conversation's replies end to end, step by step"
    )]
    fn replies_queue_resume_and_requeue() {
        let dir = crate::base::fsx::testdir::TestDir::new("agyreply");
        let d = dir.path();
        let c = conv();
        let started = std::cell::RefCell::new(Vec::new());
        let spawn_ok = |_: &ConversationId, cwd: &str, text: &str| {
            started.borrow_mut().push((cwd.to_owned(), text.to_owned()));
            Some(Pid(4242))
        };
        let dead = |_: Pid| false;
        let deps = ReplyDeps {
            alive: &dead,
            resume: &spawn_ok,
        };
        let fields =
            |mid: &serde_json::Value, text: &serde_json::Value| (mid.clone(), text.clone());
        let send =
            |rec: &Record, f: (serde_json::Value, serde_json::Value), deps: ReplyDeps<'_>| {
                handle_reply_command(
                    ReplyKind::Send,
                    d,
                    &c,
                    rec,
                    ReplyFields {
                        mid: Some(&f.0),
                        text: Some(&f.1),
                    },
                    UnixMillis(1000),
                    deps,
                )
            };
        let working = record(&json!({"agent": "antigravity", "lastEvent": "working"}));
        assert_eq!(
            send(
                &working,
                fields(&json!("mid-aaaaaaaa"), &json!("one")),
                deps
            ),
            ReplyResult::Queued
        );
        assert_eq!(
            send(
                &working,
                fields(&json!("mid-aaaaaaaa"), &json!("again")),
                deps
            ),
            ReplyResult::Duplicate
        );
        assert_eq!(
            send(&working, fields(&json!(5), &json!("x")), deps),
            ReplyResult::Malformed
        );
        assert_eq!(
            send(
                &working,
                fields(&json!("mid-cccccccc"), &json!("a\tb")),
                deps
            ),
            ReplyResult::Malformed
        );

        // An idle CLI conversation: the left-over message rides along with the new one, in order.
        let idle = record(
            &json!({"agent": "antigravity", "op": "done", "pid": 7, "cwd": "/w", "transcript": CLI}),
        );
        assert_eq!(
            send(&idle, fields(&json!("mid-bbbbbbbb"), &json!("two")), deps),
            ReplyResult::Resumed
        );
        assert_eq!(
            started.borrow().as_slice(),
            [("/w".to_owned(), "one\n\ntwo".to_owned())]
        );
        let receipt = |m: &str| read_receipt(d, &c, &MessageId::parse(m).unwrap());
        assert_eq!(
            (receipt("mid-aaaaaaaa"), receipt("mid-bbbbbbbb")),
            (Some(Receipt::Waking), Some(Receipt::Waking))
        );
        assert_eq!(
            std::fs::read_to_string(d.join("c0ffee.agy-resume")).unwrap(),
            "4242"
        );
        assert!(!has_queued_replies(d, &c));

        // The resumed agy died before its first step: its `w` go `x`, the marker goes.
        let out = sweep_stranded_replies(d, &c, &idle, deps);
        assert_eq!(
            out.refused
                .iter()
                .map(MessageId::as_str)
                .collect::<Vec<_>>()
                .len(),
            2
        );
        assert!(!out.resumed);
        assert_eq!(receipt("mid-aaaaaaaa"), Some(Receipt::Refused));
        assert!(!d.join("c0ffee.agy-resume").exists());

        // agy cannot be started: everything goes back to the queue as `q`.
        let spawn_fail = |_: &ConversationId, _: &str, _: &str| None;
        let failing = ReplyDeps {
            alive: &dead,
            resume: &spawn_fail,
        };
        assert_eq!(
            send(
                &idle,
                fields(&json!("mid-dddddddd"), &json!("three")),
                failing
            ),
            ReplyResult::Queued
        );
        assert_eq!(receipt("mid-dddddddd"), Some(Receipt::Queued));
        assert!(has_queued_replies(d, &c));

        // The sweep resumes the stranded message once; a cancel of a taken message is too late.
        let out = sweep_stranded_replies(d, &c, &idle, deps);
        assert!(out.resumed && out.refused.is_empty());
        assert_eq!(started.borrow().last().unwrap().1, "three");
        let mid = MessageId::parse("mid-dddddddd").unwrap();
        assert!(!cancel_reply(d, &c, &mid));
        let app =
            record(&json!({"agent": "antigravity", "op": "done", "cwd": "/w", "transcript": APP}));
        assert_eq!(
            send(&app, fields(&json!("mid-eeeeeeee"), &json!("x")), deps),
            ReplyResult::Rejected
        );
        assert_eq!(receipt("mid-eeeeeeee"), Some(Receipt::Refused));
    }

    /// Non-string inputs reach no validator: the parsers read them as absent (`as_str`), as the TS
    /// validators refuse them.
    #[test]
    fn ledger_agent_antigravity_inbox_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        use crate::session::marker::reply_text;
        for r in rows("ledger-agent-antigravity-inbox.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let (func, _) = name.split_once('/').unwrap();
            let got = match func {
                "replyText" => json!(i.as_str().and_then(reply_text)),
                "replyMessageId" => json!(
                    i.as_str()
                        .and_then(MessageId::parse)
                        .as_ref()
                        .map(MessageId::as_str)
                ),
                "antigravitySurface" => json!(Surface::of(i.as_str()).map(Surface::as_str)),
                "replyRoute" => {
                    let alive: Vec<u64> = i["alivePids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap())
                        .collect();
                    let live = |p: Pid| alive.contains(&u64::from(p.0));
                    let route = reply_route(
                        &record(&i["record"]),
                        i["resumeAlive"].as_bool().unwrap(),
                        &live,
                    );
                    json!(match route {
                        Route::Queue => "queue",
                        Route::Resume => "resume",
                        Route::Reject => "reject",
                    })
                }
                other => panic!("unhandled function {other}"),
            };
            assert_eq!(got, r["expected"], "{name}");
        }
    }
}
