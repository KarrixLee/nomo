//! The LAN transport's PURE wire contract (`core/lan-wire.ts`, TR-60..66), shared by both ends of the
//! loopback: the helper HOSTS it (`lan::listener`), the blocked permission hold CONSUMES it
//! (`hold::loopback`, a ~300 ms `answer-poll` and nothing else).
//!
//! Everything here is pure: no sockets, no timers, no filesystem. Every function parses phone-authored,
//! tag-protected text that is still hostile until proven well-formed (RUST-STYLE 6): typed structs with
//! JavaScript's `typeof` leniency, size limits counted in UTF-16 units exactly as `.length` counts them.
//!
//! THE WIRE (frozen; the iOS `CCLanClient` implements the mirror image), documented in full in
//! `lan::listener`:
//!
//! ```text
//! POST http://<host>:<port>/v1/lan
//! request  body: {"p":"<base64 iv(12)||ct||tag(16), AES-256-GCM under `K_lan`>"}
//! response body: {"p":"<same format>"} 200 | {} 400 on ANY rejection
//! sealed request  plaintext: {"v":1,"op":"<op>","ts":<epoch ms>,"nonce":"<b64url 16B>","payload":{…}}
//! sealed response plaintext: {"v":1,"reqNonce":"<echo>","ts":<epoch ms>,"payload":{…}}
//! ```

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::base::clock::UnixMillis;
use crate::base::json::{LenientNumber, LenientStr, from_json_text, from_object_text};
use crate::base::jsstr::{js_exact_integer, utf16_len};

/// The single endpoint. Anything else is a 400: there is no index, no health page, no discovery URL.
pub const LAN_PATH: &str = "/v1/lan";
/// Envelope version, inner request AND response. Bumped only on a breaking plaintext-shape change.
pub const LAN_ENVELOPE_VERSION: u8 = 1;
/// How old a sealed `ts` may be. Mirrors the worker path's `COMMAND_TTL_MS` so the two channels expire the
/// same intent at the same moment: a phone that raced both legs must not have one of them still accepted
/// after the other went stale.
pub const LAN_TTL_MS: i64 = 120_000;
/// How far a sealed `ts` may sit in the future. Mirrors `COMMAND_FUTURE_SKEW_MS`.
pub const LAN_FUTURE_SKEW_MS: i64 = 30_000;
/// How old an `answer-poll`'s `ts` may be. Only a hold on this machine sends one (the op exists only on
/// loopback), sealed as it goes out and checked against the same clock, so it needs none of the phone's
/// slack. The replay window keeps a nonce until its envelope is stale, so this short life is what lets every
/// hold the listener admits poll at once without filling the loopback window (plan D82, NOM-253).
pub const LAN_ANSWER_POLL_TTL_MS: i64 = 10_000;
/// How far an `answer-poll`'s `ts` may sit in the future: margin for a clock step between the hold's
/// reading and the listener's (the same clock, so nothing else).
pub const LAN_ANSWER_POLL_FUTURE_SKEW_MS: i64 = 2_000;
/// Upper bound on the nonce string the listener will remember, so its seen-set cannot be grown by long
/// values. The phone sends base64url of 16 CSPRNG bytes = 22 characters.
pub const LAN_NONCE_MAX_CHARS: usize = 64;
/// Upper bound on the op name (UTF-16 units).
pub const LAN_OP_MAX_CHARS: usize = 32;
/// Answer-blob ceiling: the worker's `MAX_ANSWER_BLOB_CHARS` (3072) verbatim. The LAN leg could physically
/// carry more, but a phone seals the answer ONCE and sends the identical ciphertext down both legs: a blob
/// this side accepted and the worker refused would be a silent split brain between the two channels.
pub const LAN_ANSWER_BLOB_MAX_CHARS: usize = 3072;
/// Upper bound on a `command` op's inner sealed blob: the worker's `MAX_COMMAND_BLOB_CHARS` (20480) verbatim,
/// for the same split-brain reason. 20480 fits a 4,000-UTF-16-unit Antigravity reply (≈16.4 K base64), CJK
/// included. A payload-field ceiling the iOS `CCLanClient` mirrors; the sealed envelope stays far under
/// [`LAN_BODY_MAX_BYTES`].
pub const LAN_COMMAND_BLOB_MAX_CHARS: usize = 20_480;
/// Longest a `frames`/`state` long-poll may be held open. The phone asks for at most this; anything larger
/// is a client bug and is refused rather than clamped, so both ends always agree on the deadline.
pub const LAN_FRAMES_WAIT_MAX_MS: u64 = 25_000;
/// Request-body ceiling. A command envelope is a few hundred bytes; 64 KB is enormous headroom and still
/// bounds what a hostile LAN peer can make the helper buffer. Enforced on Content-Length AND on the
/// streamed bytes (a chunked body has no honest Content-Length).
pub const LAN_BODY_MAX_BYTES: usize = 65_536;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
/// `lan.json` is three small fields.
pub const LAN_STATE_READ_LIMIT: usize = 4096;

