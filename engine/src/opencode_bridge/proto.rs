//! The bridge's wire: JSON lines between the OpenCode plugin (`src/opencode/bridge.ts`) and
//! `nomo opencode-bridge` (plan 3.9). Every line is parsed into a typed, size-limited message here, and
//! nowhere else; what does not parse is refused (RUST-STYLE 6: the plugin runs in another process).
//!
//! # The protocol (version 1, see [`PROTOCOLS`])
//!
//! One JSON object per `\n`-terminated UTF-8 line, at most [`LINE_MAX`] bytes, either way. A request
//! that expects an answer carries a numeric `id`; its answer carries the same `id` and never a `type`.
//! Events carry a `type` and no `id`. Unknown keys are ignored (an older bridge may meet a newer plugin).
//!
//! | Request (plugin → bridge) | Answer |
//! | -- | -- |
//! | `hello {id, proto, pid, ppid, version, controls?}` | `{id, proto, paired, machine?, version}`, or `{id, error:"proto", supported}` and exit |
//! | `send {id, dir?, frame, extra?}` | `{id, delivered, sealed}` |
//! | `hold {id, requestId, input, detail?, grant?, cardExtra?}` | `{id, line, granted, delegated}` (when the hold ends) |
//! | `cancel {requestId}` | none: the hold withdraws its card and answers `line: null` |
//! | `resolve {id, requestId}` | `{id, ok}` |
//! | `receipt {id, sessionId, mid, state}` | `{id, ok}` |
//! | `take {id, sessionId}` | `{id, interrupt, replies: [{mid, text}]}` (taken off disk now) |
//! | `trace {event}` | none |
//!
//! | Event (bridge → plugin) | Meaning |
//! | -- | -- |
//! | `pending {sessionId}` | the phone left a reply or an interrupt for one of this server's sessions; nothing is taken yet |
//! | `helper {ok}` | the 2.x idle guard's verdict changed: is a helper of this version or newer running? |
//!
//! - `hello.proto` is the protocol the plugin speaks. The bridge serves any version in [`PROTOCOLS`] and
//!   answers in it (`proto` echoes it). Any other — including none — is answered
//!   `{id, error:"proto", supported:[…]}`, traced (`oc-proto`), and the bridge exits; the plugin then
//!   stays inert (fails open) until OpenCode restarts. The plugin also refuses an answer whose `proto`
//!   is not its own. Every later request assumes the hello's protocol.
//! - `hello.pid`/`ppid` are the OpenCode server's: the record's `pid` and `origin.ppid`. `controls` (2.x
//!   only; its presence marks a 2.x host) names what that OpenCode can honour from the phone, and turns on
//!   the reply/interrupt watch and the idle guard.
//! - `send.frame` is `{sessionId, op, prio, status, detail?, title?, model?, plan?, startedAt, turnStartedAt?}`
//!   (`startedAt` epoch ms, `turnStartedAt` epoch s). `extra` (2.x only) is the append-last blob keys
//!   `{controls?, phase?, retryAt?, retryReason?, outcome?, outcomeReason?, stopCode?,
//!   resetAt?, bgAgents?}`; the bridge appends
//!   the session's reply receipts as `replies`. `dir` is the plugin instance's pinned directory.
//! - `hold.input` is the synthesized hook stdin, as text. `requestId` is the plugin's v4 UUID (the card's
//!   decision id, so it can `resolve` it later). `cardExtra` is `{permissionProjectGrant?, controls?}`.
//!   `line` is the decision line, or `null` (released, expired, refused, cancelled, fail-open).
//! - `receipt.state` is `d` (delivered) or `x` (refused).
//! - THE CLAIM RULE (NOM-257, NOM-258): nothing the phone left leaves the disk until a plugin instance has
//!   claimed its session. Each watch tick the bridge announces `pending` for every session whose record
//!   is this server's (agent `opencode`, `pid` = `hello.pid`: on disk, so a restarted bridge knows them
//!   too) and that has a reply or an interrupt waiting. Only the instance that owns the session answers,
//!   with `take`, for a session the bridge re-checks is still this server's (else the answer is empty and
//!   nothing is touched, NOM-266); the bridge hands the commands over in the answer and removes their files
//!   once that answer is written. `interrupt` is true only for a fresh flag on a host that can interrupt
//!   (a stale or unsupported one is traced and dropped). An announcement nobody claims costs nothing: it
//!   is repeated on the next tick while the files are there. A second `take` finds nothing, unless the
//!   first answer was full: an answer is one line of at most [`LINE_MAX`] bytes, so replies go in oldest
//!   first while they fit and the rest stay on disk for the next announcement.
//! - `trace.event` is a flat object of at most [`TRACE_KEYS_MAX`] scalars; it is written to
//!   `permission-trace.log` as `{ts, pid, ...event, agent:"opencode"}`.
//! - A request with an `id` that cannot be parsed is answered `{id, error:"bad-request"}`; one without a
//!   usable `id` is dropped.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::json::JsonObject;
use crate::base::procs::Pid;
use crate::session::SessionId;
use crate::session::marker::{MessageId, Receipt};
use crate::wire::blob::Status;
use crate::wire::envelope::{Op, Prio};

