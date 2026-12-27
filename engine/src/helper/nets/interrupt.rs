//! The interrupt-recovery net: a turn aborted with no hook gets one corrective done (`cc-watchdog.ts`
//! `correctInterrupt`, `shouldInterruptCheck`, `doneSettledRecord`, the Devin rejection path;
//! `:2137-2360`).
//!
//! An Esc-interrupt or a denied permission fires NO hook (on either agent), so the phone sticks on "needs
//! you"/"working" with no corrective event ever `POSTed`. This net tails the session transcript and asks the
//! agent's classifier (`agents/tails.rs`) whether its last turn was aborted; if so it POSTs a corrective
//! op:done (the worker's done-is-terminal semantics finish the session and drop repeats). Devin keeps no
//! transcript: its sessions.db says whether the turn ended on a rejected tool (`agents/devin/reject.rs`).
//!
//! A Codex request that FAILS (a usage limit, a dead sign-in) fires no hook either: the same tail says so, and
//! the same corrective done then says why the turn stopped.

use std::borrow::Cow;
use std::path::Path;

use serde::Serialize;

use crate::activity::sqlite::{devin_rejected_at, devin_sessions_db};
use crate::agents::devin::reject;
use crate::agents::tails::{codex_turn_failure, detect_interrupt};
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::paths::process_env;
use crate::session::SessionId;
use crate::session::record::{Failure, FieldValue, Outcome, Record};
use crate::wire::envelope::Op;

use super::Fix;
use super::hold_prune::decision_hold_is_live;
use super::idle_reap::{now_seconds, unmoved, write_at};
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;

/// How much of the transcript tail to read (`INTERRUPT_TAIL_BYTES`). The interrupt marker rides the last
/// turn line, so the final few KB always suffice; a byte-sliced first line just fails to parse and is
/// skipped. Also the pending-approval backstop's tail.
pub const INTERRUPT_TAIL_BYTES: usize = 8 * 1024;

/// Codex's tail: its last turn line carries the agent's whole last message, and the rate-limit snapshot
/// that names the reset time sits before it.
const CODEX_TAIL_BYTES: usize = 64 * 1024;

/// A `working` session refreshes its ts via hooks every ≤15 s; silence past this means either a long tool
/// run or an interrupt — the transcript check disambiguates (`WORKING_STALE_MS`).
const WORKING_STALE_MS: f64 = 20_000.0;

/// Bound on the corrective-done RETRIES (`INTERRUPT_DONE_MAX_ATTEMPTS`). Once the interrupt is confirmed, a
/// delivered done settles the session; a failed done bumps record.doneAttempts and retries next sweep.
/// After this many consecutive FAILED deliveries the pairing is unreachable for this event, so the net
/// stops the every-5-s re-POST loop and pins the record done LOCALLY (the worker's own one-hour eviction
/// resolves the phone). 5 sweeps ≈ 25 s of retry covers a normal transient blip without looping forever.
const INTERRUPT_DONE_MAX_ATTEMPTS: u32 = 5;

/// `shouldInterruptCheck`: should this sweep open the transcript of a still-ALIVE session? Only when the
/// last `POSTed` status was `needsAttention` (checked every sweep — a pending question can be abandoned at
/// any moment) or `working` gone silent past [`WORKING_STALE_MS`]. done/sessionStart are quiet states the
/// net must not touch, and an empty/absent transcript path is unreadable so it's skipped.
pub fn should_interrupt_check(record: &Record, now: UnixMillis) -> bool {
    if record.transcript().is_none_or(str::is_empty) {
        return false;
    }
    match record.last_event() {
        Some("needsAttention") => true,
        Some("working") => record.number_field("ts").is_some_and(|ts| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "epoch milliseconds are far inside f64's exact integer range"
            )]
            let now = now.0 as f64;
            now - ts > WORKING_STALE_MS
        }),
        _ => false,
    }
}