/// `^[A-Za-z0-9_-]{1,128}$`: the worker's `REQID_RE` verbatim (`server/src/decision.ts`). The two channels
/// carry the SAME ids, so a phone that raced both legs must not have one of them accept an id the other
/// refuses. The SAME charset gates a `read` op's session id, where it is also the path-traversal defence:
/// no dot, no slash, no separator of any kind can survive it.
pub fn is_wire_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The ops this build serves, parsed once at the boundary. An authenticated op this build does not know
/// is `Unknown`: it gets the SEALED `bad-op` answer, so a newer phone can tell "old Mac" from "unreachable".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanOp {
    Ping,
    Command,
    Answer,
    AnswerPoll,
    Frames,
    State,
    Read,
    Unknown,
}

impl LanOp {
    pub fn parse(op: &str) -> LanOp {
        match op {
            "ping" => LanOp::Ping,
            "command" => LanOp::Command,
            "answer" => LanOp::Answer,
            "answer-poll" => LanOp::AnswerPoll,
            "frames" => LanOp::Frames,
            "state" => LanOp::State,
            "read" => LanOp::Read,
            _ => LanOp::Unknown,
        }
    }
}

/// The inner request envelope, after the outer seal opened. Every field is phone-authored and
/// tag-protected; nothing here is trustworthy before the GCM tag verified.
#[derive(Debug)]
pub struct LanEnvelope<'a> {
    /// The op name exactly as sent (traced as `op`), 1..=32 UTF-16 units.
    pub op_name: Cow<'a, str>,
    pub op: LanOp,
    /// The sealed timestamp, epoch ms (any finite number, as `typeof ts === "number"` accepts).
    pub ts: f64,
    pub nonce: Cow<'a, str>,
    /// The op's payload: a JSON object, kept as text until the op's own parser reads it.
    pub payload: &'a RawValue,
}

#[derive(Deserialize)]
struct EnvelopeFields<'a> {
    #[serde(default)]
    v: LenientNumber,
    #[serde(borrow, default)]
    op: LenientStr<'a>,
    #[serde(default)]
    ts: LenientNumber,
    #[serde(borrow, default)]
    nonce: LenientStr<'a>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
    /// Only a RESPONSE carries it. Requests and responses are sealed under the same `K_lan` with no AAD
    /// (frozen wire), so a response reflected back at the listener must never read as a request (plan D84).
    #[serde(rename = "reqNonce", borrow, default)]
    req_nonce: Option<&'a RawValue>,
}

/// Why an opened plaintext is not an envelope; each maps to the trace reason TypeScript used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeError {
    /// Not JSON at all: TypeScript's `decryptBlob` threw inside its `JSON.parse` (`decrypt`).
    NotJson,
    /// JSON, but not a well-formed envelope (`envelope`).
    Shape,
}

/// Is this raw JSON value an object (not `null`, not an array)?
fn is_object(raw: &RawValue) -> bool {
    raw.get()
        .trim_start_matches([' ', '\t', '\n', '\r'])
        .starts_with('{')
}

