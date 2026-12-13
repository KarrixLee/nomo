//! The merge planner: for one look at the outbox, which frames to start, which to delete unsent and how
//! many stay waiting (`core/courier.ts` `planOutbox`, `isImportant`). Pure: files and the in-flight set
//! in, lists out.
//!
//! SENDING RULES (per session):
//!   1. oldest first, by the envelope's `ts` (never by file name: names use the raw clock);
//!   2. MERGE — a waiting prio-0 `update` is deleted unsent when a newer frame of the same session is
//!      waiting or on its way (each frame carries the whole session state, so the newest says it all);
//!   3. one at a time — at most one frame per session on its way;
//!   4. the one exception: an IMPORTANT frame (prio 1, start, done, end) does not wait behind a prio-0
//!      update already on its way. Safe: it is newer, and the relay drops the older one if it lands late —
//!      except after a blob-less end (the relay's hard delete), which therefore always waits;
//!   5. nothing ever overtakes an important frame on its way (the relay could drop it as older, and the
//!      buzz or the finish would be lost).
//!
//! Across sessions every session has its own line; sessions whose next frame is important start first.
//!
//! RESOLVE FRAMES (a card to retire, `outbox/resolve.rs`) belong to no session's line: each starts at once,
//! ahead of every session frame. Two of one request (or one whose request is already on its way) are one
//! resolve: the oldest goes, the rest are merged away. One older than [`OUTBOX_RESOLVE_EXPIRE_MS`] goes unsent.
//! One this courier will not send (unpaired, another pairing) is not deleted while its hook may still take it
//! back ([`OUTBOX_RESOLVE_TAKE_BACK_MS`]): to the hook a missing frame means the courier sent it.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;

use super::frame::{OutboxFrame, ResolveFrame};
use crate::base::json::from_json_text;
use crate::wire::envelope::{Op, Prio};

/// A frame of an unknown format (a newer helper's, a foreign writer's) is left alone this long.
pub const OUTBOX_UNKNOWN_MAX_MS: i64 = 86_400_000;
/// A plain frame older than this is deleted unsent (its session's debt net takes over).
pub const OUTBOX_EXPIRE_MS: i64 = 600_000;
/// A held `end` is retried for at most an hour after the hook wrote it.
pub const OUTBOX_HELD_END_MAX_MS: i64 = 3_600_000;
/// A resolve frame older than this is deleted unsent: the worker's own poll-liveness expiry (30 s) has
/// retired the card by then, and a hook that lived resolved it directly long before.
pub const OUTBOX_RESOLVE_EXPIRE_MS: i64 = 30_000;
/// A resolve frame that will not be sent stays this long for its hook to take back: past the longest grace a
/// hook waits (`Seams::MAX_RESOLVE_GRACE_MS`, 5 s).
pub const OUTBOX_RESOLVE_TAKE_BACK_MS: i64 = 10_000;

/// A frame this build sends, with the envelope's `ts` (the order key) read once.
#[derive(Debug)]
pub struct Sendable {
    pub frame: OutboxFrame,
    pub ts: f64,
}

impl Sendable {
    /// The frame with its body's `ts`; `None` when the body has no finite `ts` (the judge already refuses
    /// that, so this only guards the type).
    pub fn new(frame: OutboxFrame) -> Option<Self> {
        #[derive(serde::Deserialize)]
        struct Ts {
            ts: f64,
        }
        let mut scratch = None;
        let ts = from_json_text::<Ts>(frame.body.get(), &mut scratch)?.ts;
        ts.is_finite().then_some(Self { frame, ts })
    }

    pub fn important(&self) -> bool {
        is_important(self.frame.op, self.frame.prio)
    }
}

/// What a file in the outbox holds.
#[derive(Debug)]
pub enum Content {
    Frame(Sendable),
    /// A card to retire.
    Resolve(ResolveFrame),
    /// It claims this build's format but is not a valid frame (`checkOutboxFrame`): never sent.
    Malformed,
    /// Another format (a newer helper may own it), or not JSON.
    Unknown,
}

/// One file in the outbox (`PlanEntry`).
#[derive(Debug)]
pub struct PlanEntry {
    pub name: String,
    /// From the NAME (`parseOutboxName`), not the frame.
    pub written_at: i64,
    pub held: bool,
    pub content: Content,
}

impl PlanEntry {
    pub fn sendable(&self) -> Option<&Sendable> {
        match &self.content {
            Content::Frame(s) => Some(s),
            Content::Resolve(_) | Content::Malformed | Content::Unknown => None,
        }
    }

