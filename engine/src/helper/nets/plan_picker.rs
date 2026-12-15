//! The Codex Plan-picker nets (`correctPlanPickerVerification`, `correctResolvedPlanPicker`,
//! `settlePendingPlanPickerDone`, `shouldPlanPickerVerificationCheck`, `planPickerPendingExpired`,
//! `markerAge`, `tracePicker`; `cc-watchdog.ts:464-994`).
//!
//! Codex persists the exact final `<proposed_plan>` wrapper before `task_complete`, with an observed flush
//! gap that is not bounded tightly enough for a short-lived Stop hook. Stop/notify therefore leave a local
//! verification marker and keep the wire state working; this long-lived helper owns the eventual
//! decision. A short recent-done backstop also repairs records written by older builds or killed hooks.
//!
//! Three traps (facts part 6): every net PERSISTS before it POSTs (a replaced helper sees the new state:
//! the F12 phone/local divergence); the settle keeps TWO clocks (the blob's `at` frozen, the record's `ts`
//! restarted); and `planPickerSettled` is a convergence latch (without it the two nets flip forever).

use std::borrow::Cow;
use std::path::Path;

use serde::Serialize;

use crate::agents::codex::plan_picker::{self as picker, PickerState};
use crate::base::clock::UnixMillis;
use crate::base::paths::{codex_home, process_env};
use crate::base::procs::{self, Pid};
use crate::helper::codex_tui::correlate_codex_tui_pid;
use crate::helper::discover::read_all_records;
use crate::helper::envelope;
use crate::helper::post::{self, PostOutcome};
use crate::helper::run::Cycle;
use crate::helper::services::ThreadWaitState;
use crate::session::SessionId;
use crate::session::record::{FieldValue, Record};
use crate::wire::blob::{
    DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug,
    format_plan_picker_debug,
};

use super::Fix;

/// A marker must not defer a genuinely ambiguous completion forever (`PLAN_PICKER_VERIFY_MAX_MS`). Five
/// sweeps give rollout I/O ample time to settle; past this, anything short of the complete picker proof
/// fails closed to done.
pub const PLAN_PICKER_VERIFY_MAX_MS: f64 = 30_000.0;
/// Absolute safety bound for either durable marker (`PLAN_PICKER_PENDING_MAX_MS`). A confirmed rollout
/// signature can otherwise stay valid forever after ESC, because dismissal is absent from the JSONL. One
/// hour preserves long deliberation while guaranteeing that no pending marker is immortal.
pub const PLAN_PICKER_PENDING_MAX_MS: f64 = 3_600_000.0;
/// Self-heal window for a plain done a killed hook left behind (`PLAN_PICKER_RECENT_DONE_MS`). Full picker
/// proof + a live pid + no later progress is still required; bounded so old done rows are never
/// reconsidered indefinitely.
pub const PLAN_PICKER_RECENT_DONE_MS: f64 = 1_800_000.0;

#[expect(
    clippy::cast_precision_loss,
    reason = "epoch milliseconds are far inside f64's exact integer range"
)]
fn ms(now: UnixMillis) -> f64 {
    now.0 as f64
}

/// `shouldPlanPickerVerificationCheck`: marked completions, and the narrowly bounded old-build done
/// backstop. Pure.
pub fn should_verification_check(record: &Record, now: UnixMillis) -> bool {
    if record.agent_literal() != Some("codex") || record.provisional() {
        return false;
    }
    if record.transcript().is_none_or(str::is_empty) {
        return false;
    }
    if record.plan_picker_verification_pending() {
        return true;
    }
    // CONVERGENCE LATCH. `planPickerSettled` is written by exactly one place — the settle below — and so
    // means "this helper has already adjudicated this picker episode as terminal", with the whole picture
    // (TTL fired, or a correlated TUI proven dead). The backstop below re-opens a done from rollout
    // evidence ALONE, and the rollout signature is durable forever: Codex never writes picker dismissal to
    // JSONL. Without this gate the two correctives are exact inverses and neither ever wins — measured
    // 2026-08-02 as 738 posted corrections over 48 min (~7.3 s per flip), every one a prio-1 ⇄ done Live
    // Activity push against the ~40/6 min ActivityKit budget. Only genuine NEW evidence releases it: the
    // resolved net clears it when the rollout shows real progress, and every hook write rebuilds the record
    // without it, so a later turn opening a real picker is unaffected.
    if record.plan_picker_settled() {
        return false;
    }
    if record.text_field("op") != Some("done")
        || record.last_event() != Some("done")
        || !record.sent_done()
    {
        return false;
    }
    record.number_field("ts").is_some_and(|ts| {
        let age = ms(now) - ts;
        (0.0..=PLAN_PICKER_RECENT_DONE_MS).contains(&age)
    })
}