/// `parseLanEnvelope` on the opened plaintext: an object with `v === 1`, `op` a string of 1..=32 units,
/// `ts` a finite number, `nonce` a string of 1..=64 units and `payload` a non-array object, and no
/// response-only `reqNonce` (plan D84).
///
/// # Errors
///
/// [`EnvelopeError::NotJson`] for text `JSON.parse` refuses, [`EnvelopeError::Shape`] otherwise.
pub fn parse_envelope<'a>(
    text: &'a str,
    scratch: &'a mut Option<String>,
) -> Result<LanEnvelope<'a>, EnvelopeError> {
    let Some(fields) = from_object_text::<EnvelopeFields<'_>>(text, scratch) else {
        let mut probe = None;
        return Err(
            if from_json_text::<serde::de::IgnoredAny>(text, &mut probe).is_some() {
                EnvelopeError::Shape
            } else {
                EnvelopeError::NotJson
            },
        );
    };
    let shape = EnvelopeError::Shape;
    if fields.req_nonce.is_some() || fields.v.0 != Some(f64::from(LAN_ENVELOPE_VERSION)) {
        return Err(shape);
    }
    let op = fields
        .op
        .0
        .filter(|op| (1..=LAN_OP_MAX_CHARS).contains(&utf16_len(op)))
        .ok_or(shape)?;
    let ts = fields.ts.0.filter(|t| t.is_finite()).ok_or(shape)?;
    let nonce = fields
        .nonce
        .0
        .filter(|n| (1..=LAN_NONCE_MAX_CHARS).contains(&utf16_len(n)))
        .ok_or(shape)?;
    let payload = fields.payload.filter(|p| is_object(p)).ok_or(shape)?;
    Ok(LanEnvelope {
        op: LanOp::parse(&op),
        op_name: op,
        ts,
        nonce,
        payload,
    })
}

/// An op's freshness bounds, `(max age, max future skew)` in ms: the worker channel's for everything the
/// phone sends, the hold's own short ones for `answer-poll`.
pub fn freshness(op: LanOp) -> (i64, i64) {
    match op {
        LanOp::AnswerPoll => (LAN_ANSWER_POLL_TTL_MS, LAN_ANSWER_POLL_FUTURE_SKEW_MS),
        _ => (LAN_TTL_MS, LAN_FUTURE_SKEW_MS),
    }
}

/// Freshness on the AUTHENTICATED clock: the worker channel's exact bounds (`lanEnvelopeIsFresh`) for a
/// phone op, [`LAN_ANSWER_POLL_TTL_MS`] for a hold's `answer-poll`.
#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far below 2^53, so the conversion is exact"
)]
pub fn envelope_is_fresh(op: LanOp, ts: f64, now: UnixMillis) -> bool {
    let (ttl, skew) = freshness(op);
    let now = now.0 as f64;
    if ts > now + skew as f64 {
        return false;
    }
    now - ts <= ttl as f64
}

/// A `frames` / `state` request (byte-identical shapes): "everything newer than `since_seq`, and if there
/// is nothing, hold the response up to `wait_ms`". Both REQUIRED.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramesRequest {
    pub since_seq: u64,
    pub wait_ms: u64,
}

#[derive(Deserialize)]
struct FramesFields {
    #[serde(rename = "sinceSeq", default)]
    since_seq: LenientNumber,
    #[serde(rename = "waitMs", default)]
    wait_ms: LenientNumber,
}

/// A whole number within `0..=hi` (`Number.isInteger` plus the range), as an unsigned integer.
fn integer_in(n: Option<f64>, hi: f64) -> Option<u64> {
    let n = n?;
    if !(0.0..=hi).contains(&n) {
        return None;
    }
    u64::try_from(js_exact_integer(n)?).ok()
}

/// `parseLanFramesRequest`: integers only, `sinceSeq` 0..=`MAX_SAFE_INTEGER`, `waitMs` 0..=25000. Out of
/// range is refused, never clamped.
pub fn parse_frames_request(payload: &RawValue) -> Option<FramesRequest> {
    let mut scratch = None;
    let f: FramesFields = from_object_text(payload.get(), &mut scratch)?;
    #[expect(clippy::cast_precision_loss, reason = "25000 is exact in a double")]
    let wait_max = LAN_FRAMES_WAIT_MAX_MS as f64;
    Some(FramesRequest {
        since_seq: integer_in(f.since_seq.0, MAX_SAFE_INTEGER)?,
        wait_ms: integer_in(f.wait_ms.0, wait_max)?,
    })
}