    /// How long the file may wait before it is deleted unsent.
    fn max_age(&self) -> i64 {
        match self.content {
            Content::Resolve(_) => OUTBOX_RESOLVE_EXPIRE_MS,
            _ if self.held => OUTBOX_HELD_END_MAX_MS,
            _ => OUTBOX_EXPIRE_MS,
        }
    }

    pub fn resolve(&self) -> Option<&ResolveFrame> {
        match &self.content {
            Content::Resolve(r) => Some(r),
            Content::Frame(_) | Content::Malformed | Content::Unknown => None,
        }
    }
}

/// One frame on its way (`InFlight`).
#[derive(Debug, Clone, Copy)]
pub struct InFlight<'a> {
    pub name: &'a str,
    pub session_id: &'a str,
    pub ts: f64,
    pub written_at: i64,
    pub important: bool,
}

/// Why a frame was deleted unsent (the `dropped` keys of `outbox-stats`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    Unpaired,
    Pairing,
    Expired,
    Merged,
    Superseded,
    Unknown,
    Malformed,
}

impl DropReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            DropReason::Unpaired => "unpaired",
            DropReason::Pairing => "pairing",
            DropReason::Expired => "expired",
            DropReason::Merged => "merged",
            DropReason::Superseded => "superseded",
            DropReason::Unknown => "unknown",
            DropReason::Malformed => "malformed",
        }
    }
}

/// `planOutbox`'s argument.
#[derive(Debug)]
pub struct PlanInput<'a> {
    pub entries: &'a [Rc<PlanEntry>],
    pub in_flight: &'a [InFlight<'a>],
    /// The request ids of the resolves on their way.
    pub resolving: &'a [&'a str],
    /// The current pairing; `None` = unpaired.
    pub pairing_id: Option<&'a str>,
    pub now: i64,
    /// The shared back-off clock's answer for a held `end`.
    pub retry_allowed: bool,
}

/// `OutboxPlan`.
#[derive(Debug)]
pub struct OutboxPlan<'a> {
    /// Resolve frames to start, before any frame, oldest first.
    pub resolve: Vec<&'a Rc<PlanEntry>>,
    /// Frames to start, in start order.
    pub send: Vec<&'a Rc<PlanEntry>>,
    /// Frames to delete unsent, in decision order.
    pub drop: Vec<(&'a Rc<PlanEntry>, DropReason)>,
    /// Per session: plain (not held) frames still waiting after this plan; the ones it starts are not
    /// counted (they are on their way, which the courier tracks itself).
    pub waiting: HashMap<String, usize>,
}

/// prio 1, start, done and end are never skipped and never overtaken.
pub fn is_important(op: Op, prio: Prio) -> bool {
    op != Op::Update || prio == Prio::High
}

/// A frame's place in its session's total order: `ts`, then write time, then name.
#[derive(Debug, Clone, Copy)]
struct Key<'a> {
    ts: f64,
    written_at: i64,
    name: &'a str,
}

fn compare(a: Key<'_>, b: Key<'_>) -> Ordering {
    // Both `ts` are finite (the judge refuses anything else), so `partial_cmp` is total here; `-0` and `0`
    // compare equal, as `a.ts - b.ts` does.
    a.ts.partial_cmp(&b.ts)
        .unwrap_or(Ordering::Equal)
        .then(a.written_at.cmp(&b.written_at))
        .then_with(|| a.name.cmp(b.name))
}

/// One session's frame, with what the planner needs from it.
struct Queued<'a> {
    entry: &'a Rc<PlanEntry>,
    frame: &'a Sendable,
}

impl<'a> Queued<'a> {
    fn key(&self) -> Key<'a> {
        Key {
            ts: self.frame.ts,
            written_at: self.entry.written_at,
            name: &self.entry.name,
        }
    }
}

/// May a session's next frame start now, given what of that session is already on its way?
fn may_start(next: &Queued<'_>, flying: &[InFlight<'_>], retry_allowed: bool) -> bool {
    if next.entry.held && !retry_allowed {
        return false; // a held end waits for the shared back-off clock
    }
    if flying.is_empty() {
        return true;
    }
    // Rule 3 says wait; rule 4 lets an important frame past a plain one. Never past an important one
    // (rule 5), and never a blob-less end: that is the relay's hard delete, and a plain frame landing
    // after it would find no row, look fresh, and recreate it.
    let hard_end = next.frame.frame.op == Op::End && next.frame.frame.blob.is_none();
    next.frame.important() && !hard_end && !flying.iter().any(|f| f.important)
}