/// `planPickerPendingExpired`: the hard marker TTL, anchored on `planPickerPendingSince`, falling back to
/// `ts` for v1.4.7 records.
pub fn pending_expired(record: &Record, now: UnixMillis) -> bool {
    if !record.plan_picker_verification_pending() && !record.pending_plan_picker() {
        return false;
    }
    record
        .number_field("planPickerPendingSince")
        .or_else(|| record.number_field("ts"))
        .is_some_and(|since| ms(now) - since >= PLAN_PICKER_PENDING_MAX_MS)
}

/// `markerAge`: whole minutes since the marker (or `ts`), as `<n>m`; `-` when neither is known.
fn marker_age(record: &Record, now: UnixMillis) -> String {
    record
        .number_field("planPickerPendingSince")
        .or_else(|| record.number_field("ts"))
        .map_or_else(
            || "-".to_owned(),
            |since| format!("{}m", ((ms(now) - since) / 60_000.0).floor().max(0.0)),
        )
}

use super::snapshot::{read_record_at as read_record, record_moved_since as moved_since};

/// `a[key] === b[key]` for the record's plain values.
fn same(a: &Record, b: &Record, key: &str) -> bool {
    super::snapshot::js_strict_eq(a.field(key), b.field(key))
}

/// The 0600 atomic rewrite every net uses. `false` on failure: TypeScript's write throws into the net's
/// catch-all, which answers "uncorrected" and posts nothing.
fn write_record(path: &Path, record: &Record) -> bool {
    super::snapshot::write_record_at(path, record).is_ok()
}

/// `pidAlive(n)` on a record's JavaScript number.
fn number_alive(pid: Option<f64>) -> bool {
    pid.and_then(Pid::from_f64).is_some_and(procs::alive)
}

/// `Math.floor(n / 1000)`: epoch milliseconds to the blob's `at` seconds.
fn seconds(n: f64) -> f64 {
    (n / 1000.0).floor()
}

fn wait_state_word(state: ThreadWaitState) -> &'static str {
    match state {
        ThreadWaitState::WaitingOnUserInput => "waitingOnUserInput",
        ThreadWaitState::NotWaitingOnUserInput => "notWaitingOnUserInput",
        ThreadWaitState::Unavailable => "unavailable",
    }
}

/// One Plan-picker decision; unset parts take the fixed-shape defaults.
#[derive(Debug, Default)]
struct Decision<'a> {
    classifier: &'a str,
    marker: &'static str,
    daemon_query: Option<ThreadWaitState>,
    daemon_ignored: bool,
    ttl_fired: bool,
    settle: Option<&'static str>,
    correction_posted: bool,
    done_by: Option<&'static str>,
}

/// `tracePlanPickerDecision`'s fixed-shape line: explicit false/none values keep grep/jq queries stable
/// and make every line answer classifier, marker, daemon, TTL, settlement, correction and done owner.
#[derive(Debug, Serialize)]
struct PickerTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    source: &'static str,
    classifier: &'a str,
    marker: &'static str,
    #[serde(rename = "daemonQuery")]
    daemon_query: &'static str,
    #[serde(rename = "daemonIgnored")]
    daemon_ignored: bool,
    #[serde(rename = "ttlFired")]
    ttl_fired: bool,
    settle: &'static str,
    #[serde(rename = "correctionPosted")]
    correction_posted: bool,
    #[serde(rename = "doneBy")]
    done_by: Option<&'static str>,
}

/// A decision with only its classifier and marker.
fn note(cx: &Cycle<'_>, id: &SessionId, classifier: &str, marker: &'static str) {
    trace(
        cx,
        id,
        &Decision {
            classifier,
            marker,
            ..Decision::default()
        },
    );
}