/// What a `read` op may ask for. FROZEN strings, mirrored verbatim by the iOS `CCLanClient`: they name the
/// blob fields the worker's 3072-char ceiling truncates (the Plan-picker markdown, the permission card's
/// fuller context and, NOM-239, its question set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadWhat {
    Plan,
    PermissionDetail,
    PermissionQuestions,
}

impl ReadWhat {
    pub fn parse(what: &str) -> Option<ReadWhat> {
        Some(match what {
            "plan" => ReadWhat::Plan,
            "permission-detail" => ReadWhat::PermissionDetail,
            "permission-questions" => ReadWhat::PermissionQuestions,
            _ => return None,
        })
    }
}

/// A `read` request. Both fields REQUIRED.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub what: ReadWhat,
    /// Passed the [`is_wire_id`] gate: safe to turn into `<sessions>/<id>.json`.
    pub session_id: String,
}

#[derive(Deserialize)]
struct ReadFields<'a> {
    #[serde(borrow, default)]
    what: LenientStr<'a>,
    #[serde(rename = "sessionId", borrow, default)]
    session_id: LenientStr<'a>,
}

/// `parseLanReadRequest`: an unknown `what` is refused rather than defaulted (a phone asking for something
/// this build cannot serve must not silently get the other field), and the session id must pass the gate.
pub fn parse_read_request(payload: &RawValue) -> Option<ReadRequest> {
    let mut scratch = None;
    let f: ReadFields<'_> = from_object_text(payload.get(), &mut scratch)?;
    let what = ReadWhat::parse(f.what.get()?)?;
    let session_id = f.session_id.get().filter(|id| is_wire_id(id))?;
    Some(ReadRequest {
        what,
        session_id: session_id.to_owned(),
    })
}

#[derive(Deserialize)]
struct RequestIdField<'a> {
    #[serde(rename = "requestId", borrow, default)]
    request_id: LenientStr<'a>,
}

/// The `requestId` of a payload when it passes the [`is_wire_id`] gate (`requestIdOf`). ONE helper because
/// TWO ops read it, `answer` (phone → store) and `answer-poll` (hold ← store), and they must apply the
/// identical gate: an id one op took while the other refused would split one answer's journey in two.
pub fn parse_request_id(payload: &RawValue) -> Option<String> {
    let mut scratch = None;
    let f: RequestIdField<'_> = from_object_text(payload.get(), &mut scratch)?;
    f.request_id
        .get()
        .filter(|id| is_wire_id(id))
        .map(str::to_owned)
}

/// An `answer` payload: the gated requestId and the still-sealed answer blob (never opened here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerRequest {
    pub request_id: String,
    pub answer_blob: String,
}

/// Why an `answer` payload was refused: each is its own trace reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerError {
    RequestId,
    Blob,
}

#[derive(Deserialize)]
struct AnswerFields<'a> {
    #[serde(rename = "requestId", borrow, default)]
    request_id: LenientStr<'a>,
    #[serde(rename = "answerBlob", borrow, default)]
    answer_blob: LenientStr<'a>,
}

/// The `answer` op's payload: `requestId` through the gate, `answerBlob` a string of 1..=3072 units.
///
/// # Errors
///
/// [`AnswerError::RequestId`] first (TypeScript checks it first), then [`AnswerError::Blob`].
pub fn parse_answer(payload: &RawValue) -> Result<AnswerRequest, AnswerError> {
    let mut scratch = None;
    let f: AnswerFields<'_> =
        from_object_text(payload.get(), &mut scratch).ok_or(AnswerError::RequestId)?;
    let request_id = f
        .request_id
        .get()
        .filter(|id| is_wire_id(id))
        .ok_or(AnswerError::RequestId)?;
    let blob = f
        .answer_blob
        .get()
        .filter(|b| (1..=LAN_ANSWER_BLOB_MAX_CHARS).contains(&utf16_len(b)))
        .ok_or(AnswerError::Blob)?;
    Ok(AnswerRequest {
        request_id: request_id.to_owned(),
        answer_blob: blob.to_owned(),
    })
}

#[derive(Deserialize)]
struct CommandFields<'a> {
    #[serde(borrow, default)]
    blob: LenientStr<'a>,
}