/// The protocol versions this bridge serves. A plugin is held in OpenCode's memory for the life of the
/// server while the binary on disk can be updated under it, so `hello` names the plugin's version: a
/// newer bridge keeps serving every older protocol listed here, and refuses any other (the plugin then
/// stays inert until OpenCode restarts). Version 1: this module as written.
pub const PROTOCOLS: &[u32] = &[1];

/// The longest line either side writes or reads. A real request is a few KB; the largest is a hold whose
/// tool input carries a long command.
pub const LINE_MAX: usize = 1024 * 1024;
/// A `trace` event: at most this many keys, each value a scalar, a string at most [`TRACE_TEXT_MAX`] bytes.
pub const TRACE_KEYS_MAX: usize = 32;
pub const TRACE_TEXT_MAX: usize = 1024;
/// A directory path, a title, a model id or a detail longer than this is refused (the blob caps them far
/// lower; this only bounds what the bridge holds).
const TEXT_MAX: usize = 64 * 1024;

/// A request's sequence number, chosen by the plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestNo(pub u64);

/// A decision id the plugin minted with `crypto.randomUUID()`: a lowercase v4-shaped UUID. It is spliced
/// into a relay URL and a marker, so nothing else is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RequestId(String);

impl RequestId {
    pub fn parse(v: &str) -> Option<Self> {
        let groups = [8, 4, 4, 4, 12];
        let mut parts = v.split('-');
        let shaped = groups.iter().all(|len| {
            parts.next().is_some_and(|p| {
                p.len() == *len && p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
        }) && parts.next().is_none();
        shaped.then(|| Self(v.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What a 2.x OpenCode can honour from the phone (`hello.controls`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Controls {
    pub reply: bool,
    pub interrupt: bool,
}

/// `hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    /// The protocol version the plugin speaks ([`PROTOCOLS`]); 0 when it named none.
    pub proto: u32,
    /// The OpenCode server's pid (the record's `pid`).
    pub pid: Pid,
    /// Its parent (the record's `origin.ppid`).
    pub ppid: u32,
    /// Present on 2.x only.
    pub controls: Option<Controls>,
}

/// One planned frame (`send.frame`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub session: SessionId,
    pub op: Op,
    pub prio: Prio,
    pub status: Status,
    pub detail: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub plan: Option<String>,
    pub started_at: UnixMillis,
    pub turn_started_at: Option<UnixSeconds>,
}

/// The 2.x honest-state keys of one frame (`send.extra`), sealed append-last in this order
/// (docs/opencode-2x-remote-contract.md); `replies` is the bridge's own and follows them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Extra {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<&'static str>,
    #[serde(rename = "retryAt", skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<i64>,
    #[serde(rename = "retryReason", skip_serializing_if = "Option::is_none")]
    pub retry_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<&'static str>,
    #[serde(rename = "outcomeReason", skip_serializing_if = "Option::is_none")]
    pub outcome_reason: Option<String>,
    #[serde(rename = "stopCode", skip_serializing_if = "Option::is_none")]
    pub stop_code: Option<&'static str>,
    #[serde(rename = "resetAt", skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
    #[serde(rename = "bgAgents", skip_serializing_if = "Option::is_none")]
    pub bg_agents: Option<u32>,
}

/// `send`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Send {
    pub dir: Option<String>,
    pub frame: Frame,
    /// Present on 2.x only (even when empty).
    pub extra: Option<Extra>,
}

/// The card's extra keys (`hold.cardExtra`), sealed last in this order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CardExtra {
    #[serde(
        rename = "permissionProjectGrant",
        skip_serializing_if = "Option::is_none"
    )]
    pub permission_project_grant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls: Option<Vec<String>>,
}

