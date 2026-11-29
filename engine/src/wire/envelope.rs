//! The clear v2 envelope the relay sees (`hook.ts` `buildEnvelope`; the helper's builders in
//! `cc-watchdog.ts:262-424, 992-1001`).
//!
//! Absent means absent: an optional field is never written as `null` (a `"blob":null` is a 400), and a
//! blob-less `end` is the relay's hard delete while a hook `SessionEnd` carries a sealed done blob.
//! The key ORDER differs by producer and is frozen per producer, so the shape is an explicit choice:
//!
//! | Shape | Order |
//! | -- | -- |
//! | [`Shape::Hook`] | `v, sessionId, op, prio, ts, startedAt?, attentionKind?, blob?` |
//! | [`Shape::Corrective`] (done, working, heartbeat) | `v, sessionId, op, prio, ts, blob, startedAt?, attentionKind?` |
//! | [`Shape::NeedsAttention`] | `v, sessionId, op, prio, ts, attentionKind?, blob, startedAt?` |
//! | [`Shape::End`] (reap, retire, reconcile) | `v, sessionId, op, prio, ts, startedAt?, at?` (never a blob) |

use serde::ser::{Serialize, SerializeMap, Serializer};

use crate::base::clock::{UnixMillis, UnixSeconds};
use crate::base::json::{JsonError, to_js_json};

/// The v2 op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Start,
    Update,
    Done,
    End,
}

impl Op {
    pub const fn as_str(self) -> &'static str {
        match self {
            Op::Start => "start",
            Op::Update => "update",
            Op::Done => "done",
            Op::End => "end",
        }
    }

    pub fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "start" => Op::Start,
            "update" => Op::Update,
            "done" => Op::Done,
            "end" => Op::End,
            _ => return None,
        })
    }
}

/// Delivery priority (APNs mechanics): 0 or 1 on the wire, a bare integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prio {
    Normal,
    High,
}

impl Prio {
    pub const fn as_u8(self) -> u8 {
        match self {
            Prio::Normal => 0,
            Prio::High => 1,
        }
    }
}

/// The one clear discriminator the worker may read without the blob: a Codex `request_user_input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionKind {
    UserInput,
}

impl AttentionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            AttentionKind::UserInput => "userInput",
        }
    }
}

/// Which producer's key order (see the module table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Hook,
    Corrective,
    NeedsAttention,
    End,
}

/// One envelope. `ts` is epoch MILLISECONDS and must rise per session; `at` (End only) is SECONDS.
#[derive(Debug, Clone, Copy)]
pub struct Envelope<'a> {
    pub shape: Shape,
    pub session_id: &'a str,
    pub op: Op,
    pub prio: Prio,
    pub ts: UnixMillis,
    pub started_at: Option<UnixMillis>,
    pub attention_kind: Option<AttentionKind>,
    /// The sealed blob (standard padded base64). Never written for [`Shape::End`].
    pub blob: Option<&'a str>,
    /// Only the helper's end frames carry it.
    pub at: Option<UnixSeconds>,
}

impl Envelope<'_> {
    /// The exact JSON text to send or store.
    ///
    /// # Errors
    ///
    /// Only if serialisation fails (strings and integers always serialise).
    pub fn to_json(&self) -> Result<String, JsonError> {
        to_js_json(self)
    }
}