/// The `command` op's payload: the still-sealed command blob, a string of 1..=20480 units.
pub fn parse_command(payload: &RawValue) -> Option<String> {
    let mut scratch = None;
    let f: CommandFields<'_> = from_object_text(payload.get(), &mut scratch)?;
    f.blob
        .get()
        .filter(|b| (1..=LAN_COMMAND_BLOB_MAX_CHARS).contains(&utf16_len(b)))
        .map(str::to_owned)
}

/// Loopback-only gate for the `answer-poll` op (`isLoopbackAddress`): the IPv4 loopback /8, IPv6 `::1`,
/// and their `::ffff:` v4-mapped form. Anything else, including this machine's own LAN address, is NOT
/// loopback: the op must be unreachable from the network the listener is bound to.
pub fn is_loopback_address(address: &str) -> bool {
    if address.is_empty() {
        return false;
    }
    let bare = address.strip_prefix("::ffff:").unwrap_or(address);
    bare == "::1" || bare == "127.0.0.1" || bare.starts_with("127.")
}

/// What `lan.json` holds. `lid` identifies this LISTENER INSTANCE (not the machine): the phone caches
/// per-lid, so a changed lid tells it "everything you cached about this endpoint is void".
#[derive(Debug, Clone, PartialEq)]
pub struct LanState {
    pub port: u16,
    pub lid: String,
    pub created_at: f64,
}

/// `lan.json` as the listener writes it (`{"port","lid","createdAt"}`, JSON.stringify order).
#[derive(Debug, Serialize)]
pub struct LanStateFile<'a> {
    pub port: u16,
    pub lid: &'a str,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
}

#[derive(Deserialize)]
struct LanStateFields<'a> {
    #[serde(default)]
    port: LenientNumber,
    #[serde(borrow, default)]
    lid: LenientStr<'a>,
    #[serde(rename = "createdAt", default)]
    created_at: LenientNumber,
}