/// The resolves to start, oldest first: one per request, so a request already on its way, or seen just
/// before, is merged away.
fn plan_resolves<'a>(
    mut resolves: Vec<(&'a Rc<PlanEntry>, &'a ResolveFrame)>,
    resolving: &[&'a str],
    drop: &mut Vec<(&'a Rc<PlanEntry>, DropReason)>,
) -> Vec<&'a Rc<PlanEntry>> {
    resolves.sort_by(|(a, _), (b, _)| {
        a.written_at
            .cmp(&b.written_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut ids: Vec<&str> = resolving.to_vec();
    let mut start = Vec::new();
    for (entry, r) in resolves {
        if ids.contains(&r.request_id.as_str()) {
            drop.push((entry, DropReason::Merged));
        } else {
            ids.push(&r.request_id);
            start.push(entry);
        }
    }
    start
}

/// A file of this build's format, before the sending rules.
enum Triage {
    Plan,
    /// Not sent and not deleted: a resolve frame its hook may still take back.
    Leave,
    Drop(DropReason),
}

/// The pairing and expiry rules for one file (`frame_pairing`: the pairing it was written under).
fn triage(entry: &PlanEntry, frame_pairing: &str, pairing: Option<&str>, age: i64) -> Triage {
    let unsendable = match pairing {
        None => Some(DropReason::Unpaired),
        Some(pairing_id) if frame_pairing != pairing_id => Some(DropReason::Pairing),
        Some(_) => None,
    };
    match unsendable {
        Some(_) if entry.resolve().is_some() && age <= OUTBOX_RESOLVE_TAKE_BACK_MS => Triage::Leave,
        Some(reason) => Triage::Drop(reason),
        None if age > entry.max_age() => Triage::Drop(DropReason::Expired),
        None => Triage::Plan,
    }
}

/// `planOutbox`: decide, for one look at the folder, which frames to start and which to delete unsent.
pub fn plan_outbox<'a>(input: &PlanInput<'a>) -> OutboxPlan<'a> {
    let now = input.now;
    let mut drop = Vec::new();
    // Insertion-ordered like the JavaScript `Map`: session order breaks start-order ties below.
    let mut by_session: IndexMap<&'a str, Vec<Queued<'a>>> = IndexMap::new();
    let mut resolves: Vec<(&'a Rc<PlanEntry>, &'a ResolveFrame)> = Vec::new();
    for entry in input.entries {
        let age = now - entry.written_at;
        let frame_pairing = match &entry.content {
            Content::Frame(frame) => frame.frame.pairing_id.as_str(),
            Content::Resolve(r) => r.pairing_id.as_str(),
            // Malformed: ours but wrong — never sent, gone now. Unknown format: a newer helper may own
            // it; only an old one goes.
            Content::Malformed => {
                drop.push((entry, DropReason::Malformed));
                continue;
            }
            Content::Unknown => {
                if age > OUTBOX_UNKNOWN_MAX_MS {
                    drop.push((entry, DropReason::Unknown));
                }
                continue;
            }
        };
        match triage(entry, frame_pairing, input.pairing_id, age) {
            Triage::Plan => {}
            Triage::Leave => continue,
            Triage::Drop(reason) => {
                drop.push((entry, reason));
                continue;
            }
        }
        match &entry.content {
            Content::Frame(frame) => by_session
                .entry(frame.frame.session_id.as_str())
                .or_default()
                .push(Queued { entry, frame }),
            Content::Resolve(r) => resolves.push((entry, r)),
            Content::Malformed | Content::Unknown => {}
        }
    }
    let resolve = plan_resolves(resolves, input.resolving, &mut drop);
    let mut flight_by_session: HashMap<&str, Vec<InFlight<'a>>> = HashMap::new();
    for f in input.in_flight {
        flight_by_session.entry(f.session_id).or_default().push(*f);
    }

    let mut send = Vec::new();
    let mut waiting = HashMap::new();
    for (session_id, mut list) in by_session {
        list.sort_by(|a, b| compare(a.key(), b.key()));
        let flying = flight_by_session
            .get(session_id)
            .map_or(&[][..], Vec::as_slice);
        let keys: Vec<Key<'_>> = list
            .iter()
            .map(Queued::key)
            .chain(flying.iter().map(|f| Key {
                ts: f.ts,
                written_at: f.written_at,
                name: f.name,
            }))
            .collect();
        let newer_exists = |k: Key<'_>| keys.iter().any(|o| compare(*o, k) == Ordering::Greater);
        let mut kept = Vec::new();
        for q in list {
            // A held end whose session has spoken again (a resume reused the id) is moot: the relay would
            // drop it as older anyway, and retrying it must not hold the new frames back.
            if q.entry.held && newer_exists(q.key()) {
                drop.push((q.entry, DropReason::Superseded));
                continue;
            }
            // Rule 2: merge a plain "still working" frame into any newer one.
            if !q.frame.important() && newer_exists(q.key()) {
                drop.push((q.entry, DropReason::Merged));
                continue;
            }
            kept.push(q);
        }
        let mut left = kept.iter().filter(|q| !q.entry.held).count();
        if let Some(next) = kept.into_iter().next()
            && may_start(&next, flying, input.retry_allowed)
        {
            if !next.entry.held {
                left -= 1;
            }
            send.push(next);
        }
        if left > 0 {
            waiting.insert(session_id.to_owned(), left);
        }
    }
    // Sessions whose next frame is important go first; then oldest first.
    send.sort_by(|a, b| {
        b.frame
            .important()
            .cmp(&a.frame.important())
            .then(a.entry.written_at.cmp(&b.entry.written_at))
    });
    OutboxPlan {
        resolve,
        send: send.into_iter().map(|q| q.entry).collect(),
        drop,
        waiting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};
    use crate::outbox::frame::{FrameCheck, check_outbox_frame, parse_outbox_name};

    fn entry(v: &serde_json::Value) -> Rc<PlanEntry> {
        let content = match &v["frame"] {
            serde_json::Value::Null if v["malformed"] == true => Content::Malformed,
            serde_json::Value::Null => Content::Unknown,
            frame => match check_outbox_frame(&frame.to_string()) {
                FrameCheck::Send(f) => Content::Frame(Sendable::new(f).unwrap()),
                other => panic!("vector frame not sendable: {other:?}"),
            },
        };
        Rc::new(PlanEntry {
            name: str_at(v, "/name").to_owned(),
            written_at: v["writtenAt"].as_i64().unwrap(),
            held: v["held"].as_bool().unwrap(),
            content,
        })
    }

    fn names(v: &serde_json::Value) -> Vec<&str> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect()
    }

    /// Every `planOutbox` row of the golden ledger, projected to names as the vector file does.
    #[test]
    fn courier_plan_vectors() {
        let mut checked = 0;
        for row in rows("ledger-courier-plan.json") {
            let name = str_at(&row, "/name");
            let input = &row["input"];
            let entries: Vec<Rc<PlanEntry>> = input["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(entry)
                .collect();
            let in_flight: Vec<InFlight<'_>> = input["inFlight"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| InFlight {
                    name: str_at(f, "/name"),
                    session_id: str_at(f, "/sessionId"),
                    ts: f["ts"].as_f64().unwrap(),
                    written_at: f["writtenAt"].as_i64().unwrap(),
                    important: f["important"].as_bool().unwrap(),
                })
                .collect();
            let plan = plan_outbox(&PlanInput {
                entries: &entries,
                in_flight: &in_flight,
                resolving: &[],
                pairing_id: input["pairingId"].as_str(),
                now: input["now"].as_i64().unwrap(),
                retry_allowed: input["retryAllowed"].as_bool().unwrap(),
            });
            let expected = &row["expected"];
            let send: Vec<&str> = plan.send.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(send, names(&expected["send"]), "{name}: send");
            let drop: Vec<(&str, &str)> = plan
                .drop
                .iter()
                .map(|(e, r)| (e.name.as_str(), r.as_str()))
                .collect();
            let want_drop: Vec<(&str, &str)> = expected["drop"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| (v[0].as_str().unwrap(), v[1].as_str().unwrap()))
                .collect();
            assert_eq!(drop, want_drop, "{name}: drop");
            let want_waiting: HashMap<String, usize> = expected["waiting"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), usize::try_from(v.as_u64().unwrap()).unwrap()))
                .collect();
            assert_eq!(plan.waiting, want_waiting, "{name}: waiting");
            checked += 1;
        }
        assert_eq!(checked, 26);
    }

    /// Resolve frames: each starts at once, before the session frames and outside every session's line;
    /// one request is one resolve (the oldest frame), and the pairing and expiry rules hold as for frames.
    #[test]
    fn resolves_start_at_once_and_one_request_is_one_resolve() {
        const PAIRING: &str = "0123456789abcdef0123456789abcdef";
        let now = 1_700_000_100_000_i64;
        let resolve = |name: &str, request: &str, pairing: &str, written_at: i64| {
            Rc::new(PlanEntry {
                name: name.to_owned(),
                written_at,
                held: false,
                content: Content::Resolve(ResolveFrame {
                    request_id: request.to_owned(),
                    pairing_id: pairing.to_owned(),
                    version: crate::base::version::PluginVersion::parse("2.5.8").unwrap(),
                }),
            })
        };
        let frame = format!(
            r#"{{"v":1,"sessionId":"s1","op":"update","prio":0,"pairingId":"{PAIRING}","agent":"claude","event":"PostToolUse","version":"2.5.8","writtenAt":{now},"body":{{"v":2,"sessionId":"s1","op":"update","prio":0,"ts":{now},"blob":"QUJD"}}}}"#
        );
        let FrameCheck::Send(frame) = check_outbox_frame(&frame) else {
            panic!("not sendable");
        };
        let entries = vec![
            resolve("a2", "A", PAIRING, now - 10),
            Rc::new(PlanEntry {
                name: "f".to_owned(),
                written_at: now,
                held: false,
                content: Content::Frame(Sendable::new(frame).unwrap()),
            }),
            resolve("a1", "A", PAIRING, now - 20),
            resolve("b", "B", PAIRING, now - 5),
            resolve("c", "C", "ffffffffffffffffffffffffffffffff", now),
            resolve(
                "c-old",
                "C",
                "ffffffffffffffffffffffffffffffff",
                now - OUTBOX_RESOLVE_TAKE_BACK_MS - 1,
            ),
            resolve("d", "D", PAIRING, now - OUTBOX_RESOLVE_EXPIRE_MS - 1),
            resolve("e", "E", PAIRING, now - 1),
        ];
        let plan = |pairing_id: Option<&str>| {
            let plan = plan_outbox(&PlanInput {
                entries: &entries,
                in_flight: &[],
                resolving: &["B"],
                pairing_id,
                now,
                retry_allowed: true,
            });
            let names = |list: &[&Rc<PlanEntry>]| -> Vec<String> {
                list.iter().map(|e| e.name.clone()).collect()
            };
            let drop: Vec<(String, &str)> = plan
                .drop
                .iter()
                .map(|(e, r)| (e.name.clone(), r.as_str()))
                .collect();
            (names(&plan.resolve), names(&plan.send), drop, plan.waiting)
        };
        let (resolve, send, drop, waiting) = plan(Some(PAIRING));
        assert_eq!(resolve, ["a1", "e"]);
        assert_eq!(send, ["f"]);
        assert_eq!(
            drop,
            [
                ("c-old".to_owned(), "pairing"),
                ("d".to_owned(), "expired"),
                ("a2".to_owned(), "merged"),
                ("b".to_owned(), "merged"),
            ]
        );
        assert!(waiting.is_empty(), "a resolve is no session's: {waiting:?}");
        // Unpaired: every frame goes, but a resolve frame its hook may still take back stays.
        let (resolve, send, drop, _) = plan(None);
        assert!(resolve.is_empty() && send.is_empty());
        let mut dropped: Vec<&str> = drop
            .iter()
            .map(|(n, r)| {
                assert_eq!(*r, "unpaired");
                n.as_str()
            })
            .collect();
        dropped.sort_unstable();
        assert_eq!(dropped, ["c-old", "d", "f"]);
    }

    /// The `parseOutboxFrame` / `parseOutboxName` rows of `ledger-outbox.json`: the two readers the
    /// courier builds its plan entries from.
    #[test]
    fn outbox_reader_vectors() {
        let mut checked = 0;
        for row in rows("ledger-outbox.json") {
            let name = str_at(&row, "/name");
            if name.starts_with("parseOutboxFrame") {
                let sent = matches!(
                    check_outbox_frame(str_at(&row, "/input/raw")),
                    FrameCheck::Send(_)
                );
                assert_eq!(sent, !row["expected"].is_null(), "{name}");
                checked += 1;
            } else if name.starts_with("parseOutboxName") {
                let expected = &row["expected"];
                match parse_outbox_name(str_at(&row, "/input/name")) {
                    None => assert!(expected.is_null(), "{name}: {expected}"),
                    Some(p) => {
                        assert_eq!(Some(p.written_at), expected["writtenAt"].as_i64(), "{name}");
                        assert_eq!(Some(p.held), expected["held"].as_bool(), "{name}");
                    }
                }
                checked += 1;
            }
        }
        assert_eq!(checked, 14);
    }
}