/// `doneSettledRecord`: the record the net pins when its done is settled (delivered, or capped locally).
///
/// `prio: 0` IS THE FIX FOR A SECOND, LATENT DEFECT. This pin is reached from a `needsAttention` record —
/// op:"update"/prio:1 — and the old spread `{ ...record, op: "done" }` carried that prio:1 onto a TERMINAL
/// record, which is self-contradictory: the done envelope hard-codes prio:0, so the frame the worker was
/// handed and the record left on disk disagreed about the same event. Two readers of `record.prio` then
/// read the stale attention marker off a finished row: the LAN frame builder shipped a contradictory
/// op:"done"/prio:1 frame and re-attached the finished episode's question discriminator to it. Stamping
/// prio:0 makes the record say what the wire says. It cannot resurrect anything: nothing keys "show the
/// card" on prio:0, and every guard that keys on prio:1 already short-circuits on the terminal `done`.
///
/// `ts` IS RE-STAMPED to `settled_at` (NOM-265, the born-expired trap): the retire clock keys on `ts`, and a
/// prompt parked past `RETIRE_AFTER_MS` (needsAttention never retires) kept its old stamp through this pin,
/// so the done was born past the horizon and the next sweep retired it (the worker deleted the row) seconds
/// after the phone first saw it finish. The done's blob `at` is the observed now too, so the display clock
/// and the retention clock agree.
fn done_settled(record: &Record, settled_at: UnixMillis) -> Record {
    let mut pinned = record.clone();
    if record.op() != Some(Op::Done) {
        // What the record says of a failed turn belongs to an earlier done, not to this one.
        pinned.set_outcome(None);
    }
    pinned.patch(&[
        ("ts", FieldValue::Int(settled_at.0)),
        ("lastEvent", FieldValue::Text("done")),
        ("sentDone", FieldValue::Bool(true)),
        ("op", FieldValue::Text("done")),
        ("prio", FieldValue::Int(0)),
        ("doneAttempts", FieldValue::Absent),
    ]);
    pinned
}

/// `{event:"interrupt", sessionId, outcome, attempts?, delivered, held}`: one line per decision. This net
/// emitted NOTHING for its whole life, which is why attributing the 2026-08-09 P0 to it needed inference
/// from the record's shape rather than a log line.
#[derive(Debug, Serialize)]
struct InterruptTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempts: Option<u32>,
    delivered: bool,
    held: bool,
}

impl<'a> InterruptTrace<'a> {
    fn new(id: &'a SessionId, outcome: &'static str, attempts: Option<u32>, held: bool) -> Self {
        Self {
            event: "interrupt",
            session_id: id.as_str(),
            outcome,
            attempts,
            delivered: outcome == "delivered",
            held,
        }
    }
}

/// How a turn ended without a hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// Esc or a denied permission.
    Aborted,
    /// The request failed (Codex only).
    Failed(Failure),
}

/// Is the session's last turn CONFIRMED over, and how? Devin: a rejection at its own prompt is the sessions.db
/// chain head; everyone else: the gate, then the transcript tail. An unreadable transcript (missing, or a
/// cold Codex rollout compressed to `.jsonl.zst`, whose plain path is deleted) is "no": the session is
/// left for its dead-pid reap / staleness eviction.
fn confirmed_ending(
    id: &SessionId,
    record: &Record,
    agent: &str,
    now: UnixMillis,
) -> Option<Ending> {
    if agent == "devin" {
        let db = devin_sessions_db(&process_env);
        return reject::turn_rejected(
            record,
            now,
            || devin_rejected_at(id.as_str(), &db),
            || reject::db_mtime_ms(&db),
        )
        .then_some(Ending::Aborted);
    }
    if !should_interrupt_check(record, now) {
        return None;
    }
    let bytes = if agent == "codex" {
        CODEX_TAIL_BYTES
    } else {
        INTERRUPT_TAIL_BYTES
    };
    let tail = fsx::read_suffix(Path::new(record.transcript()?), bytes).ok()?;
    if detect_interrupt(agent, &tail) {
        return Some(Ending::Aborted);
    }
    (agent == "codex")
        .then(|| codex_turn_failure(&tail, record.turn_id().filter(|t| !t.is_empty())))
        .flatten()
        .map(Ending::Failed)
}