fn trace(cx: &Cycle<'_>, id: &SessionId, d: &Decision<'_>) {
    cx.env.trace(&PickerTrace {
        event: "plan-picker",
        session_id: id.as_str(),
        source: "watchdog",
        classifier: d.classifier,
        marker: d.marker,
        daemon_query: d.daemon_query.map_or("not-queried", wait_state_word),
        daemon_ignored: d.daemon_ignored,
        ttl_fired: d.ttl_fired,
        settle: d.settle.unwrap_or("none"),
        correction_posted: d.correction_posted,
        done_by: d.done_by,
    });
}

/// The `dbg` breadcrumb of a helper decision.
fn dbg_line(
    event: &str,
    classifier: &str,
    marker: DebugMarker,
    daemon: (DaemonQuery, DaemonDisposition),
    ttl: &str,
) -> String {
    format_plan_picker_debug(&PlanPickerDebug {
        event,
        classifier,
        marker,
        daemon: daemon.0,
        disposition: daemon.1,
        ttl: Some(ttl),
        by: DebugActor::Helper,
        version: None,
    })
}

const NO_DAEMON: (DaemonQuery, DaemonDisposition) =
    (DaemonQuery::NotAsked, DaemonDisposition::NotApplicable);

/// What ended the episode: the settle (TTL or the verification cap) or the correlated TUI's exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    Settle,
    Exit,
}

/// `settlePendingPlanPickerDone`: persist the terminal state BEFORE posting it, so a helper replaced
/// between disk and wire is harmless: `donePending` retries a missed POST, and a delivered POST can never
/// leave the local record frozen at the older working/attention state.
#[expect(
    clippy::too_many_lines,
    reason = "TypeScript's steps top to bottom, so the write-before-POST order can be checked against the source"
)]
async fn settle(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    snapshot: &Record,
    now: UnixMillis,
    cause: Cause,
) -> Fix {
    let Some(fresh) = read_record(path).filter(|fresh| {
        !moved_since(snapshot, fresh)
            && same(fresh, snapshot, "turnId")
            && same(fresh, snapshot, "pendingPlanPicker")
            && same(fresh, snapshot, "planPickerVerificationPending")
    }) else {
        trace(
            cx,
            id,
            &Decision {
                classifier: "settle-stale",
                marker: "kept",
                settle: Some("blocked"),
                ..Decision::default()
            },
        );
        return Fix::Uncorrected;
    };
    let at = snapshot.number_field("ts").map(seconds);
    let ttl_fired = pending_expired(snapshot, now);
    let age = marker_age(snapshot, now);
    let event = match (cause, ttl_fired) {
        (Cause::Exit, _) => "exit",
        (Cause::Settle, true) => "ttl",
        (Cause::Settle, false) => "settle",
    };
    let dbg = dbg_line(
        event,
        "done",
        DebugMarker::Settled,
        NO_DAEMON,
        if ttl_fired { "fire" } else { &age },
    );
    let Some(done) = envelope::done(
        id,
        snapshot,
        "codex",
        now,
        &cx.config.e2e_key,
        at,
        Some(&dbg),
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    let Some(blob) = done
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return Fix::Uncorrected;
    };
    let mut next = fresh;
    next.patch(&[
        // TWO CLOCKS, DELIBERATELY SPLIT.
        //  - DISPLAY clock: the blob's `at` above is FROZEN at snapshot.ts (the original event time) and is
        //    computed BEFORE this write, so the phone keeps showing the honest activity age of the turn
        //    that actually ended — the re-stamp below can never reach it.
        //  - RETENTION clock: record.ts is what the retire net ages, so it must restart HERE. Before this,
        //    a picker settled by the hard TTL (1 h) inherited a ts that was already 1 h old, and the retire
        //    age was the SAME 1 h — so the settled done was BORN retire-eligible and the very next sweep
        //    (~47 s later in the field incident) posted a blob-less op:end that hard-deleted the row
        //    worker-side. The done lived seconds instead of its intended hour.
        ("ts", FieldValue::Int(now.0)),
        ("lastEvent", FieldValue::Text("done")),
        ("sentDone", FieldValue::Bool(true)),
        ("donePending", FieldValue::Bool(true)),
        ("op", FieldValue::Text("done")),
        ("prio", FieldValue::Int(0)),
        ("blob", FieldValue::Text(&blob)),
        ("pairingId", FieldValue::Text(cx.config.pairing_id.as_str())),
        ("pendingPlanPicker", FieldValue::Absent),
        ("planPickerVerificationPending", FieldValue::Absent),
        ("planPickerPendingSince", FieldValue::Absent),
        ("planPickerSettled", FieldValue::Bool(true)),
        ("doneAttempts", FieldValue::Absent),
        ("dbg", FieldValue::Text(&dbg)),
    ]);
    if !write_record(path, &next) {
        return Fix::Uncorrected;
    }
    // Through the shared done poster: a relay with no row for the session gets it introduced first (D78).
    let outcome = post::post_done(cx, id, snapshot, done, post::POST_TIMEOUT)
        .await
        .0;
    trace(
        cx,
        id,
        &Decision {
            classifier: if cause == Cause::Exit {
                "tui-exit"
            } else {
                "done"
            },
            marker: "settled",
            ttl_fired,
            settle: Some("done"),
            correction_posted: outcome == PostOutcome::Delivered,
            done_by: Some("watchdog"),
            ..Decision::default()
        },
    );
    match outcome {
        PostOutcome::Revoked => Fix::Revoked,
        // Disk already owns this terminal transition; donePending retries it.
        PostOutcome::Failed => Fix::Pending,
        PostOutcome::Delivered => {
            // Clear only our own delivery debt. A prompt that raced the POST owns its newer record. A failed
            // clear is safe: a redundant next-sweep POST.
            if let Some(mut after) = read_record(path)
                && after.done_pending()
                && after.blob() == Some(blob.as_str())
                && after.text_field("op") == Some("done")
            {
                after.patch(&[("donePending", FieldValue::Absent)]);
                let _ = write_record(path, &after);
            }
            Fix::Corrected
        }
    }
}

