//! The outbox frame file: its format and names, the atomic 0600 write into `outbox/` (0700), and the judge
//! a courier applies before sending one (`outbox.ts` `OutboxFrame`, `checkOutboxFrame`, `parseOutboxName`,
//! `writeOutboxFrame`).
//!
//! A frame is `{"v":1,"sessionId","op","prio","pairingId","agent","event","version","writtenAt","body"}`.
//! `body` is the exact envelope the hook would have uploaded. No secret is stored: the courier reads the
//! pairing secret from `config.json` when it sends, and `pairingId` keeps a frame sealed under an old
//! pairing from ever going out under a new one. `event` is for the trace only.
//!
//! A resolve frame (`v` 2, [`RESOLVE_FRAME_VERSION`]) is the other kind: no envelope, only the request id of
//! a phone card a hook wants retired the moment it saw the answer at the terminal (`outbox/resolve.rs`).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::base::clock::UnixMillis;
use crate::base::fsx::{self, MODE_OWNER_ONLY};
use crate::base::json::{JsonError, from_json_text, from_object_text, to_js_json};
use crate::base::jsstr::utf16_len;
use crate::base::paths::StatePaths;
use crate::base::version::PluginVersion;
use crate::wire::envelope::{Op, Prio};

/// The frame format this build writes and understands; a courier leaves any other `v` alone.
pub const OUTBOX_FRAME_VERSION: u8 = 1;
/// A frame file is never bigger than this (the sealed blob is ≤ 3 KB); nothing past it is read.
pub const OUTBOX_FRAME_MAX_BYTES: usize = 64 * 1024;
/// The outbox directory's mode: only this user may list or plant frames.
pub const OUTBOX_DIR_MODE: u32 = 0o700;

/// A resolve frame's format number: `{"v":2,"kind":"resolve","requestId","pairingId","version","writtenAt"}`,
/// a hook's "retire this card" for the courier to send as `POST /v1/cc/decision/resolve`. Its own number on
/// purpose: a courier that predates it reads it as another format and leaves it alone, so the hook finds it
/// still there and resolves directly (a courier that deleted it as malformed would look like one that sent it).
pub const RESOLVE_FRAME_VERSION: u8 = 2;
/// The only `kind` a resolve-format frame has today; any other is left alone (a newer build's).
const RESOLVE_KIND: &str = "resolve";

/// One frame as a hook writes it. Field order is the file's key order.
#[derive(Debug, Serialize)]
pub struct NewFrame<'a> {
    pub v: u8,
    #[serde(rename = "sessionId")]
    pub session_id: &'a str,
    #[serde(serialize_with = "ser_op")]
    pub op: Op,
    #[serde(serialize_with = "ser_prio")]
    pub prio: Prio,
    #[serde(rename = "pairingId")]
    pub pairing_id: &'a str,
    /// The wire literal of the agent that sealed the frame.
    pub agent: &'a str,
    /// The hook event name, for the trace.
    pub event: &'a str,
    /// The sealing hook's version (`x-cc-version` when the courier sends it).
    pub version: &'a str,
    #[serde(rename = "writtenAt", serialize_with = "ser_millis")]
    pub written_at: UnixMillis,
    /// The envelope's exact JSON text.
    pub body: &'a RawValue,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's serialize_with signature"
)]
fn ser_op<S: serde::Serializer>(op: &Op, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(op.as_str())
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's serialize_with signature"
)]
fn ser_prio<S: serde::Serializer>(prio: &Prio, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u8(prio.as_u8())
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's serialize_with signature"
)]
fn ser_millis<S: serde::Serializer>(ms: &UnixMillis, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_i64(ms.0)
}

impl NewFrame<'_> {
    /// `JSON.stringify(frame)`.
    ///
    /// # Errors
    ///
    /// Only if serialisation fails (it cannot for these fields).
    pub fn to_json(&self) -> Result<String, JsonError> {
        to_js_json(self)
    }
}

/// Per-process counter for the rare process that writes two frames in one millisecond (the `/clear`
/// retire plus the new session's own update): uniqueness is a property of the process, like the temp
/// names in `fsx` (`frameCounter`).
static FRAME_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `<writtenAt, 13 digits>-<pid>-<n>.json`.
fn frame_file_name(written_at: UnixMillis, pid: u32, n: u64) -> String {
    format!("{:013}-{pid}-{n}.json", written_at.0.max(0))
}