/// `hold`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub request_id: RequestId,
    pub input: String,
    pub detail: Option<String>,
    pub grant: Option<String>,
    pub card_extra: Option<CardExtra>,
}

/// One parsed request.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Hello(RequestNo, Hello),
    Send(RequestNo, Box<Send>),
    Hold(RequestNo, Box<Hold>),
    Cancel(RequestId),
    Resolve(RequestNo, RequestId),
    Receipt {
        id: RequestNo,
        session: SessionId,
        mid: MessageId,
        state: Receipt,
    },
    Take(RequestNo, SessionId),
    Trace(JsonObject),
}

/// What one line came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Request(Request),
    /// Not a request we can serve; answer `bad-request` when it carried an id.
    Bad(Option<RequestNo>),
}

// ---- the raw shapes (owned: an internally tagged enum buffers its content anyway) -----------------

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Wire {
    Hello {
        id: RequestNo,
        #[serde(default)]
        proto: u32,
        pid: u32,
        ppid: u32,
        #[serde(default)]
        controls: Option<Vec<String>>,
    },
    Send {
        id: RequestNo,
        #[serde(default)]
        dir: Option<String>,
        frame: Box<WireFrame>,
        #[serde(default)]
        extra: Option<Box<WireExtra>>,
    },
    Hold {
        id: RequestNo,
        #[serde(rename = "requestId")]
        request_id: String,
        input: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        grant: Option<String>,
        #[serde(rename = "cardExtra", default)]
        card_extra: Option<WireCardExtra>,
    },
    Cancel {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    Resolve {
        id: RequestNo,
        #[serde(rename = "requestId")]
        request_id: String,
    },
    Receipt {
        id: RequestNo,
        #[serde(rename = "sessionId")]
        session_id: String,
        mid: String,
        state: String,
    },
    Take {
        id: RequestNo,
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    Trace {
        event: JsonObject,
    },
}

#[derive(Deserialize)]
struct WireFrame {
    #[serde(rename = "sessionId")]
    session_id: String,
    op: String,
    prio: u8,
    status: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(rename = "startedAt")]
    started_at: f64,
    #[serde(rename = "turnStartedAt", default)]
    turn_started_at: Option<f64>,
}

#[derive(Deserialize)]
struct WireExtra {
    #[serde(default)]
    controls: Option<Vec<String>>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(rename = "retryAt", default)]
    retry_at: Option<f64>,
    #[serde(rename = "retryReason", default)]
    retry_reason: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(rename = "outcomeReason", default)]
    outcome_reason: Option<String>,
    #[serde(rename = "stopCode", default)]
    stop_code: Option<String>,
    #[serde(rename = "resetAt", default)]
    reset_at: Option<f64>,
    #[serde(rename = "bgAgents", default)]
    bg_agents: Option<u32>,
}

#[derive(Deserialize)]
struct WireCardExtra {
    #[serde(rename = "permissionProjectGrant", default)]
    permission_project_grant: Option<String>,
    #[serde(default)]
    controls: Option<Vec<String>>,
}