/// `correctResolvedPlanPicker`: clear ONLY a needsAttention episode the Stop/notify path explicitly marked
/// as a Plan picker, and ONLY after the rollout shows later `task_started`/`user_message` progress. Unknown
/// or unreadable state leaves the row pending; a confidently stamped TUI death settles it at once, while
/// an unstamped daemon-fronted row keeps the hard-TTL backstop.
pub async fn correct_resolved(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
) -> Fix {
    if !record.pending_plan_picker() {
        return Fix::Uncorrected;
    }
    let now = cx.env.now();
    // The absolute cap wins before every classifier/query path, including an exact pending signature and
    // an unavailable daemon. No marker can be kept alive by a perpetually-valid rollout.
    if pending_expired(record, now) {
        return settle(cx, path, id, record, now, Cause::Settle).await;
    }
    let mut snapshot = Cow::Borrowed(record);
    let mut tui_pid = record.number_field("tuiPid");
    if tui_pid.is_none() {
        let candidates = read_all_records(&cx.env.paths.sessions_dir());
        if let Some(correlated) = correlate_codex_tui_pid(record, &candidates, &procs::alive)
            && let Some(mut fresh) = read_record(path).filter(|fresh| {
                !moved_since(record, fresh)
                    && same(fresh, record, "turnId")
                    && fresh.pending_plan_picker()
            })
        {
            fresh.patch(&[("tuiPid", FieldValue::Int(i64::from(correlated.0)))]);
            if !write_record(path, &fresh) {
                return Fix::Uncorrected;
            }
            tui_pid = Some(f64::from(correlated.0));
            snapshot = Cow::Owned(fresh);
        }
    }
    // This pid is trusted only because the correlation was unique and evidence-complete. Its continued life
    // always wins (never dismiss a live picker); its death resolves in this sweep.
    if tui_pid.is_some() && !number_alive(tui_pid) {
        return settle(cx, path, id, &snapshot, now, Cause::Exit).await;
    }
    let agent = envelope::record_agent(&snapshot);
    if !picker::has_completed_turn_wait(agent) {
        return Fix::Uncorrected;
    }
    let state =
        snapshot
            .number_field("pid")
            .and_then(Pid::from_f64)
            .map_or(PickerState::Exited, |pid| {
                picker::pid_evidence(
                    pid,
                    snapshot.transcript().unwrap_or(""),
                    &codex_home(&process_env),
                )
                .state
            });
    match state {
        PickerState::Pending => {
            let thread = cx.services.thread_wait_state(id).await;
            // The picker is pure client-side TUI state: thread/read reports daemon idle both while it is
            // visibly open and after ESC. Only waiting=true is useful confirmation; idle and unavailable
            // are ignored. ESC may stay stuck until the one-hour hard TTL, an accepted cost of the durable
            // rollout-signature semantics without false dismissal.
            trace(
                cx,
                id,
                &Decision {
                    classifier: state.as_str(),
                    marker: "kept",
                    daemon_query: Some(thread),
                    daemon_ignored: thread != ThreadWaitState::WaitingOnUserInput,
                    settle: Some(if thread == ThreadWaitState::NotWaitingOnUserInput {
                        "blocked"
                    } else {
                        "none"
                    }),
                    ..Decision::default()
                },
            );
            Fix::Uncorrected
        }
        PickerState::Resolved => {
            let agent = agent.to_owned();
            resolve(cx, path, id, record, snapshot.into_owned(), &agent, now).await
        }
        other => {
            note(cx, id, other.as_str(), "kept");
            Fix::Uncorrected
        }
    }
}