/// `parseLanState`: anything malformed reads as "no persisted state" (bind fresh / no loopback poll): a
/// corrupt file must never keep the listener from coming up or make a hold fail. `port` an integer
/// 1..=65535, `lid` 1..=128 UTF-16 units, `createdAt` a finite number else 0.
pub fn parse_lan_state(raw: &str) -> Option<LanState> {
    let mut scratch = None;
    let f: LanStateFields<'_> = from_object_text(raw, &mut scratch)?;
    let port = f
        .port
        .0
        .filter(|p| (1.0..=65_535.0).contains(p))
        .and_then(js_exact_integer)?;
    let lid = f.lid.get().filter(|l| (1..=128).contains(&utf16_len(l)))?;
    Some(LanState {
        port: u16::try_from(port).ok()?,
        lid: lid.to_owned(),
        created_at: f.created_at.0.unwrap_or(0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    /// spec/vectors/ledger-lan-wire.json: parseLanState and isLoopbackAddress, every row.
    #[test]
    fn ledger_lan_wire_vectors() {
        for row in rows("ledger-lan-wire.json") {
            let name = str_at(&row, "/name");
            let expected = row.get("expected").unwrap();
            if name.starts_with("parseLanState") {
                let got = parse_lan_state(str_at(&row, "/input/raw"));
                match got {
                    None => assert!(expected.is_null(), "{name}"),
                    Some(s) => {
                        assert_eq!(Some(u64::from(s.port)), expected["port"].as_u64(), "{name}");
                        assert_eq!(Some(s.lid.as_str()), expected["lid"].as_str(), "{name}");
                        assert_eq!(Some(s.created_at), expected["createdAt"].as_f64(), "{name}");
                    }
                }
            } else {
                // An absent or non-string address is `undefined`/a number in TypeScript: not loopback.
                let got = row
                    .pointer("/input/address")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(is_loopback_address);
                assert_eq!(Some(got), expected.as_bool(), "{name}");
            }
        }
    }

    #[test]
    fn envelope_shapes() {
        // A response reflected back is never a request, even one that also carries request keys (D84).
        let mut s = None;
        assert_eq!(
            parse_envelope(
                r#"{"v":1,"op":"ping","ts":5,"nonce":"n","reqNonce":"n","payload":{}}"#,
                &mut s
            )
            .map(|e| e.op),
            Err(EnvelopeError::Shape)
        );
        let ok = r#"{"v":1,"op":"ping","ts":5,"nonce":"n","payload":{}}"#;
        let mut s = None;
        let e = parse_envelope(ok, &mut s).unwrap();
        assert_eq!((e.op, e.ts), (LanOp::Ping, 5.0));
        assert_eq!((&*e.op_name, &*e.nonce), ("ping", "n"));
        let mut s = None;
        assert_eq!(
            parse_envelope(
                r#"{"v":1,"op":"frobnicate","ts":5,"nonce":"n","payload":{}}"#,
                &mut s
            )
            .map(|e| e.op)
            .ok(),
            Some(LanOp::Unknown)
        );
        let long_op = format!(
            r#"{{"v":1,"op":"{}","ts":5,"nonce":"n","payload":{{}}}}"#,
            "o".repeat(33)
        );
        let long_nonce = format!(
            r#"{{"v":1,"op":"ping","ts":5,"nonce":"{}","payload":{{}}}}"#,
            "n".repeat(65)
        );
        for bad in [
            r#"{"hello":"world"}"#,
            r#"{"v":2,"op":"ping","ts":5,"nonce":"n","payload":{}}"#,
            r#"{"v":"1","op":"ping","ts":5,"nonce":"n","payload":{}}"#,
            r#"{"v":1,"op":"","ts":5,"nonce":"n","payload":{}}"#,
            r#"{"v":1,"op":"ping","ts":"5","nonce":"n","payload":{}}"#,
            r#"{"v":1,"op":"ping","ts":5,"nonce":"","payload":{}}"#,
            r#"{"v":1,"op":"ping","ts":5,"nonce":"n","payload":[]}"#,
            r#"{"v":1,"op":"ping","ts":5,"nonce":"n","payload":null}"#,
            r#"{"v":1,"op":"ping","ts":5,"nonce":"n"}"#,
            "[1]",
            "5",
            long_op.as_str(),
            long_nonce.as_str(),
        ] {
            let mut s = None;
            assert_eq!(
                parse_envelope(bad, &mut s).err(),
                Some(EnvelopeError::Shape),
                "{bad}"
            );
        }
        let mut s = None;
        assert_eq!(
            parse_envelope("not json", &mut s).err(),
            Some(EnvelopeError::NotJson)
        );
        // An escaped nonce is still a nonce (JSON.parse unescapes it).
        let mut s = None;
        assert_eq!(
            parse_envelope(
                r#"{"v":1,"op":"ping","ts":5,"nonce":"ab","payload":{}}"#,
                &mut s
            )
            .map(|e| e.nonce.into_owned())
            .ok(),
            Some("ab".to_owned())
        );
    }

    #[test]
    fn freshness_bounds() {
        let now = UnixMillis(1_000_000_000);
        for op in [
            LanOp::Ping,
            LanOp::Command,
            LanOp::Answer,
            LanOp::Frames,
            LanOp::Unknown,
        ] {
            assert!(envelope_is_fresh(op, 1_000_000_000.0, now));
            assert!(envelope_is_fresh(op, 1_000_000_000.0 - 120_000.0, now));
            assert!(!envelope_is_fresh(op, 1_000_000_000.0 - 120_001.0, now));
            assert!(envelope_is_fresh(op, 1_000_000_000.0 + 30_000.0, now));
            assert!(!envelope_is_fresh(op, 1_000_000_000.0 + 30_001.0, now));
        }
        // A hold's answer-poll: sealed on this machine, by this clock, the moment it is sent.
        let poll = LanOp::AnswerPoll;
        assert!(envelope_is_fresh(poll, 1_000_000_000.0 - 10_000.0, now));
        assert!(!envelope_is_fresh(poll, 1_000_000_000.0 - 10_001.0, now));
        assert!(envelope_is_fresh(poll, 1_000_000_000.0 + 2_000.0, now));
        assert!(!envelope_is_fresh(poll, 1_000_000_000.0 + 2_001.0, now));
    }

    #[test]
    fn frames_request_is_frozen() {
        let ok = |t: &str| parse_frames_request(&raw(t));
        assert_eq!(
            ok(r#"{"sinceSeq":0,"waitMs":25000}"#),
            Some(FramesRequest {
                since_seq: 0,
                wait_ms: 25_000
            })
        );
        assert_eq!(
            ok(r#"{"sinceSeq":9007199254740991,"waitMs":0}"#).map(|r| r.since_seq),
            Some(9_007_199_254_740_991)
        );
        assert_eq!(
            ok(r#"{"sinceSeq":3.0,"waitMs":1}"#).map(|r| r.since_seq),
            Some(3)
        );
        for bad in [
            r"{}",
            r#"{"sinceSeq":0}"#,
            r#"{"waitMs":0}"#,
            r#"{"sinceSeq":-1,"waitMs":0}"#,
            r#"{"sinceSeq":1.5,"waitMs":0}"#,
            r#"{"sinceSeq":9007199254740992,"waitMs":0}"#,
            r#"{"sinceSeq":0,"waitMs":25001}"#,
            r#"{"sinceSeq":0,"waitMs":-1}"#,
            r#"{"sinceSeq":"0","waitMs":0}"#,
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn read_request_gate() {
        let ok = |t: &str| parse_read_request(&raw(t));
        assert_eq!(
            ok(r#"{"what":"plan","sessionId":"abc-1_2"}"#),
            Some(ReadRequest {
                what: ReadWhat::Plan,
                session_id: "abc-1_2".into()
            })
        );
        assert_eq!(
            ok(r#"{"what":"permission-questions","sessionId":"s"}"#).map(|r| r.what),
            Some(ReadWhat::PermissionQuestions)
        );
        assert_eq!(
            ok(r#"{"what":"permission-detail","sessionId":"s"}"#).map(|r| r.what),
            Some(ReadWhat::PermissionDetail)
        );
        let long = format!(r#"{{"what":"plan","sessionId":"{}"}}"#, "x".repeat(129));
        for bad in [
            r#"{"what":"plans","sessionId":"s"}"#,
            r#"{"sessionId":"s"}"#,
            r#"{"what":"plan"}"#,
            r#"{"what":"plan","sessionId":"../etc"}"#,
            r#"{"what":"plan","sessionId":"a.b"}"#,
            r#"{"what":"plan","sessionId":""}"#,
            r#"{"what":"plan","sessionId":7}"#,
            long.as_str(),
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn answer_and_command_payloads() {
        let blob = "A".repeat(LAN_ANSWER_BLOB_MAX_CHARS);
        assert_eq!(
            parse_answer(&raw(&format!(
                r#"{{"requestId":"req-1","answerBlob":"{blob}"}}"#
            )))
            .map(|a| a.request_id),
            Ok("req-1".into())
        );
        for (bad, why) in [
            (
                r#"{"requestId":"not a request id","answerBlob":"B"}"#,
                AnswerError::RequestId,
            ),
            (
                r#"{"requestId":"","answerBlob":"B"}"#,
                AnswerError::RequestId,
            ),
            (
                r#"{"requestId":7,"answerBlob":"B"}"#,
                AnswerError::RequestId,
            ),
            (r#"{"requestId":"req-1"}"#, AnswerError::Blob),
            (
                r#"{"requestId":"req-1","answerBlob":""}"#,
                AnswerError::Blob,
            ),
        ] {
            assert_eq!(parse_answer(&raw(bad)).err(), Some(why), "{bad}");
        }
        let over = format!(r#"{{"requestId":"r","answerBlob":"{blob}A"}}"#);
        assert_eq!(parse_answer(&raw(&over)).err(), Some(AnswerError::Blob));
        let cmd = |n: usize| parse_command(&raw(&format!(r#"{{"blob":"{}"}}"#, "A".repeat(n))));
        assert!(cmd(20_480).is_some());
        assert!(cmd(20_481).is_none());
        assert!(cmd(0).is_none());
        assert!(parse_command(&raw("{}")).is_none());
        assert_eq!(
            parse_request_id(&raw(r#"{"requestId":"x"}"#)),
            Some("x".into())
        );
        assert_eq!(parse_request_id(&raw(r#"{"requestId":"bad id"}"#)), None);
    }

    #[test]
    fn lan_state_file_round_trips() {
        let text = crate::base::json::to_js_json(&LanStateFile {
            port: 4123,
            lid: "abc",
            created_at: 7,
        })
        .unwrap();
        assert_eq!(text, r#"{"port":4123,"lid":"abc","createdAt":7}"#);
        assert_eq!(parse_lan_state(&text).map(|s| s.port), Some(4123));
    }
}