impl Serialize for Envelope<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        fn started_at<M: SerializeMap>(map: &mut M, e: &Envelope<'_>) -> Result<(), M::Error> {
            e.started_at
                .map_or(Ok(()), |s| map.serialize_entry("startedAt", &s.0))
        }
        fn attention<M: SerializeMap>(map: &mut M, e: &Envelope<'_>) -> Result<(), M::Error> {
            e.attention_kind
                .map_or(Ok(()), |k| map.serialize_entry("attentionKind", k.as_str()))
        }
        fn blob<M: SerializeMap>(map: &mut M, e: &Envelope<'_>) -> Result<(), M::Error> {
            e.blob.map_or(Ok(()), |b| map.serialize_entry("blob", b))
        }
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("v", &2u8)?;
        map.serialize_entry("sessionId", self.session_id)?;
        map.serialize_entry("op", self.op.as_str())?;
        map.serialize_entry("prio", &self.prio.as_u8())?;
        map.serialize_entry("ts", &self.ts.0)?;
        match self.shape {
            Shape::Hook => {
                started_at(&mut map, self)?;
                attention(&mut map, self)?;
                blob(&mut map, self)?;
            }
            Shape::Corrective => {
                blob(&mut map, self)?;
                started_at(&mut map, self)?;
                attention(&mut map, self)?;
            }
            Shape::NeedsAttention => {
                attention(&mut map, self)?;
                blob(&mut map, self)?;
                started_at(&mut map, self)?;
            }
            Shape::End => {
                started_at(&mut map, self)?;
                if let Some(at) = self.at {
                    map.serialize_entry("at", &at.0)?;
                }
            }
        }
        map.end()
    }
}

/// The `ts` the next envelope of a session must carry (`nextEnvelopeTs`): `max(now, floor(lastEnvTs)+1)`,
/// so a session's stamps rise even when two hooks fire in the same millisecond or the clock steps back.
pub fn next_envelope_ts(last_env_ts: Option<f64>, now: UnixMillis) -> UnixMillis {
    match last_env_ts.filter(|t| t.is_finite()) {
        Some(last) => UnixMillis(now.0.max(floor_to_i64(last).saturating_add(1))),
        None => now,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a finite epoch-ms stamp, floored, is far inside i64 (saturating cast otherwise)"
)]
fn floor_to_i64(x: f64) -> i64 {
    x.floor() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(shape: Shape) -> Envelope<'static> {
        Envelope {
            shape,
            session_id: "s1",
            op: Op::Update,
            prio: Prio::High,
            ts: UnixMillis(10),
            started_at: Some(UnixMillis(5)),
            attention_kind: Some(AttentionKind::UserInput),
            blob: Some("B=="),
            at: Some(UnixSeconds(1)),
        }
    }

    #[test]
    fn every_shape_keeps_its_frozen_order() {
        let head = r#"{"v":2,"sessionId":"s1","op":"update","prio":1,"ts":10,"#;
        assert_eq!(
            env(Shape::Hook).to_json().unwrap(),
            format!(r#"{head}"startedAt":5,"attentionKind":"userInput","blob":"B=="}}"#)
        );
        assert_eq!(
            env(Shape::Corrective).to_json().unwrap(),
            format!(r#"{head}"blob":"B==","startedAt":5,"attentionKind":"userInput"}}"#)
        );
        assert_eq!(
            env(Shape::NeedsAttention).to_json().unwrap(),
            format!(r#"{head}"attentionKind":"userInput","blob":"B==","startedAt":5}}"#)
        );
        assert_eq!(
            env(Shape::End).to_json().unwrap(),
            format!(r#"{head}"startedAt":5,"at":1}}"#)
        );
        let bare = Envelope {
            started_at: None,
            attention_kind: None,
            blob: None,
            at: None,
            op: Op::End,
            prio: Prio::Normal,
            ..env(Shape::End)
        };
        assert_eq!(
            bare.to_json().unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"end","prio":0,"ts":10}"#
        );
    }

    #[test]
    fn envelope_ts_rises() {
        assert_eq!(next_envelope_ts(None, UnixMillis(100)), UnixMillis(100));
        assert_eq!(
            next_envelope_ts(Some(100.0), UnixMillis(100)),
            UnixMillis(101)
        );
        assert_eq!(
            next_envelope_ts(Some(99.9), UnixMillis(100)),
            UnixMillis(100)
        );
        assert_eq!(
            next_envelope_ts(Some(500.0), UnixMillis(100)),
            UnixMillis(501)
        );
        for op in [Op::Start, Op::Update, Op::Done, Op::End] {
            assert_eq!(Op::parse(op.as_str()), Some(op));
        }
    }
}