/// The resolved arm of [`correct_resolved`]: a working update, persisted first so a process replacement
/// cannot reproduce the phone/local divergence from F12.
async fn resolve(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    snapshot: Record,
    agent: &str,
    now: UnixMillis,
) -> Fix {
    let dbg = dbg_line(
        "resolve",
        "resolved",
        DebugMarker::None,
        NO_DAEMON,
        &marker_age(record, now),
    );
    let Some(working) = envelope::working(
        id,
        &snapshot,
        agent,
        now,
        &cx.config.e2e_key,
        Some(&dbg),
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    let Some(blob) = working
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return Fix::Uncorrected;
    };
    let mut next = snapshot;
    next.patch(&[
        ("ts", FieldValue::Int(now.0)),
        ("lastEvent", FieldValue::Text("working")),
        ("sentDone", FieldValue::Bool(false)),
        ("op", FieldValue::Text("update")),
        ("prio", FieldValue::Int(0)),
        ("blob", FieldValue::Text(&blob)),
        ("pairingId", FieldValue::Text(cx.config.pairing_id.as_str())),
        ("pendingPlanPicker", FieldValue::Absent),
        ("planPickerPendingSince", FieldValue::Absent),
        ("planPickerSettled", FieldValue::Absent),
        ("dbg", FieldValue::Text(&dbg)),
    ]);
    if !write_record(path, &next) {
        return Fix::Uncorrected;
    }
    let outcome = post::post_event(cx, working, post::POST_TIMEOUT).await.0;
    trace(
        cx,
        id,
        &Decision {
            classifier: "resolved",
            marker: "cleared",
            correction_posted: outcome == PostOutcome::Delivered,
            ..Decision::default()
        },
    );
    match outcome {
        PostOutcome::Revoked => Fix::Revoked,
        // The durable working correction owns this sweep.
        PostOutcome::Failed => Fix::Pending,
        PostOutcome::Delivered => Fix::Corrected,
    }
}