/// Just the id of a line that failed to parse as a whole.
#[derive(Deserialize)]
struct IdOnly {
    id: RequestNo,
}

/// Parse one line. Never panics; anything malformed is [`Parsed::Bad`].
pub fn parse(line: &str) -> Parsed {
    if line.len() > LINE_MAX {
        return Parsed::Bad(None);
    }
    match serde_json::from_str::<Wire>(line) {
        Ok(wire) => validate(wire),
        Err(_) => Parsed::Bad(serde_json::from_str::<IdOnly>(line).ok().map(|i| i.id)),
    }
}

/// A part of a request that is present but not acceptable.
#[derive(Debug)]
struct Refused;

impl Wire {
    /// The id a refusal is answered with (cancel and trace answer nothing).
    fn id(&self) -> Option<RequestNo> {
        match self {
            Wire::Hello { id, .. }
            | Wire::Send { id, .. }
            | Wire::Hold { id, .. }
            | Wire::Resolve { id, .. }
            | Wire::Receipt { id, .. }
            | Wire::Take { id, .. } => Some(*id),
            Wire::Cancel { .. } | Wire::Trace { .. } => None,
        }
    }
}

fn validate(wire: Wire) -> Parsed {
    let id = wire.id();
    match typed(wire) {
        Ok(request) => Parsed::Request(request),
        Err(Refused) => Parsed::Bad(id),
    }
}

fn typed(wire: Wire) -> Result<Request, Refused> {
    Ok(match wire {
        Wire::Hello {
            id,
            proto,
            pid,
            ppid,
            controls,
        } => {
            if pid == 0 {
                return Err(Refused);
            }
            Request::Hello(
                id,
                Hello {
                    proto,
                    pid: Pid(pid),
                    ppid,
                    controls: controls.map(|names| Controls {
                        reply: names.iter().any(|n| n == "reply"),
                        interrupt: names.iter().any(|n| n == "interrupt"),
                    }),
                },
            )
        }
        Wire::Send {
            id,
            dir,
            frame,
            extra,
        } => Request::Send(
            id,
            Box::new(Send {
                dir: bounded(dir)?,
                frame: validate_frame(*frame)?,
                extra: extra.map(|e| validate_extra(*e)).transpose()?,
            }),
        ),
        Wire::Hold {
            id,
            request_id,
            input,
            detail,
            grant,
            card_extra,
        } => Request::Hold(
            id,
            Box::new(Hold {
                request_id: RequestId::parse(&request_id).ok_or(Refused)?,
                input,
                detail: bounded(detail)?,
                grant: bounded(grant)?,
                card_extra: card_extra.map(validate_card_extra).transpose()?,
            }),
        ),
        Wire::Cancel { request_id } => {
            Request::Cancel(RequestId::parse(&request_id).ok_or(Refused)?)
        }
        Wire::Resolve { id, request_id } => {
            Request::Resolve(id, RequestId::parse(&request_id).ok_or(Refused)?)
        }
        Wire::Receipt {
            id,
            session_id,
            mid,
            state,
        } => Request::Receipt {
            id,
            session: SessionId::parse(&session_id).ok_or(Refused)?,
            mid: MessageId::parse(&mid).ok_or(Refused)?,
            state: match state.as_str() {
                "d" => Receipt::Delivered,
                "x" => Receipt::Refused,
                _ => return Err(Refused),
            },
        },
        Wire::Take { id, session_id } => {
            Request::Take(id, SessionId::parse(&session_id).ok_or(Refused)?)
        }
        Wire::Trace { event } => Request::Trace(validate_trace(event)?),
    })
}