/// `writeOutboxFrame`: create `outbox/` (0700) if needed and write the frame atomically 0600. Returns the
/// file name.
///
/// # Errors
///
/// Any I/O error: the caller then uploads directly.
pub fn write_outbox_frame(paths: &StatePaths, frame: &NewFrame<'_>) -> io::Result<String> {
    let text = frame.to_json().map_err(io::Error::other)?;
    write_frame_file(paths, frame.written_at, &text)
}

/// A resolve frame as a hook writes it (see [`RESOLVE_FRAME_VERSION`]). Field order is the file's key order.
#[derive(Debug, Serialize)]
pub struct NewResolveFrame<'a> {
    v: u8,
    kind: &'static str,
    #[serde(rename = "requestId")]
    request_id: &'a str,
    #[serde(rename = "pairingId")]
    pairing_id: &'a str,
    /// The hook's version (`x-cc-version` when the courier sends it).
    version: &'a str,
    #[serde(rename = "writtenAt", serialize_with = "ser_millis")]
    written_at: UnixMillis,
}

impl<'a> NewResolveFrame<'a> {
    pub fn new(
        request_id: &'a str,
        pairing_id: &'a str,
        version: &'a str,
        written_at: UnixMillis,
    ) -> Self {
        Self {
            v: RESOLVE_FRAME_VERSION,
            kind: RESOLVE_KIND,
            request_id,
            pairing_id,
            version,
            written_at,
        }
    }
}

/// [`write_outbox_frame`] for a resolve frame: the same name, folder, mode and atomic write. Returns the file
/// name.
///
/// # Errors
///
/// Any I/O error: the caller then resolves directly.
pub fn write_resolve_frame(paths: &StatePaths, frame: &NewResolveFrame<'_>) -> io::Result<String> {
    let text = to_js_json(frame).map_err(io::Error::other)?;
    write_frame_file(paths, frame.written_at, &text)
}

fn write_frame_file(paths: &StatePaths, written_at: UnixMillis, text: &str) -> io::Result<String> {
    let dir = paths.outbox_dir();
    let name = frame_file_name(
        written_at,
        std::process::id(),
        FRAME_COUNTER.fetch_add(1, Ordering::Relaxed),
    );
    // `outbox/` is made (0700, with any missing parent) only when the write finds it missing.
    fsx::atomic_write_creating_parent(
        &dir.join(&name),
        text.as_bytes(),
        Some(MODE_OWNER_ONLY),
        |parent| fsx::create_dir_all_mode(parent, OUTBOX_DIR_MODE),
    )?;
    Ok(name)
}

/// What a frame file's name says (`parseOutboxName`): no stat, no read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboxName {
    pub written_at: i64,
    /// `….held.json`: a failed `end` the courier keeps for retry (never counted as "stuck").
    pub held: bool,
}

/// `/^(\d{13})-(\d+)-(\d+)(\.held)?\.json$/`.
pub fn parse_outbox_name(name: &str) -> Option<OutboxName> {
    let stem = name.strip_suffix(".json")?;
    let (stem, held) = match stem.strip_suffix(".held") {
        Some(s) => (s, true),
        None => (stem, false),
    };
    let mut parts = stem.splitn(3, '-');
    let written = parts.next()?;
    let pid = parts.next()?;
    let n = parts.next()?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if written.len() != 13 || !digits(written) || !digits(pid) || !digits(n) {
        return None;
    }
    Some(OutboxName {
        written_at: written.parse().ok()?,
        held,
    })
}

/// `/^(\d{13})-.*\.tmp$/`: an atomic write's temp file, never read; the courier deletes an old one.
pub fn parse_outbox_tmp_name(name: &str) -> Option<i64> {
    let written = name.get(..13)?;
    if !written.bytes().all(|b| b.is_ascii_digit())
        || name.get(13..14) != Some("-")
        || !name.as_bytes().ends_with(b".tmp")
        || name.len() < 18
    {
        return None;
    }
    written.parse().ok()
}

/// The name of a frame once the courier holds it for retry, and its plain name back.
pub fn held_name(name: &str) -> String {
    match name.strip_suffix(".json") {
        Some(stem) => format!("{stem}.held.json"),
        None => name.to_owned(),
    }
}

pub fn plain_name(name: &str) -> String {
    match name.strip_suffix(".held.json") {
        Some(stem) => format!("{stem}.json"),
        None => name.to_owned(),
    }
}