/// `correctPlanPickerVerification`: the helper-owned settlement of a possibly completed Plan turn.
///   pending   → exact wrapper + `task_complete` + live pid: post needsAttention and pin the picker marker.
///   resolved  → later `task_started`/`user_message`: clear only a provisional verification marker.
///   incomplete/none/unknown → keep a fresh marker; past the cap, confirm done.
///   exited    → left to the normal dead-pid op:end path.
/// A recent done (including a v1.4.8 settled record) is correction-only: anything except exact pending
/// with a live pid leaves it untouched.
pub async fn correct_verification(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
) -> Fix {
    let now = cx.env.now();
    if !should_verification_check(record, now) {
        return Fix::Uncorrected;
    }
    let verification = record.plan_picker_verification_pending();
    let backstop = !verification;
    let settled_or = |other: &'static str| {
        if record.plan_picker_settled() {
            "settled"
        } else {
            other
        }
    };
    // Re-opening a done demands proof the session can still be showing a picker. For a daemon-fronted row
    // `record.pid` is the app-server — alive for every session on the machine, so it proves nothing. When
    // the correlation has stamped a real TTY, that process owns the picker; the resolved net already treats
    // its death as decisive enough to settle, so it must be decisive enough to refuse a resurrection.
    let owner = record
        .number_field("tuiPid")
        .or_else(|| record.number_field("pid"));
    if backstop && !number_alive(owner) {
        note(cx, id, "dead-pid", settled_or("none"));
        return Fix::Uncorrected;
    }
    let fresh_unchanged = || {
        read_record(path).filter(|fresh| {
            !moved_since(record, fresh)
                && same(fresh, record, "turnId")
                && same(fresh, record, "planPickerVerificationPending")
                && same(fresh, record, "planPickerSettled")
        })
    };

    // Deliberately before rollout evidence and daemon IO: even a permanently exact pending signature or a
    // wedged query cannot keep the durable marker beyond the sanity TTL.
    if verification && pending_expired(record, now) {
        return settle(cx, path, id, record, now, Cause::Settle).await;
    }

    let evidence = record.number_field("pid").and_then(Pid::from_f64).map_or(
        picker::PickerEvidence {
            state: PickerState::Exited,
            plan: None,
        },
        |pid| {
            picker::pid_evidence(
                pid,
                record.transcript().unwrap_or(""),
                &codex_home(&process_env),
            )
        },
    );
    let state = evidence.state;
    match state {
        PickerState::Exited => {
            note(cx, id, state.as_str(), settled_or("kept"));
            Fix::Uncorrected
        }
        PickerState::Resolved => {
            if !verification {
                note(cx, id, state.as_str(), settled_or("none"));
                return Fix::Uncorrected;
            }
            let Some(mut fresh) = fresh_unchanged() else {
                trace(
                    cx,
                    id,
                    &Decision {
                        classifier: "resolved-stale",
                        marker: "kept",
                        settle: Some("blocked"),
                        ..Decision::default()
                    },
                );
                return Fix::Uncorrected;
            };
            fresh.patch(&[
                ("planPickerVerificationPending", FieldValue::Absent),
                ("planPickerPendingSince", FieldValue::Absent),
            ]);
            if !write_record(path, &fresh) {
                return Fix::Uncorrected;
            }
            note(cx, id, state.as_str(), "cleared");
            // Locally settled; own this sweep so its stale snapshot is not heartbeated.
            Fix::Pending
        }
        PickerState::Pending => {
            let plan = evidence.plan.as_deref();
            raise(cx, path, id, record, plan, backstop, now, &fresh_unchanged).await
        }
        PickerState::Incomplete | PickerState::None | PickerState::Unknown => {
            // An old-build plain done is correction-only. No complete proof means no resurrection.
            if !verification {
                note(cx, id, state.as_str(), settled_or("none"));
                return Fix::Uncorrected;
            }
            let age = record
                .number_field("ts")
                .map_or(f64::INFINITY, |ts| ms(now) - ts);
            if age < PLAN_PICKER_VERIFY_MAX_MS {
                note(cx, id, state.as_str(), "kept");
                return Fix::Pending;
            }
            // The marked candidate never became a full picker signature within the cap. Fail closed to done,
            // preserving the original event time in the blob so this delayed confirmation does not look
            // fresh.
            settle(cx, path, id, record, now, Cause::Settle).await
        }
    }
}