/// The `id` of a line too long to parse whole (NOM-259), read from its first bytes: the top-level keys are
/// walked in order up to `id`, so a request whose `id` comes before the cut (the plugin writes `type`,
/// then `id`) is still answered `bad-request` instead of leaving its caller waiting forever.
pub fn overlong_id(prefix: &[u8]) -> Option<RequestNo> {
    use serde::de::{self, IgnoredAny, MapAccess, Visitor};

    struct FindId<'c>(&'c std::cell::Cell<Option<RequestNo>>);

    impl<'de> Visitor<'de> for FindId<'_> {
        type Value = ();

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a request object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key == "id" {
                    let id = map.next_value()?;
                    // Taken only once what follows it parses too: a number at the very end of the
                    // prefix may itself be cut short, and the wrong id would answer another request.
                    map.next_key::<IgnoredAny>()?;
                    self.0.set(Some(id));
                    // Stop here: the rest of the line was cut off, and parsing on would only fail.
                    return Err(de::Error::custom("found"));
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let found = std::cell::Cell::new(None);
    // Its error is expected (the stop above, or the cut): only what was found counts.
    let _ = serde::Deserializer::deserialize_map(
        &mut serde_json::Deserializer::from_slice(prefix),
        FindId(&found),
    );
    found.get()
}

/// An optional text within [`TEXT_MAX`].
fn bounded(v: Option<String>) -> Result<Option<String>, Refused> {
    match v {
        Some(s) if s.len() > TEXT_MAX => Err(Refused),
        other => Ok(other),
    }
}

fn validate_frame(f: WireFrame) -> Result<Frame, Refused> {
    Ok(Frame {
        session: SessionId::parse(&f.session_id).ok_or(Refused)?,
        op: Op::parse(&f.op).ok_or(Refused)?,
        prio: match f.prio {
            0 => Prio::Normal,
            1 => Prio::High,
            _ => return Err(Refused),
        },
        status: match f.status.as_str() {
            "working" => Status::Working,
            "needsAttention" => Status::NeedsAttention,
            "done" => Status::Done,
            _ => return Err(Refused),
        },
        detail: bounded(f.detail)?,
        title: bounded(f.title)?,
        model: bounded(f.model)?,
        plan: bounded(f.plan)?,
        started_at: UnixMillis(whole(f.started_at)?),
        turn_started_at: f.turn_started_at.map(whole).transpose()?.map(UnixSeconds),
    })
}

/// A finite, non-negative number floored to a whole one (epoch stamps).
fn whole(n: f64) -> Result<i64, Refused> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "range-checked just above: 0 ≤ n < 2^53, so the floor is exact in i64"
    )]
    (n.is_finite() && (0.0..9_007_199_254_740_992.0).contains(&n))
        .then(|| n.floor() as i64)
        .ok_or(Refused)
}

/// The closed control names, in the plugin's order; anything else is dropped.
fn control_names(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .filter(|n| matches!(n.as_str(), "reply" | "interrupt" | "denyNote"))
        .take(3)
        .collect()
}