/// The record the corrective done is built and pinned from: for a failed turn, already saying so, so this
/// done, every later rebuild of it and the LAN row all give the same reason.
fn ended_record(record: &Record, ending: Ending) -> Cow<'_, Record> {
    match ending {
        Ending::Aborted => Cow::Borrowed(record),
        Ending::Failed(failure) => {
            let mut ended = record.clone();
            ended.patch(&[("op", FieldValue::Text("done"))]);
            ended.set_outcome(Some(Outcome::Failed(failure)));
            Cow::Owned(ended)
        }
    }
}

/// `correctInterrupt`: once the interrupt is confirmed the session is DECIDED done — the only remaining
/// question is delivery. It POSTs a corrective op:done and settles the record so the net can neither
/// re-fire forever nor let the heartbeat re-raise the stale needsAttention blob:
///  - delivered → pin lastEvent:"done" + sentDone (and CLEAR doneAttempts) so the gate skips it, the
///    heartbeat gates off (op:"done"), and the next hook re-arms from a done.
///  - failed    → BOUNDED retry: bump record.doneAttempts and keep the record for next sweep. While
///    doneAttempts > 0 the heartbeat holds off, so this net owns the session's fate instead of fighting a
///    heartbeat that re-sends needsAttention. Past [`INTERRUPT_DONE_MAX_ATTEMPTS`] consecutive failures it
///    stops `POSTing` and pins the record done LOCALLY — ending the every-sweep flap.
///
/// THE STALE-SNAPSHOT GUARD (NOM-383): `record` is what the sweep read at its top, and the POST below can
/// take a few seconds (a re-introduction is done, start, done at 2 s each). The user's next prompt can
/// land in that window, so every write re-reads first and writes nothing over a record that moved (or is
/// gone): the hook's record is the truth. The return value does not change: this sweep's snapshot is stale
/// either way, so the net still owns the session and the later nets (heartbeat included) stand down until
/// the next sweep reads the fresh record.
///
/// Returns `Corrected` (a done landed), `Pending` (confirmed, not delivered: retrying or capped — the
/// caller still skips the heartbeat), `Uncorrected` (gate closed, no interrupt, unreadable, or held) or
/// `Revoked`.
pub async fn correct(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
) -> Fix {
    let agent = envelope::record_agent(record);
    let Some(ending) = confirmed_ending(id, record, agent, now) else {
        return Fix::Uncorrected;
    };
    // THE LIVE-HOLD GATE. A remote approval is open on THIS session, so the interrupt marker in the tail
    // describes an earlier abort, not the prompt the user is looking at — and a done now would overwrite
    // the only frame that carries Allow/Deny. Read here rather than at the gate above so the marker costs
    // one file read per CONFIRMED interrupt instead of one per sweep per parked session. "uncorrected",
    // not "pending": while the card is up this session is an ordinary parked row, and the waiting
    // heartbeat should keep it fresh exactly as it does any other.
    if decision_hold_is_live(&cx.env.paths.sessions_dir(), id, now) {
        cx.env.trace(&InterruptTrace::new(id, "held", None, true));
        return Fix::Uncorrected;
    }
    // `record` stays the snapshot every write is checked against.
    let ended = ended_record(record, ending);
    // The interrupt is CONFIRMED from here — the session is decided done regardless of this POST's fate.
    // Bounded against disk AND this process's memory, so a record rewrite that keeps failing (full disk /
    // read-only home) can't reset the counter to zero every sweep and re-POST a doomed done forever.
    let attempts = cx.state.effective_done_attempts(id, record);
    if attempts >= INTERRUPT_DONE_MAX_ATTEMPTS {
        // Pinned done ON DISK → the gate closes; the bound has done its job. A pin that didn't land keeps
        // the gate OPEN and the in-memory count: clearing it would restart the whole retry cycle every cap,
        // exactly the unbounded re-POST spin the memory mirror exists to stop.
        if unmoved(path, record) && write_at(path, &done_settled(&ended, cx.env.now())).is_ok() {
            cx.state.clear_done_attempts(id);
        }
        cx.env
            .trace(&InterruptTrace::new(id, "capped", Some(attempts), false));
        return Fix::Pending;
    }
    // The interrupt was just detected, so the corrective done's `at` is the OBSERVED now (epoch seconds).
    let done_now = cx.env.now();
    let Some(done) = envelope::done(
        id,
        &ended,
        agent,
        done_now,
        &cx.config.e2e_key,
        Some(now_seconds(done_now)),
        None,
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    let (outcome, _) = post::post_done(cx, id, &ended, done, post::POST_TIMEOUT).await;
    // One line per attempt, whatever happens. `held` names the gate above either way.
    cx.env.trace(&InterruptTrace::new(
        id,
        outcome.as_str(),
        Some(attempts),
        false,
    ));
    match outcome {
        PostOutcome::Revoked => Fix::Revoked,
        PostOutcome::Delivered => {
            // Moved → a hook landed during the POST and its record wins (the worker may show the done until
            // that hook's own frame lands). Rewrite failed → worst case the net re-POSTs a done next sweep,
            // which the worker drops.
            if unmoved(path, record) {
                let _ = write_at(path, &done_settled(&ended, done_now));
            }
            cx.state.clear_done_attempts(id);
            Fix::Corrected
        }
        PostOutcome::Failed => {
            // Memory first: the bound holds even if the counter write below fails (next sweep re-detects
            // the interrupt and retries from the same attempt). A moved record gets no counter: it is a new
            // episode (new `ts`), which this count no longer bounds.
            let next = attempts.saturating_add(1);
            cx.state.note_done_attempt(id, record, next);
            if unmoved(path, record) {
                let mut counted = record.clone();
                counted.patch(&[("doneAttempts", FieldValue::Int(i64::from(next)))]);
                let _ = write_at(path, &counted);
            }
            Fix::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    #[test]
    fn should_interrupt_check_vectors() {
        let mut seen = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("shouldInterruptCheck") {
                continue;
            }
            let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "vector clocks are integral epoch ms"
            )]
            let now = UnixMillis(row["input"]["now"].as_f64().unwrap() as i64);
            assert_eq!(
                Some(should_interrupt_check(&record, now)),
                row["expected"].as_bool(),
                "{name}"
            );
            seen += 1;
        }
        assert_eq!(seen, 7);
    }

    #[test]
    fn a_failed_codex_turn_is_pinned_with_its_reason() {
        let record = Record::parse(
            r#"{"agent":"codex","op":"update","prio":0,"lastEvent":"working","title":"t"}"#,
        )
        .unwrap();
        let reason = Failure::Limit { reset_at: None };
        let ended = ended_record(&record, Ending::Failed(reason));
        let pinned = done_settled(&ended, UnixMillis(42));
        assert_eq!(pinned.outcome(), Some(Outcome::Failed(reason)));
        assert_eq!(pinned.last_event(), Some("done"));
        // An Esc says nothing about a reason, also over a row that waited for Enter after a limit.
        let waiting = Record::parse(
            r#"{"op":"update","prio":1,"lastEvent":"needsAttention","outcome":"failed"}"#,
        )
        .unwrap();
        let ended = ended_record(&waiting, Ending::Aborted);
        assert_eq!(done_settled(&ended, UnixMillis(42)).outcome(), None);
    }

    #[test]
    fn the_settled_pin_drops_the_attention_prio() {
        let r = Record::parse(
            r#"{"op":"update","prio":1,"lastEvent":"needsAttention","doneAttempts":2,"title":"t"}"#,
        )
        .unwrap();
        assert_eq!(
            done_settled(&r, UnixMillis(42)).to_json().unwrap(),
            r#"{"op":"done","prio":0,"lastEvent":"done","title":"t","ts":42,"sentDone":true}"#
        );
    }
}