/// A frame file's text: never through a link, at most one byte past [`OUTBOX_FRAME_MAX_BYTES`] (so an
/// oversized file still reads as oversized).
///
/// # Errors
///
/// The I/O error when the file is gone, a link, or not a regular file.
pub fn read_outbox_frame_text(path: &Path) -> io::Result<String> {
    fsx::read_state_prefix(path, OUTBOX_FRAME_MAX_BYTES + 1)
}

/// A frame this build would send, as read back from a file.
#[derive(Debug)]
pub struct OutboxFrame {
    pub session_id: String,
    pub op: Op,
    pub prio: Prio,
    pub pairing_id: String,
    pub agent: String,
    pub event: String,
    pub version: PluginVersion,
    pub written_at: f64,
    /// The envelope's JSON text, sent byte for byte.
    pub body: Box<RawValue>,
    /// The envelope's `blob`, the key the delivery bookkeeping binds to.
    pub blob: Option<String>,
}

/// A resolve frame this build sends, as read back from a file.
#[derive(Debug)]
pub struct ResolveFrame {
    pub request_id: String,
    pub pairing_id: String,
    pub version: PluginVersion,
}

/// The judge's verdict on a frame file's text (`checkOutboxFrame`).
#[derive(Debug)]
pub enum FrameCheck {
    /// A frame this build sends.
    Send(OutboxFrame),
    /// A resolve frame this build sends.
    Resolve(ResolveFrame),
    /// It claims this format but is not a valid frame, or is too big: dropped at once, never sent.
    Malformed,
    /// Not JSON, or another format version (a newer helper's, a writer caught mid-write): left alone.
    Unknown,
}

/// Every key a hook envelope can carry; the courier sends the body as is, so it may carry nothing else.
const BODY_KEYS: [&str; 8] = [
    "v",
    "sessionId",
    "op",
    "prio",
    "ts",
    "blob",
    "startedAt",
    "attentionKind",
];

fn raw_str(raw: &RawValue) -> Option<String> {
    let text = raw.get();
    if !text.starts_with('"') {
        return None;
    }
    let mut scratch = None;
    from_json_text::<String>(text, &mut scratch)
}

/// A finite JSON number (a number overflowing a double reads as `Infinity` in JavaScript: not finite).
fn raw_finite(raw: &RawValue) -> Option<f64> {
    serde_json::from_str::<f64>(raw.get())
        .ok()
        .filter(|n| n.is_finite())
}

fn raw_prio(raw: &RawValue) -> Option<Prio> {
    let n = raw_finite(raw)?;
    if n == 0.0 {
        Some(Prio::Normal)
    } else if (n - 1.0).abs() < f64::EPSILON {
        Some(Prio::High)
    } else {
        None
    }
}

/// `shortString`: a string of 1 to 64 UTF-16 units.
fn short_string(raw: &RawValue) -> Option<String> {
    raw_str(raw).filter(|s| (1..=64).contains(&utf16_len(s)))
}

/// `checkOutboxFrame`: [`FrameCheck::Send`] with the frame this build would send, [`FrameCheck::Malformed`]
/// for this format gone wrong, [`FrameCheck::Unknown`] for anything else. A stranger who can write into
/// the state directory reaches this parser, so every field is checked before anything trusts it.
pub fn check_outbox_frame(raw: &str) -> FrameCheck {
    if raw.len() > OUTBOX_FRAME_MAX_BYTES {
        return FrameCheck::Malformed;
    }
    let mut scratch = None;
    let Some(f) = from_object_text::<RawFrame<'_>>(raw, &mut scratch) else {
        return FrameCheck::Unknown;
    };
    let v = f.v.and_then(raw_finite);
    if v == Some(f64::from(OUTBOX_FRAME_VERSION)) {
        judge(&f).map_or(FrameCheck::Malformed, FrameCheck::Send)
    } else if v == Some(f64::from(RESOLVE_FRAME_VERSION))
        && f.kind.and_then(raw_str).as_deref() == Some(RESOLVE_KIND)
    {
        judge_resolve(&f).map_or(FrameCheck::Malformed, FrameCheck::Resolve)
    } else {
        FrameCheck::Unknown
    }
}