/// One of a closed set of literals.
fn one_of(v: Option<String>, allowed: &[&'static str]) -> Result<Option<&'static str>, Refused> {
    v.map(|s| allowed.iter().find(|a| **a == s).copied().ok_or(Refused))
        .transpose()
}

fn validate_extra(e: WireExtra) -> Result<Extra, Refused> {
    let stop_code = one_of(e.stop_code, &["limit", "signIn"])?;
    Ok(Extra {
        controls: e.controls.map(control_names),
        phase: one_of(e.phase, &["compacting"])?,
        retry_at: e.retry_at.map(whole).transpose()?,
        retry_reason: one_of(e.retry_reason, &["rateLimited"])?,
        outcome: one_of(e.outcome, &["failed", "interrupted"])?,
        outcome_reason: match e.outcome_reason {
            Some(r) if r.len() > TRACE_TEXT_MAX => return Err(Refused),
            other => other,
        },
        stop_code,
        reset_at: e
            .reset_at
            .filter(|_| stop_code == Some("limit"))
            .map(whole)
            .transpose()?,
        bg_agents: e.bg_agents,
    })
}

fn validate_card_extra(c: WireCardExtra) -> Result<CardExtra, Refused> {
    Ok(CardExtra {
        permission_project_grant: bounded(c.permission_project_grant)?,
        controls: c.controls.map(control_names),
    })
}

/// A flat object of scalars, bounded in keys and text.
fn validate_trace(event: JsonObject) -> Result<JsonObject, Refused> {
    let flat = event.len() <= TRACE_KEYS_MAX
        && event.iter().all(|(k, v)| {
            k.len() <= 64
                && match v {
                    Value::Null | Value::Bool(_) | Value::Number(_) => true,
                    Value::String(s) => s.len() <= TRACE_TEXT_MAX,
                    Value::Array(_) | Value::Object(_) => false,
                }
        });
    flat.then_some(event).ok_or(Refused)
}

// ---- what the bridge writes ------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct HelloAnswer<'a> {
    pub id: RequestNo,
    /// The protocol this bridge will speak with the plugin: the plugin's own.
    pub proto: u32,
    pub paired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<&'a str>,
    pub version: &'a str,
}

/// A `hello` in a protocol this bridge does not speak: it says which it does, then exits.
#[derive(Debug, Serialize)]
pub struct ProtoRefused {
    pub id: RequestNo,
    pub error: &'static str,
    pub supported: &'static [u32],
}

#[derive(Debug, Serialize)]
pub struct SendAnswer {
    pub id: RequestNo,
    pub delivered: bool,
    pub sealed: bool,
}

/// `line` is written as `null` when the hold printed nothing.
#[derive(Debug, Serialize)]
pub struct HoldAnswer<'a> {
    pub id: RequestNo,
    pub line: Option<&'a str>,
    pub granted: bool,
    pub delegated: bool,
}

#[derive(Debug, Serialize)]
pub struct OkAnswer {
    pub id: RequestNo,
    pub ok: bool,
}

#[derive(Debug, Serialize)]
pub struct BadRequest {
    pub id: RequestNo,
    pub error: &'static str,
}

/// One reply in a [`TakeAnswer`].
#[derive(Debug, Serialize)]
pub struct TakenMessage<'a> {
    pub mid: &'a str,
    pub text: &'a str,
}