/// The pending arm of [`correct_verification`]: raise the picker as a prio-1 question, durable first.
#[expect(
    clippy::too_many_arguments,
    reason = "the verification net's own locals, handed to its one arm"
)]
#[expect(
    clippy::too_many_lines,
    reason = "TypeScript's steps top to bottom, so the write-before-POST order can be checked against the source"
)]
async fn raise(
    cx: &mut Cycle<'_>,
    path: &Path,
    id: &SessionId,
    record: &Record,
    plan: Option<&str>,
    backstop: bool,
    now: UnixMillis,
    fresh_unchanged: &dyn Fn() -> Option<Record>,
) -> Fix {
    let thread = cx.services.thread_wait_state(id).await;
    // Only explicit waiting confirms the picker; daemon idle is structurally ambiguous for the TUI and is
    // ignored exactly like unavailable. The durable rollout proof + hard TTL own the state.
    let ignored = thread != ThreadWaitState::WaitingOnUserInput;
    let settle_word = if thread == ThreadWaitState::NotWaitingOnUserInput {
        "blocked"
    } else {
        "none"
    };
    // Re-read BEFORE posting: a user prompt/Stop could have replaced the sweep snapshot while the rollout
    // probe ran. Never send stale attention for a record that has already moved on.
    let Some(mut fresh) = fresh_unchanged() else {
        trace(
            cx,
            id,
            &Decision {
                classifier: "pending-stale",
                marker: "kept",
                daemon_query: Some(thread),
                daemon_ignored: ignored,
                settle: Some("blocked"),
                ..Decision::default()
            },
        );
        return Fix::Uncorrected;
    };
    let daemon = match thread {
        ThreadWaitState::WaitingOnUserInput => DaemonQuery::Waiting,
        ThreadWaitState::NotWaitingOnUserInput => DaemonQuery::Idle,
        ThreadWaitState::Unavailable => DaemonQuery::NotAsked,
    };
    let disposition = if ignored {
        DaemonDisposition::Ignore
    } else {
        DaemonDisposition::Keep
    };
    let dbg = dbg_line(
        if backstop { "recorrect" } else { "verify" },
        "pending",
        DebugMarker::Pending,
        (daemon, disposition),
        &marker_age(record, now),
    );
    let Some(attention) = envelope::needs_attention(
        id,
        record,
        "codex",
        now,
        &cx.config.e2e_key,
        Some(seconds(ms(now))),
        None,
        true,
        plan,
        Some(&dbg),
        cx.state.codex_bridge_down,
    ) else {
        return Fix::Uncorrected;
    };
    let Some(blob) = attention
        .get("blob")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
    else {
        return Fix::Uncorrected;
    };
    // Durable first: if the helper is replaced after the POST, the successor sees the same prio-1 picker
    // state instead of the old prio-0 verification marker.
    fresh.patch(&[
        ("ts", FieldValue::Int(now.0)),
        ("lastEvent", FieldValue::Text("needsAttention")),
        ("sentDone", FieldValue::Bool(false)),
        ("op", FieldValue::Text("update")),
        ("prio", FieldValue::Int(1)),
        ("blob", FieldValue::Text(&blob)),
        ("pairingId", FieldValue::Text(cx.config.pairing_id.as_str())),
        ("pendingPlanPicker", FieldValue::Bool(true)),
        ("planPickerVerificationPending", FieldValue::Absent),
        ("planPickerPendingSince", FieldValue::Int(now.0)),
        ("planPickerSettled", FieldValue::Absent),
        ("donePending", FieldValue::Absent),
        ("doneAttempts", FieldValue::Absent),
        ("dbg", FieldValue::Text(&dbg)),
    ]);
    if !write_record(path, &fresh) {
        return Fix::Uncorrected;
    }
    let outcome = post::post_event(cx, attention, post::POST_TIMEOUT).await.0;
    trace(
        cx,
        id,
        &Decision {
            classifier: "pending",
            marker: "set-pending",
            daemon_query: Some(thread),
            daemon_ignored: ignored,
            settle: Some(settle_word),
            correction_posted: outcome == PostOutcome::Delivered,
            ..Decision::default()
        },
    );
    match outcome {
        PostOutcome::Revoked => Fix::Revoked,
        // The durable prio-1 state owns this sweep and is retryable.
        PostOutcome::Failed => Fix::Pending,
        PostOutcome::Delivered => Fix::Corrected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::vectors::{rows, str_at};

    /// The `planPickerPendingExpired` rows of `ledger-watchdog-gates.json`, and the
    /// `shouldPlanPickerVerificationCheck` half of its provisional rows.
    #[test]
    fn plan_picker_gate_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if name.starts_with("planPickerPendingExpired") {
                let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
                let now = UnixMillis(row["input"]["now"].as_i64().unwrap());
                assert_eq!(
                    pending_expired(&record, now),
                    row["expected"].as_bool().unwrap(),
                    "{name}"
                );
                checked += 1;
            } else if name.starts_with("provisional ") && name.ends_with("discovery row gates") {
                let record = Record::parse(&row["expected"]["record"].to_string()).unwrap();
                let now = UnixMillis(row["input"]["now"].as_i64().unwrap());
                assert_eq!(
                    should_verification_check(&record, now),
                    row["expected"]["shouldPlanPickerVerificationCheck"]
                        .as_bool()
                        .unwrap(),
                    "{name}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 8);
    }

    #[test]
    fn the_verification_gate_and_marker_age() {
        let now = UnixMillis(10_000_000);
        let rec = |j: &str| Record::parse(j).unwrap();
        let done =
            r#""agent":"codex","transcript":"/t","op":"done","lastEvent":"done","sentDone":true"#;
        assert!(should_verification_check(
            &rec(&format!("{{{done},\"ts\":9999000}}")),
            now
        ));
        assert!(
            !should_verification_check(
                &rec(&format!(
                    "{{{done},\"ts\":9999000,\"planPickerSettled\":true}}"
                )),
                now
            ),
            "the convergence latch"
        );
        assert!(
            !should_verification_check(&rec(&format!("{{{done},\"ts\":8000000}}")), now),
            "older than 30 min"
        );
        assert!(
            !should_verification_check(&rec(&format!("{{{done},\"ts\":10000001}}")), now),
            "from the future"
        );
        assert!(should_verification_check(
            &rec(r#"{"agent":"codex","transcript":"/t","planPickerVerificationPending":true}"#),
            now
        ));
        assert!(!should_verification_check(
            &rec(r#"{"agent":"codex","transcript":"","planPickerVerificationPending":true}"#),
            now
        ));
        assert_eq!(
            marker_age(&rec(r#"{"planPickerPendingSince":9820000,"ts":1}"#), now),
            "3m"
        );
        assert_eq!(marker_age(&rec(r#"{"ts":10000100}"#), now), "0m");
        assert_eq!(marker_age(&rec("{}"), now), "-");
    }

    /// WDA-36: the plan-picker constants. `PLAN_PICKER_VERIFY_MAX_MS = 30_000` behaviourally: a marked
    /// completion whose rollout never shows the full picker is KEPT under 30 s and settled to done at
    /// 30 s; `PLAN_PICKER_RECENT_DONE_MS = 1_800_000`: the old-build done backstop reaches a done exactly
    /// 30 min old and not one millisecond older. (`PLAN_PICKER_PENDING_MAX_MS` and its retire horizon are
    /// pinned by `plan_picker_gate_vectors` and the retire net's tests.)
    #[cfg(unix)] // Windows: uses the helper test rig, Unix only (helper/run.rs)
    #[test]
    fn the_verification_cap_and_the_recent_done_window() {
        use crate::helper::run::HelperState;
        use crate::helper::run::test_rig::Rig;
        assert_eq!(PLAN_PICKER_VERIFY_MAX_MS, 30_000.0);
        assert_eq!(PLAN_PICKER_RECENT_DONE_MS, 1_800_000.0);
        assert_eq!(PLAN_PICKER_PENDING_MAX_MS, 3_600_000.0);

        let now = UnixMillis(10_000_000);
        let done = |ts: i64| {
            Record::parse(&format!(
                r#"{{"agent":"codex","transcript":"/t","op":"done","lastEvent":"done","sentDone":true,"ts":{ts}}}"#
            ))
            .unwrap()
        };
        assert!(should_verification_check(
            &done(10_000_000 - 1_800_000),
            now
        ));
        assert!(!should_verification_check(
            &done(10_000_000 - 1_800_001),
            now
        ));

        // A live owner (this process) and a rollout that cannot be read: the evidence is `unknown`, the
        // arm the 30 s cap decides.
        let rig = Rig::new("plan-picker-verify-cap");
        let mut state = HelperState::new();
        let rollout = rig.dir.path().join("rollout-missing.jsonl");
        let run = |state: &mut HelperState, id: &str, age: i64| {
            let ts = rig.env.now().0 - age;
            let json = serde_json::json!({
                "agent": "codex", "pid": std::process::id(), "transcript": rollout.to_str().unwrap(),
                "ts": ts, "lastEvent": "done", "op": "done", "turnId": "t1",
                "planPickerVerificationPending": true,
            });
            rig.record(id, &json);
            let path = rig.sessions().join(format!("{id}.json"));
            let session = SessionId::parse(id).unwrap();
            let record = Record::parse(&json.to_string()).unwrap();
            let fix = rig.cycle(state, async |cx| {
                correct_verification(cx, &path, &session, &record).await
            });
            (fix, rig.read_record(id))
        };
        let (fix, kept) = run(&mut state, "young", 29_000);
        assert_eq!(fix, Fix::Pending, "under the cap: kept");
        assert_eq!(kept["planPickerVerificationPending"], true);
        assert!(kept.get("planPickerSettled").is_none());

        let (fix, settled) = run(&mut state, "capped", 30_000);
        assert_eq!(
            fix,
            Fix::Pending,
            "settled on disk; the POST to a closed port failed"
        );
        assert!(settled.get("planPickerVerificationPending").is_none());
        assert_eq!(settled["planPickerSettled"], true);
        assert_eq!(settled["op"], "done");
        assert_eq!(settled["donePending"], true);
    }
}