/// The worker's request id rule (`isRequestId`): 1 to 128 of `[A-Za-z0-9_-]`. It goes into a request body
/// the courier signs, so a planted file can name nothing else.
fn is_request_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn judge_resolve(f: &RawFrame<'_>) -> Option<ResolveFrame> {
    let request_id = f
        .request_id
        .and_then(raw_str)
        .filter(|id| is_request_id(id))?;
    let pairing_id = f.pairing_id.and_then(raw_str)?;
    f.written_at.and_then(raw_finite)?;
    let version = f
        .version
        .and_then(raw_str)
        .and_then(|v| PluginVersion::parse(&v))?;
    Some(ResolveFrame {
        request_id,
        pairing_id,
        version,
    })
}

#[derive(Deserialize)]
/// A frame file's fields, unjudged (absent and `null` read alike: every top-level field is required).
struct RawFrame<'a> {
    #[serde(borrow, default)]
    v: Option<&'a RawValue>,
    /// A resolve frame's.
    #[serde(borrow, default)]
    kind: Option<&'a RawValue>,
    /// A resolve frame's.
    #[serde(rename = "requestId", borrow, default)]
    request_id: Option<&'a RawValue>,
    #[serde(rename = "sessionId", borrow, default)]
    session_id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    op: Option<&'a RawValue>,
    #[serde(borrow, default)]
    prio: Option<&'a RawValue>,
    #[serde(rename = "pairingId", borrow, default)]
    pairing_id: Option<&'a RawValue>,
    #[serde(borrow, default)]
    agent: Option<&'a RawValue>,
    #[serde(borrow, default)]
    event: Option<&'a RawValue>,
    #[serde(borrow, default)]
    version: Option<&'a RawValue>,
    #[serde(rename = "writtenAt", borrow, default)]
    written_at: Option<&'a RawValue>,
    #[serde(borrow, default)]
    body: Option<&'a RawValue>,
}