/// What a `take` consumed: a fresh interrupt for a host that can act on it, then the replies, oldest first.
#[derive(Debug, Serialize)]
pub struct TakeAnswer<'a> {
    pub id: RequestNo,
    pub interrupt: bool,
    pub replies: Vec<TakenMessage<'a>>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event<'a> {
    Pending {
        #[serde(rename = "sessionId")]
        session_id: &'a str,
    },
    Helper {
        ok: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    const RID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    fn req(line: &str) -> Request {
        match parse(line) {
            Parsed::Request(r) => r,
            Parsed::Bad(id) => panic!("refused {line}: {id:?}"),
        }
    }

    #[test]
    fn hello_marks_2x_by_its_controls() {
        let Request::Hello(id, h) = req(
            r#"{"type":"hello","id":1,"proto":1,"pid":42,"ppid":7,"version":"2.5.4","controls":["reply","denyNote"]}"#,
        ) else {
            panic!()
        };
        assert_eq!(id, RequestNo(1));
        assert_eq!((h.proto, h.pid, h.ppid), (1, Pid(42), 7));
        assert_eq!(
            h.controls,
            Some(Controls {
                reply: true,
                interrupt: false
            })
        );
        let Request::Hello(_, h) = req(r#"{"type":"hello","id":1,"pid":42,"ppid":7}"#) else {
            panic!()
        };
        assert_eq!((h.controls, h.proto), (None, 0)); // no proto named: refused by the bridge
        assert_eq!(
            parse(r#"{"type":"hello","id":3,"pid":0,"ppid":7}"#),
            Parsed::Bad(Some(RequestNo(3)))
        );
    }

    #[test]
    fn send_parses_the_frame_and_types_the_extra_keys() {
        let Request::Send(_, s) = req(
            r#"{"type":"send","id":2,"dir":"/w/api","frame":{"sessionId":"ses_1","op":"done","prio":0,"status":"done","title":"T","startedAt":1700000000000.5,"turnStartedAt":1700000001},"extra":{"controls":["reply","bogus"],"outcome":"failed","outcomeReason":"bad key","stopCode":"limit","resetAt":1798370400,"bgAgents":2,"unknown":1}}"#,
        ) else {
            panic!()
        };
        assert_eq!(s.dir.as_deref(), Some("/w/api"));
        assert_eq!(s.frame.op, Op::Done);
        assert_eq!(s.frame.started_at, UnixMillis(1_700_000_000_000));
        assert_eq!(s.frame.turn_started_at, Some(UnixSeconds(1_700_000_001)));
        let extra = s.extra.unwrap();
        assert_eq!(
            serde_json::to_string(&extra).unwrap(),
            r#"{"controls":["reply"],"outcome":"failed","outcomeReason":"bad key","stopCode":"limit","resetAt":1798370400,"bgAgents":2}"#
        );
    }

    #[test]
    fn a_malformed_request_is_refused_with_its_id() {
        for bad in [
            r#"{"type":"send","id":5,"frame":{"sessionId":"../x","op":"start","prio":0,"status":"working","startedAt":1}}"#,
            r#"{"type":"send","id":5,"frame":{"sessionId":"s","op":"bogus","prio":0,"status":"working","startedAt":1}}"#,
            r#"{"type":"send","id":5,"frame":{"sessionId":"s","op":"start","prio":2,"status":"working","startedAt":1}}"#,
            r#"{"type":"send","id":5,"frame":{"sessionId":"s","op":"start","prio":0,"status":"working","startedAt":-1}}"#,
            r#"{"type":"send","id":5,"frame":{"sessionId":"s","op":"start","prio":0,"status":"working","startedAt":1},"extra":{"phase":"other"}}"#,
            r#"{"type":"send","id":5,"frame":{"sessionId":"s","op":"done","prio":0,"status":"done","startedAt":1},"extra":{"stopCode":"other"}}"#,
            r#"{"type":"hold","id":5,"requestId":"not-a-uuid","input":"{}"}"#,
            r#"{"type":"hold","id":5,"requestId":"0F8FAD5B-D9CB-469F-A165-70867728950E","input":"{}"}"#,
            r#"{"type":"receipt","id":5,"sessionId":"ses_1","mid":"short","state":"d"}"#,
            r#"{"type":"receipt","id":5,"sessionId":"ses_1","mid":"abcd1234","state":"q"}"#,
            r#"{"type":"nope","id":5}"#,
        ] {
            assert_eq!(parse(bad), Parsed::Bad(Some(RequestNo(5))), "{bad}");
        }
        assert_eq!(parse("not json"), Parsed::Bad(None));
        assert_eq!(
            parse(r#"{"type":"cancel","requestId":"x"}"#),
            Parsed::Bad(None)
        );
        assert_eq!(
            parse(r#"{"type":"trace","event":{"nested":{"a":1}}}"#),
            Parsed::Bad(None)
        );
        let long = format!(
            r#"{{"type":"trace","event":{{"m":"{}"}}}}"#,
            "x".repeat(LINE_MAX)
        );
        assert_eq!(parse(&long), Parsed::Bad(None));
    }

    #[test]
    fn hold_cancel_resolve_receipt_and_trace() {
        let Request::Hold(_, h) = req(&format!(
            r#"{{"type":"hold","id":4,"requestId":"{RID}","input":"{{\"session_id\":\"s\"}}","grant":"cmd:ls","cardExtra":{{"permissionProjectGrant":"cmd:ls","controls":["reply"]}}}}"#
        )) else {
            panic!()
        };
        assert_eq!(h.request_id.as_str(), RID);
        assert_eq!(h.input, r#"{"session_id":"s"}"#);
        assert_eq!(
            serde_json::to_string(&h.card_extra.unwrap()).unwrap(),
            r#"{"permissionProjectGrant":"cmd:ls","controls":["reply"]}"#
        );
        assert!(matches!(
            req(&format!(r#"{{"type":"cancel","requestId":"{RID}"}}"#)),
            Request::Cancel(_)
        ));
        assert!(matches!(
            req(&format!(
                r#"{{"type":"resolve","id":9,"requestId":"{RID}"}}"#
            )),
            Request::Resolve(RequestNo(9), _)
        ));
        assert!(matches!(
            req(r#"{"type":"receipt","id":9,"sessionId":"ses_1","mid":"abcd1234","state":"x"}"#),
            Request::Receipt {
                state: Receipt::Refused,
                ..
            }
        ));
        assert!(matches!(
            req(r#"{"type":"take","id":9,"sessionId":"ses_1"}"#),
            Request::Take(RequestNo(9), _)
        ));
        assert_eq!(
            parse(r#"{"type":"take","id":9,"sessionId":"../x"}"#),
            Parsed::Bad(Some(RequestNo(9)))
        );
        let Request::Trace(e) =
            req(r#"{"type":"trace","event":{"event":"oc-replied","status":200,"via":"client"}}"#)
        else {
            panic!()
        };
        assert_eq!(e.len(), 3);
    }

    #[test]
    fn an_overlong_line_keeps_the_id_it_carried_before_the_cut() {
        let cut = |line: &str, at: usize| overlong_id(line.as_bytes().get(..at).unwrap());
        let hold = format!(
            r#"{{"type":"hold","id":7,"requestId":"{RID}","input":"{}"}}"#,
            "漢".repeat(64)
        );
        assert_eq!(cut(&hold, 33), Some(RequestNo(7))); // `{"type":"hold","id":7,"requestId"`
        assert_eq!(cut(&hold, 60), Some(RequestNo(7)));
        assert_eq!(cut(&hold, hold.len() - 1), Some(RequestNo(7)));
        // Cut through a multi-byte character after the id: still found.
        assert_eq!(cut(&hold, hold.len() - 3), Some(RequestNo(7)));
        // Cut before the id, inside it, or before the next key proves it whole; no id; not an object: none.
        assert_eq!(cut(&hold, 20), None);
        assert_eq!(cut(&hold, 21), None);
        assert_eq!(cut(&hold, 22), None);
        assert_eq!(cut(&hold, 32), None);
        assert_eq!(cut(r#"{"type":"hold","id":123,"x":1}"#, 22), None); // `"id":12` must not answer 12
        assert_eq!(cut(r#"{"type":"hold","id":123}"#, 24), Some(RequestNo(123)));
        assert_eq!(cut(r#"{"type":"trace","event":{"m":"xxxxx"}}"#, 30), None);
        assert_eq!(cut(r#"{"type":"hold","id":"7","input":"x"}"#, 30), None);
        assert_eq!(overlong_id(b"xxxxxxxx"), None);
        assert_eq!(overlong_id(b"[1,2,3"), None);
        assert_eq!(overlong_id(b""), None);
    }

    #[test]
    fn answers_and_events_keep_their_key_order() {
        let line = serde_json::to_string(&HoldAnswer {
            id: RequestNo(3),
            line: None,
            granted: true,
            delegated: false,
        })
        .unwrap();
        assert_eq!(
            line,
            r#"{"id":3,"line":null,"granted":true,"delegated":false}"#
        );
        let ev = serde_json::to_string(&Event::Pending {
            session_id: "ses_1",
        })
        .unwrap();
        assert_eq!(ev, r#"{"type":"pending","sessionId":"ses_1"}"#);
        let take = serde_json::to_string(&TakeAnswer {
            id: RequestNo(4),
            interrupt: true,
            replies: vec![TakenMessage {
                mid: "abcd1234",
                text: "hi",
            }],
        })
        .unwrap();
        assert_eq!(
            take,
            r#"{"id":4,"interrupt":true,"replies":[{"mid":"abcd1234","text":"hi"}]}"#
        );
        assert_eq!(
            serde_json::to_string(&Event::Helper { ok: true }).unwrap(),
            r#"{"type":"helper","ok":true}"#
        );
    }
}