fn judge(f: &RawFrame<'_>) -> Option<OutboxFrame> {
    let session_id = f.session_id.and_then(raw_str).filter(|s| !s.is_empty())?;
    let op_text = f.op.and_then(raw_str)?;
    let op = Op::parse(&op_text)?;
    let prio = f.prio.and_then(raw_prio)?;
    let pairing_id = f.pairing_id.and_then(raw_str)?;
    let written_at = f.written_at.and_then(raw_finite)?;
    let version = f
        .version
        .and_then(raw_str)
        .and_then(|v| PluginVersion::parse(&v))?;
    let agent = f.agent.and_then(short_string)?;
    let event = f.event.and_then(raw_str).filter(|e| utf16_len(e) <= 64)?;
    let body = f.body?;
    let mut body_scratch = None;
    let fields: BTreeMap<Cow<'_, str>, &RawValue> =
        from_object_text(body.get(), &mut body_scratch)?;
    let field = |key: &str| fields.get(key).copied();
    if field("sessionId").and_then(raw_str).as_deref() != Some(session_id.as_str())
        || field("op").and_then(raw_str).as_deref() != Some(op_text.as_str())
        || fields.keys().any(|k| !BODY_KEYS.contains(&k.as_ref()))
        || field("v").and_then(raw_finite).is_none()
        || field("ts").and_then(raw_finite).is_none()
    {
        return None;
    }
    if field("prio").is_some_and(|p| raw_prio(p).is_none()) {
        return None;
    }
    let blob = match field("blob") {
        Some(b) => Some(raw_str(b)?),
        None => None,
    };
    if field("startedAt").is_some_and(|s| raw_finite(s).is_none())
        || field("attentionKind").is_some_and(|a| short_string(a).is_none())
    {
        return None;
    }
    Some(OutboxFrame {
        session_id,
        op,
        prio,
        pairing_id,
        agent,
        event,
        version,
        written_at,
        body: body.to_owned(),
        blob,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str =
        r#"{"v":2,"sessionId":"s1","op":"update","prio":0,"ts":1700000000000,"blob":"QUJD"}"#;

    fn frame_text(body: &str) -> String {
        let body: &RawValue = serde_json::from_str(body).unwrap();
        NewFrame {
            v: OUTBOX_FRAME_VERSION,
            session_id: "s1",
            op: Op::Update,
            prio: Prio::Normal,
            pairing_id: "0123456789abcdef0123456789abcdef",
            agent: "claude",
            event: "PreToolUse",
            version: "2.5.4",
            written_at: UnixMillis(1_700_000_000_123),
            body,
        }
        .to_json()
        .unwrap()
    }

    #[test]
    fn a_written_frame_reads_back_and_its_shape_is_frozen() {
        let text = frame_text(BODY);
        assert_eq!(
            text,
            format!(
                r#"{{"v":1,"sessionId":"s1","op":"update","prio":0,"pairingId":"0123456789abcdef0123456789abcdef","agent":"claude","event":"PreToolUse","version":"2.5.4","writtenAt":1700000000123,"body":{BODY}}}"#
            )
        );
        let FrameCheck::Send(f) = check_outbox_frame(&text) else {
            panic!("not sendable: {text}");
        };
        assert_eq!(
            (f.session_id.as_str(), f.op, f.blob.as_deref()),
            ("s1", Op::Update, Some("QUJD"))
        );
        assert_eq!(f.body.get(), BODY);
    }

    /// `outbox/` is created on demand, owner-only, and an existing folder is written into as is.
    #[cfg(unix)] // Windows: asserts Unix file modes
    #[test]
    fn the_writer_creates_an_owner_only_outbox_when_it_is_missing() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::base::fsx::testdir::TestDir::new("frame-dir");
        let paths = StatePaths::at(dir.path().join("cc"));
        let body: &RawValue = serde_json::from_str(BODY).unwrap();
        let frame = NewFrame {
            v: OUTBOX_FRAME_VERSION,
            session_id: "s1",
            op: Op::Update,
            prio: Prio::Normal,
            pairing_id: "0123456789abcdef0123456789abcdef",
            agent: "claude",
            event: "PreToolUse",
            version: "2.5.4",
            written_at: UnixMillis(1_700_000_000_123),
            body,
        };
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let first = write_outbox_frame(&paths, &frame).unwrap();
        assert_eq!(mode(&paths.outbox_dir()), OUTBOX_DIR_MODE);
        let second = write_outbox_frame(&paths, &frame).unwrap();
        assert_ne!(first, second);
        for name in [first, second] {
            let file = paths.outbox_dir().join(name);
            assert_eq!(mode(&file), MODE_OWNER_ONLY);
            assert!(matches!(
                check_outbox_frame(&std::fs::read_to_string(file).unwrap()),
                FrameCheck::Send(_)
            ));
        }
    }

    #[test]
    fn the_judge_refuses_what_it_should() {
        let malformed = [
            BODY.replace(r#""blob":"QUJD""#, r#""blob":null"#),
            BODY.replace(r#""ts":1700000000000"#, r#""ts":1e400"#),
            BODY.replace(r#""sessionId":"s1""#, r#""sessionId":"s2""#),
            BODY.replace(r#""prio":0"#, r#""prio":2"#),
            BODY.replace(r#""blob":"QUJD""#, r#""x-cc-role":"watchdog""#),
            BODY.replace(r#""blob":"QUJD""#, r#""attentionKind":"""#),
        ];
        for body in &malformed {
            assert!(
                matches!(check_outbox_frame(&frame_text(body)), FrameCheck::Malformed),
                "{body}"
            );
        }
        assert!(matches!(
            check_outbox_frame(
                &frame_text(BODY).replace(r#""version":"2.5.4""#, r#""version":"2.5 4""#)
            ),
            FrameCheck::Malformed
        ));
        assert!(matches!(
            check_outbox_frame(&frame_text(BODY).replace(r#""v":1"#, r#""v":2"#)),
            FrameCheck::Unknown
        ));
        assert!(matches!(
            check_outbox_frame("not json"),
            FrameCheck::Unknown
        ));
        assert!(matches!(check_outbox_frame("[1]"), FrameCheck::Unknown));
        assert!(matches!(
            check_outbox_frame(&" ".repeat(OUTBOX_FRAME_MAX_BYTES + 1)),
            FrameCheck::Malformed
        ));
        // A blob-less end (the /clear retire) is a valid frame.
        let end = r#"{"v":2,"sessionId":"s1","op":"update","prio":0,"ts":1}"#;
        assert!(matches!(
            check_outbox_frame(&frame_text(end)),
            FrameCheck::Send(_)
        ));
    }

    /// A resolve frame: its frozen shape, read back, and every field judged (a planted file reaches this).
    #[test]
    fn a_resolve_frame_reads_back_and_the_judge_refuses_what_it_should() {
        let text = to_js_json(&NewResolveFrame::new(
            "4f1c-Req_9",
            "0123456789abcdef0123456789abcdef",
            "2.5.8",
            UnixMillis(1_700_000_000_123),
        ))
        .unwrap();
        assert_eq!(
            text,
            r#"{"v":2,"kind":"resolve","requestId":"4f1c-Req_9","pairingId":"0123456789abcdef0123456789abcdef","version":"2.5.8","writtenAt":1700000000123}"#
        );
        let FrameCheck::Resolve(r) = check_outbox_frame(&text) else {
            panic!("not a resolve: {text}");
        };
        assert_eq!(
            (r.request_id.as_str(), r.version.as_str()),
            ("4f1c-Req_9", "2.5.8")
        );
        for bad in [
            text.replace("4f1c-Req_9", "a b"),
            text.replace("4f1c-Req_9", ""),
            text.replace("4f1c-Req_9", &"x".repeat(129)),
            text.replace(r#""2.5.8""#, r#""2.5 8""#),
            text.replace("1700000000123", "null"),
            text.replace(r#""pairingId":"0123456789abcdef0123456789abcdef","#, ""),
        ] {
            assert!(
                matches!(check_outbox_frame(&bad), FrameCheck::Malformed),
                "{bad}"
            );
        }
        // Another kind, or no kind, under this format number: a newer build's, left alone.
        for other in [
            text.replace(r#""kind":"resolve""#, r#""kind":"later""#),
            text.replace(r#""kind":"resolve","#, ""),
        ] {
            assert!(
                matches!(check_outbox_frame(&other), FrameCheck::Unknown),
                "{other}"
            );
        }
    }

    #[test]
    fn names() {
        assert_eq!(
            frame_file_name(UnixMillis(5), 42, 0),
            "0000000000005-42-0.json"
        );
        assert_eq!(
            parse_outbox_name("1700000000123-42-0.json"),
            Some(OutboxName {
                written_at: 1_700_000_000_123,
                held: false
            })
        );
        assert_eq!(
            parse_outbox_name("1700000000123-42-0.held.json").map(|n| n.held),
            Some(true)
        );
        for bad in [
            "170000000012-42-0.json",
            "1700000000123-42.json",
            "1700000000123-4x-0.json",
            "x.json",
        ] {
            assert_eq!(parse_outbox_name(bad), None, "{bad}");
        }
        assert_eq!(held_name("a.json"), "a.held.json");
        assert_eq!(plain_name("a.held.json"), "a.json");
        assert_eq!(
            parse_outbox_tmp_name("1700000000123-42-0.json.42.0.tmp"),
            Some(1_700_000_000_123)
        );
        assert_eq!(parse_outbox_tmp_name("1700000000123.tmp"), None);
    }

    /// `ledger-outbox-frame`: TS `checkOutboxFrame(raw)` → the frame (as TS returns it, `v` included),
    /// `"malformed"`, or null (another format, left alone), compared as exact JSON text.
    #[test]
    fn ledger_outbox_frame_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-outbox-frame.json") {
            let name = str_at(&r, "/name");
            let raw = match r["input"]["oversized"].as_object() {
                Some(o) => {
                    let mut frame = o["frame"].clone();
                    let pad = usize::try_from(o["padChars"].as_u64().unwrap()).unwrap();
                    frame["pad"] = "x".repeat(pad).into();
                    frame.to_string()
                }
                None => str_at(&r, "/input/raw").to_owned(),
            };
            let got = match check_outbox_frame(&raw) {
                FrameCheck::Send(f) => format!(
                    r#"{{"v":{OUTBOX_FRAME_VERSION},"sessionId":{},"op":"{}","prio":{},"pairingId":{},"agent":{},"event":{},"version":{},"writtenAt":{},"body":{}}}"#,
                    serde_json::Value::from(f.session_id),
                    f.op.as_str(),
                    f.prio.as_u8(),
                    serde_json::Value::from(f.pairing_id),
                    serde_json::Value::from(f.agent),
                    serde_json::Value::from(f.event),
                    serde_json::Value::from(f.version.as_str()),
                    crate::base::json::js_number_text(f.written_at),
                    f.body.get()
                ),
                FrameCheck::Malformed => r#""malformed""#.to_owned(),
                FrameCheck::Unknown => "null".to_owned(),
                FrameCheck::Resolve(_) => {
                    panic!("{name}: a TypeScript row read as a resolve frame")
                }
            };
            assert_eq!(got, r["expected"].to_string(), "{name}");
        }
    }
}
